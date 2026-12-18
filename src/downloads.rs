//! Full-fledged download manager for Rowser: destination resolution, safe filename
//! sanitization & deduplication, live progress/control tracking, persistent history
//! (`downloads.json`), and cross-platform "Open in Finder" / "Show in Folder" actions.

use cef::{DownloadInterruptReason, DownloadItemCallback, ImplDownloadItemCallback};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const DOWNLOADS_FILENAME: &str = "downloads.json";
const MAX_HISTORY_ITEMS: usize = 200;

/// Lifecycle state of a tracked download item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadStatus {
    InProgress,
    Paused,
    Complete,
    Canceled,
    Interrupted,
}

/// Serializable download record synced to UI chrome and persisted to `downloads.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadRecord {
    pub id: String,
    pub filename: String,
    pub full_path: String,
    pub url: String,
    #[serde(default)]
    pub original_url: String,
    #[serde(default)]
    pub mime_type: String,
    pub state: DownloadStatus,
    #[serde(default)]
    pub received_bytes: i64,
    #[serde(default)]
    pub total_bytes: i64,
    #[serde(default = "default_percent_unknown")]
    pub percent_complete: i32,
    #[serde(default)]
    pub current_speed: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupt_reason: Option<String>,
    #[serde(default)]
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<u64>,
    /// Populated dynamically when building UI snapshots (not trusted from disk).
    #[serde(default)]
    pub exists: bool,
}

fn default_percent_unknown() -> i32 {
    -1
}

/// Snapshot of downloads state broadcast to the toolbar, flyout, settings, and `rowser://downloads`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadsSummary {
    pub items: Vec<DownloadRecord>,
    pub active_count: usize,
    /// Aggregate 0..=100 progress across active downloads, or -1 if indeterminate / none active.
    pub overall_percent: i32,
    pub unseen_completed: bool,
    pub popup_open: bool,
    pub download_dir: String,
    pub ask_before_download: bool,
    pub reveal_label: String,
}

/// Snapshot of CEF's `DownloadItem` fields passed from `DownloadHandler::on_download_updated`.
#[derive(Debug, Clone)]
pub struct DownloadProgressUpdate {
    pub cef_id: u32,
    pub is_in_progress: bool,
    pub is_paused: bool,
    pub is_complete: bool,
    pub is_canceled: bool,
    pub is_interrupted: bool,
    pub interrupt_reason: DownloadInterruptReason,
    pub received_bytes: i64,
    pub total_bytes: i64,
    pub percent_complete: i32,
    pub current_speed: i64,
    pub full_path: String,
    pub url: String,
    pub mime_type: String,
}

/// Outcome of applying a CEF progress update, used by the controller to decide sync/persistence.
#[derive(Debug, Clone, Copy, Default)]
pub struct UpdateEffect {
    pub state_changed: bool,
    pub just_completed: bool,
}

/// Authoritative browser-process download store and live CEF callback registry.
pub struct DownloadManager {
    data_dir: PathBuf,
    /// Newest-first list of tracked downloads.
    items: Vec<DownloadRecord>,
    /// Maps active CEF `DownloadItem::id()` -> our stable `DownloadRecord::id`.
    cef_to_id: HashMap<u32, String>,
    /// Live CEF control callbacks (`pause`, `resume`, `cancel`) for in-progress downloads.
    callbacks: HashMap<String, DownloadItemCallback>,
    /// Paths reserved by active downloads before Chromium writes the file to disk.
    reserved_paths: HashSet<PathBuf>,
    /// True after a download completes until the user views the downloads flyout or page.
    unseen_completed: bool,
}

impl DownloadManager {
    pub fn load(data_dir: PathBuf) -> Self {
        let history_path = data_dir.join(DOWNLOADS_FILENAME);
        let mut items = read_history(&history_path).unwrap_or_default();
        let mut repaired = false;
        for item in &mut items {
            if matches!(
                item.state,
                DownloadStatus::InProgress | DownloadStatus::Paused
            ) {
                item.state = DownloadStatus::Interrupted;
                item.current_speed = 0;
                item.interrupt_reason
                    .get_or_insert_with(|| "Browser closed".to_string());
                repaired = true;
            }
            item.exists = !item.full_path.is_empty() && Path::new(&item.full_path).exists();
        }
        items.truncate(MAX_HISTORY_ITEMS);

        let mgr = Self {
            data_dir,
            items,
            cef_to_id: HashMap::new(),
            callbacks: HashMap::new(),
            reserved_paths: HashSet::new(),
            unseen_completed: false,
        };
        if repaired {
            mgr.persist_best_effort();
        }
        mgr
    }

    /// Registers a new download from `on_before_download` and returns the unique destination path.
    pub fn register_before_download(
        &mut self,
        cef_id: u32,
        url: String,
        original_url: String,
        suggested_name: &str,
        mime_type: String,
        total_bytes: i64,
        custom_dir: Option<&str>,
    ) -> PathBuf {
        let dir = resolve_download_dir(custom_dir);
        let _ = fs::create_dir_all(&dir);

        let clean_name = sanitize_filename(suggested_name, &url, &mime_type);
        let target_path = unique_target_path(&dir, &clean_name, &self.reserved_paths);
        let final_filename = target_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(clean_name);

        self.reserved_paths.insert(target_path.clone());

        let id = format!("dl_{}", Uuid::new_v4().simple());
        let record = DownloadRecord {
            id: id.clone(),
            filename: final_filename,
            full_path: target_path.to_string_lossy().into_owned(),
            url,
            original_url,
            mime_type,
            state: DownloadStatus::InProgress,
            received_bytes: 0,
            total_bytes: total_bytes.max(-1),
            percent_complete: if total_bytes > 0 { 0 } else { -1 },
            current_speed: 0,
            interrupt_reason: None,
            started_at: now_unix_secs(),
            completed_at: None,
            exists: false,
        };

        self.cef_to_id.insert(cef_id, id);
        self.items.insert(0, record);
        self.trim_history();
        self.persist_best_effort();

        target_path
    }

    /// Applies an update from CEF `DownloadHandler::on_download_updated`.
    pub fn apply_update(
        &mut self,
        update: DownloadProgressUpdate,
        callback: Option<DownloadItemCallback>,
    ) -> UpdateEffect {
        let Some(id) = self.cef_to_id.get(&update.cef_id).cloned() else {
            return UpdateEffect::default();
        };
        let Some(record) = self.items.iter_mut().find(|d| d.id == id) else {
            return UpdateEffect::default();
        };

        let prev_state = record.state;
        let old_path = PathBuf::from(&record.full_path);

        if !update.full_path.is_empty() && update.full_path != record.full_path {
            self.reserved_paths.remove(&old_path);
            let new_path = PathBuf::from(&update.full_path);
            if let Some(name) = new_path.file_name() {
                record.filename = name.to_string_lossy().into_owned();
            }
            record.full_path = update.full_path;
            if update.is_in_progress {
                self.reserved_paths.insert(new_path);
            }
        }
        if !update.url.is_empty() {
            record.url = update.url;
        }
        if !update.mime_type.is_empty() {
            record.mime_type = update.mime_type;
        }

        record.received_bytes = update.received_bytes.max(0);
        if update.total_bytes > 0 {
            record.total_bytes = update.total_bytes;
        }
        record.current_speed = if update.is_in_progress && !update.is_paused {
            update.current_speed.max(0)
        } else {
            0
        };

        if update.percent_complete >= 0 {
            record.percent_complete = update.percent_complete.clamp(0, 100);
        } else if record.total_bytes > 0 {
            let pct = ((record.received_bytes as f64 / record.total_bytes as f64) * 100.0)
                .round() as i32;
            record.percent_complete = pct.clamp(0, 100);
        } else {
            record.percent_complete = -1;
        }

        let next_state = if update.is_complete {
            DownloadStatus::Complete
        } else if update.is_canceled {
            DownloadStatus::Canceled
        } else if update.is_interrupted {
            DownloadStatus::Interrupted
        } else if update.is_paused {
            DownloadStatus::Paused
        } else if update.is_in_progress {
            DownloadStatus::InProgress
        } else {
            record.state
        };

        record.state = next_state;

        let mut effect = UpdateEffect {
            state_changed: prev_state != next_state,
            just_completed: false,
        };

        match next_state {
            DownloadStatus::InProgress | DownloadStatus::Paused => {
                if let Some(cb) = callback {
                    self.callbacks.insert(id, cb);
                }
            }
            DownloadStatus::Complete => {
                record.percent_complete = 100;
                record.current_speed = 0;
                if record.total_bytes <= 0 && record.received_bytes > 0 {
                    record.total_bytes = record.received_bytes;
                }
                if record.completed_at.is_none() {
                    record.completed_at = Some(now_unix_secs());
                }
                record.interrupt_reason = None;
                record.exists = !record.full_path.is_empty() && Path::new(&record.full_path).exists();
                self.reserved_paths.remove(&PathBuf::from(&record.full_path));
                self.callbacks.remove(&id);
                self.cef_to_id.remove(&update.cef_id);
                if prev_state != DownloadStatus::Complete {
                    self.unseen_completed = true;
                    effect.just_completed = true;
                }
            }
            DownloadStatus::Canceled => {
                record.current_speed = 0;
                record.interrupt_reason = None;
                record.exists = false;
                self.reserved_paths.remove(&PathBuf::from(&record.full_path));
                self.callbacks.remove(&id);
                self.cef_to_id.remove(&update.cef_id);
            }
            DownloadStatus::Interrupted => {
                record.current_speed = 0;
                record.interrupt_reason = Some(format_interrupt_reason(update.interrupt_reason));
                record.exists = false;
                self.reserved_paths.remove(&PathBuf::from(&record.full_path));
                self.callbacks.remove(&id);
                self.cef_to_id.remove(&update.cef_id);
            }
        }

        if effect.state_changed {
            self.persist_best_effort();
        }
        effect
    }

    pub fn pause(&mut self, id: &str) -> bool {
        if let Some(cb) = self.callbacks.get(id) {
            cb.pause();
            if let Some(rec) = self.items.iter_mut().find(|d| d.id == id)
                && rec.state == DownloadStatus::InProgress
            {
                rec.state = DownloadStatus::Paused;
                rec.current_speed = 0;
            }
            return true;
        }
        false
    }

    pub fn resume(&mut self, id: &str) -> bool {
        if let Some(cb) = self.callbacks.get(id) {
            cb.resume();
            if let Some(rec) = self.items.iter_mut().find(|d| d.id == id)
                && rec.state == DownloadStatus::Paused
            {
                rec.state = DownloadStatus::InProgress;
            }
            return true;
        }
        false
    }

    pub fn cancel(&mut self, id: &str) -> bool {
        if let Some(cb) = self.callbacks.remove(id) {
            cb.cancel();
            if let Some(rec) = self.items.iter_mut().find(|d| d.id == id) {
                rec.state = DownloadStatus::Canceled;
                rec.current_speed = 0;
                rec.exists = false;
                self.reserved_paths.remove(&PathBuf::from(&rec.full_path));
            }
            self.cef_to_id.retain(|_, v| v != id);
            self.persist_best_effort();
            return true;
        }
        false
    }

    pub fn remove_item(&mut self, id: &str) -> bool {
        // Never silently remove an actively downloading item without canceling it first.
        if self.callbacks.contains_key(id) {
            self.cancel(id);
        }
        let before = self.items.len();
        self.items.retain(|d| d.id != id);
        let removed = self.items.len() != before;
        if removed {
            self.persist_best_effort();
        }
        removed
    }

    pub fn clear_finished(&mut self) -> bool {
        let before = self.items.len();
        self.items.retain(|d| {
            matches!(d.state, DownloadStatus::InProgress | DownloadStatus::Paused)
        });
        let changed = self.items.len() != before;
        if changed {
            self.unseen_completed = false;
            self.persist_best_effort();
        }
        changed
    }

    pub fn mark_seen(&mut self) -> bool {
        if self.unseen_completed {
            self.unseen_completed = false;
            true
        } else {
            false
        }
    }

    pub fn record(&self, id: &str) -> Option<&DownloadRecord> {
        self.items.iter().find(|d| d.id == id)
    }

    pub fn has_active(&self) -> bool {
        self.items
            .iter()
            .any(|d| matches!(d.state, DownloadStatus::InProgress | DownloadStatus::Paused))
    }

    pub fn cancel_all_active(&mut self) {
        let callbacks: Vec<(String, DownloadItemCallback)> = self.callbacks.drain().collect();
        for (id, cb) in callbacks {
            cb.cancel();
            if let Some(rec) = self.items.iter_mut().find(|d| d.id == id) {
                rec.state = DownloadStatus::Interrupted;
                rec.current_speed = 0;
                rec.interrupt_reason = Some("Browser closed".to_string());
            }
        }
        self.cef_to_id.clear();
        self.reserved_paths.clear();
        self.persist_best_effort();
    }

    pub fn summary(
        &self,
        popup_open: bool,
        custom_dir: Option<&str>,
        ask_before_download: bool,
    ) -> DownloadsSummary {
        let mut active_count = 0usize;
        let mut known_received: i64 = 0;
        let mut known_total: i64 = 0;
        let mut has_unknown_total = false;

        let items: Vec<DownloadRecord> = self
            .items
            .iter()
            .take(100)
            .map(|rec| {
                let mut r = rec.clone();
                if r.state == DownloadStatus::Complete {
                    r.exists = !r.full_path.is_empty() && Path::new(&r.full_path).exists();
                } else {
                    r.exists = false;
                }
                if matches!(r.state, DownloadStatus::InProgress | DownloadStatus::Paused) {
                    active_count += 1;
                    if r.total_bytes > 0 {
                        known_received = known_received.saturating_add(r.received_bytes.max(0));
                        known_total = known_total.saturating_add(r.total_bytes);
                    } else {
                        has_unknown_total = true;
                    }
                }
                r
            })
            .collect();

        let overall_percent = if active_count == 0 {
            -1
        } else if known_total > 0 && !has_unknown_total {
            (((known_received as f64) / (known_total as f64)) * 100.0)
                .round()
                .clamp(0.0, 100.0) as i32
        } else {
            -1
        };

        DownloadsSummary {
            items,
            active_count,
            overall_percent,
            unseen_completed: self.unseen_completed,
            popup_open,
            download_dir: resolve_download_dir(custom_dir)
                .to_string_lossy()
                .into_owned(),
            ask_before_download,
            reveal_label: platform_reveal_label().to_string(),
        }
    }

    fn trim_history(&mut self) {
        if self.items.len() <= MAX_HISTORY_ITEMS {
            return;
        }
        // Keep all active downloads plus the most recent finished downloads up to MAX_HISTORY_ITEMS.
        let mut kept = Vec::with_capacity(MAX_HISTORY_ITEMS);
        for item in self.items.drain(..) {
            let active = matches!(
                item.state,
                DownloadStatus::InProgress | DownloadStatus::Paused
            );
            if active || kept.len() < MAX_HISTORY_ITEMS {
                kept.push(item);
            }
        }
        self.items = kept;
    }

    pub fn persist_best_effort(&self) {
        let path = self.data_dir.join(DOWNLOADS_FILENAME);
        if let Err(err) = write_history_atomic(&self.data_dir, &path, &self.items) {
            eprintln!("[rowser] failed to persist downloads history: {err}");
        }
    }
}

/// Platform-appropriate label for revealing a downloaded file in the OS file manager.
pub fn platform_reveal_label() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Open in Finder"
    }
    #[cfg(target_os = "windows")]
    {
        "Show in Explorer"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "Open in Files"
    }
}

/// Resolves the target Downloads directory:
/// 1. User-configured override (`custom_dir`), expanding leading `~`
/// 2. Platform standard Downloads directory (`~/Downloads` on macOS, XDG downloads dir on Linux)
/// 3. `./Downloads` fallback
pub fn resolve_download_dir(custom_dir: Option<&str>) -> PathBuf {
    resolve_download_dir_with_env(
        custom_dir,
        |k| std::env::var(k).ok(),
        |p| fs::read_to_string(p).ok(),
    )
}

fn resolve_download_dir_with_env<F, R>(
    custom_dir: Option<&str>,
    get_env: F,
    read_file: R,
) -> PathBuf
where
    F: Fn(&str) -> Option<String>,
    R: Fn(&Path) -> Option<String>,
{
    let home = get_env("HOME")
        .or_else(|| get_env("USERPROFILE"))
        .filter(|h| !h.trim().is_empty());

    if let Some(raw) = custom_dir.map(str::trim).filter(|s| !s.is_empty()) {
        return expand_tilde(raw, home.as_deref());
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(xdg_dl) = get_env("XDG_DOWNLOAD_DIR").filter(|s| !s.trim().is_empty()) {
            return expand_tilde(xdg_dl.trim(), home.as_deref());
        }
        let user_dirs_path = get_env("XDG_CONFIG_HOME")
            .filter(|s| !s.trim().is_empty())
            .map(|c| PathBuf::from(c).join("user-dirs.dirs"))
            .or_else(|| {
                home.as_ref()
                    .map(|h| PathBuf::from(h).join(".config").join("user-dirs.dirs"))
            });
        if let Some(path) = user_dirs_path
            && let Some(contents) = read_file(&path)
            && let Some(parsed) = parse_xdg_user_dir(&contents, "XDG_DOWNLOAD_DIR", home.as_deref())
        {
            return parsed;
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = read_file;

    if let Some(h) = home {
        return PathBuf::from(h).join("Downloads");
    }

    PathBuf::from("./Downloads")
}

fn expand_tilde(raw: &str, home: Option<&str>) -> PathBuf {
    if let Some(h) = home {
        if raw == "~" {
            return PathBuf::from(h);
        }
        if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
            return PathBuf::from(h).join(rest);
        }
    }
    PathBuf::from(raw)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_xdg_user_dir(contents: &str, key: &str, home: Option<&str>) -> Option<PathBuf> {
    let prefix = format!("{key}=");
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(rhs) = trimmed.strip_prefix(&prefix) else {
            continue;
        };
        let mut val = rhs.trim();
        if val.starts_with('"') && val.ends_with('"') && val.len() >= 2 {
            val = &val[1..val.len() - 1];
        }
        if val.is_empty() {
            continue;
        }
        let expanded = if let Some(h) = home {
            if let Some(rest) = val.strip_prefix("$HOME/") {
                PathBuf::from(h).join(rest)
            } else if val == "$HOME" {
                PathBuf::from(h)
            } else if let Some(rest) = val.strip_prefix("${HOME}/") {
                PathBuf::from(h).join(rest)
            } else {
                PathBuf::from(val)
            }
        } else {
            PathBuf::from(val)
        };
        return Some(expanded);
    }
    None
}

/// Sanitizes a server-suggested filename (falling back to URL basename, then `"download"`
/// with an extension inferred from `mime_type`), eliminating path separators, traversal
/// segments, and control characters.
pub fn sanitize_filename(suggested: &str, url: &str, mime_type: &str) -> String {
    let candidate = suggested.trim();
    let raw = if !candidate.is_empty() {
        candidate.to_string()
    } else if let Some(from_url) = filename_from_url(url) {
        from_url
    } else if let Some(ext) = extension_for_mime(mime_type) {
        format!("download.{ext}")
    } else {
        "download".to_string()
    };

    // Take only the last path component in case a server sent slashes or backslashes.
    let leaf = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&raw)
        .trim();

    let mut cleaned: String = leaf
        .chars()
        .map(|c| match c {
            '\0'..='\x1f' | '\x7f' | '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            _ => c,
        })
        .collect();

    // Strip leading dots/spaces so servers cannot drop hidden dotfiles or `.` / `..`.
    cleaned = cleaned.trim_start_matches(['.', ' ']).trim_end_matches(' ').to_string();

    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return "download".to_string();
    }

    // Clamp overly long filenames while preserving extension.
    if cleaned.len() > 200 {
        let (stem, ext) = split_stem_and_ext(&cleaned);
        let max_stem = 200usize.saturating_sub(ext.len()).max(1);
        let truncated: String = stem.chars().take(max_stem).collect();
        cleaned = format!("{truncated}{ext}");
    }

    cleaned
}

fn filename_from_url(url: &str) -> Option<String> {
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("data:") || lower.starts_with("blob:") || lower.starts_with("javascript:") {
        return None;
    }
    let without_query = url.split(['?', '#']).next()?;
    let after_scheme = without_query.split_once("://").map(|(_, rest)| rest)?;
    let path_part = after_scheme.split_once('/').map(|(_, p)| p)?;
    let last = path_part.rsplit('/').find(|seg| !seg.is_empty())?;
    let decoded = percent_decode(last);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn extension_for_mime(mime_type: &str) -> Option<&'static str> {
    let base = mime_type
        .split(';')
        .next()
        .unwrap_or(mime_type)
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "application/pdf" => Some("pdf"),
        "application/zip" | "application/x-zip-compressed" => Some("zip"),
        "application/gzip" | "application/x-gzip" => Some("gz"),
        "application/x-tar" => Some("tar"),
        "application/json" => Some("json"),
        "text/plain" => Some("txt"),
        "text/csv" => Some("csv"),
        "text/html" => Some("html"),
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "image/svg+xml" => Some("svg"),
        "video/mp4" => Some("mp4"),
        "video/webm" => Some("webm"),
        "audio/mpeg" => Some("mp3"),
        "audio/wav" => Some("wav"),
        _ => None,
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Splits `"archive.tar.gz"` into `("archive", ".tar.gz")` and `"report.pdf"` into `("report", ".pdf")`.
fn split_stem_and_ext(filename: &str) -> (&str, &str) {
    const COMPOUND_EXTS: &[&str] = &[
        ".tar.gz",
        ".tar.bz2",
        ".tar.xz",
        ".tar.zst",
        ".tar.lz",
        ".tar.lz4",
    ];
    let lower = filename.to_ascii_lowercase();
    for ext in COMPOUND_EXTS {
        if lower.ends_with(ext) && filename.len() > ext.len() {
            let split_at = filename.len() - ext.len();
            return (&filename[..split_at], &filename[split_at..]);
        }
    }
    if let Some(dot) = filename.rfind('.')
        && dot > 0
        && dot < filename.len() - 1
    {
        return (&filename[..dot], &filename[dot..]);
    }
    (filename, "")
}

/// Picks a non-colliding path inside `dir` (e.g. `file.pdf`, `file (1).pdf`, `file (2).pdf`),
/// taking into account existing files, `.crdownload` partials, and active reserved targets.
pub fn unique_target_path(
    dir: &Path,
    filename: &str,
    reserved: &HashSet<PathBuf>,
) -> PathBuf {
    let first = dir.join(filename);
    if !path_is_taken(&first, reserved) {
        return first;
    }

    let (stem, ext) = split_stem_and_ext(filename);
    for n in 1..=9999u32 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !path_is_taken(&candidate, reserved) {
            return candidate;
        }
    }

    dir.join(format!("{stem}-{}{ext}", Uuid::new_v4().simple()))
}

fn path_is_taken(path: &Path, reserved: &HashSet<PathBuf>) -> bool {
    if reserved.contains(path) || path.symlink_metadata().is_ok() {
        return true;
    }
    let mut partial = path.as_os_str().to_os_string();
    partial.push(".crdownload");
    PathBuf::from(partial).symlink_metadata().is_ok()
}

/// Reveals a downloaded file in the OS file manager (Finder on macOS, FileManager1 / xdg-open on
/// Linux, Explorer on Windows). Runs off the UI thread so desktop portals never stall rendering.
pub fn reveal_in_file_manager(path: &Path) {
    let target = path.to_path_buf();
    let _ = std::thread::Builder::new()
        .name("rowser-reveal".to_string())
        .spawn(move || {
            #[cfg(target_os = "macos")]
            {
                if target.exists() {
                    let _ = Command::new("open").arg("-R").arg(&target).status();
                } else if let Some(parent) = target.parent().filter(|p| p.exists()) {
                    let _ = Command::new("open").arg(parent).status();
                }
            }
            #[cfg(target_os = "linux")]
            {
                if target.exists() {
                    let uri = path_to_file_uri(&target);
                    let dbus_ok = Command::new("dbus-send")
                        .args([
                            "--session",
                            "--dest=org.freedesktop.FileManager1",
                            "--type=method_call",
                            "--print-reply",
                            "/org/freedesktop/FileManager1",
                            "org.freedesktop.FileManager1.ShowItems",
                            &format!("array:string:{uri}"),
                            "string:",
                        ])
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status()
                        .is_ok_and(|s| s.success());
                    if dbus_ok {
                        return;
                    }
                }
                if let Some(parent) = target.parent().filter(|p| p.exists()) {
                    let _ = Command::new("xdg-open").arg(parent).spawn();
                }
            }
            #[cfg(target_os = "windows")]
            {
                if target.exists() {
                    let _ = Command::new("explorer")
                        .arg(format!("/select,{}", target.display()))
                        .spawn();
                } else if let Some(parent) = target.parent().filter(|p| p.exists()) {
                    let _ = Command::new("explorer").arg(parent).spawn();
                }
            }
        });
}

/// Opens a completed downloaded file with the OS default application.
pub fn open_downloaded_file(path: &Path) {
    if !path.exists() {
        return;
    }
    let target = path.to_path_buf();
    let _ = std::thread::Builder::new()
        .name("rowser-open-file".to_string())
        .spawn(move || {
            #[cfg(target_os = "macos")]
            {
                let _ = Command::new("open").arg(&target).spawn();
            }
            #[cfg(target_os = "linux")]
            {
                let _ = Command::new("xdg-open").arg(&target).spawn();
            }
            #[cfg(target_os = "windows")]
            {
                let _ = Command::new("cmd")
                    .args(["/C", "start", ""])
                    .arg(&target)
                    .spawn();
            }
        });
}

/// Opens the configured Downloads directory in Finder / the OS file manager.
pub fn open_downloads_folder(custom_dir: Option<&str>) {
    let dir = resolve_download_dir(custom_dir);
    let _ = fs::create_dir_all(&dir);
    let _ = std::thread::Builder::new()
        .name("rowser-open-dl-dir".to_string())
        .spawn(move || {
            #[cfg(target_os = "macos")]
            {
                let _ = Command::new("open").arg(&dir).spawn();
            }
            #[cfg(target_os = "linux")]
            {
                let _ = Command::new("xdg-open").arg(&dir).spawn();
            }
            #[cfg(target_os = "windows")]
            {
                let _ = Command::new("explorer").arg(&dir).spawn();
            }
        });
}

/// Percent-encodes an absolute path into a `file://` URI for freedesktop `FileManager1`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn path_to_file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::with_capacity(raw.len() + 16);
    out.push_str("file://");
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for b in raw.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(*b as char);
            }
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

pub fn format_interrupt_reason(reason: DownloadInterruptReason) -> String {
    match reason {
        r if r == DownloadInterruptReason::FILE_ACCESS_DENIED => "Access denied".to_string(),
        r if r == DownloadInterruptReason::FILE_NO_SPACE => "Disk full".to_string(),
        r if r == DownloadInterruptReason::FILE_NAME_TOO_LONG => "Filename too long".to_string(),
        r if r == DownloadInterruptReason::FILE_TOO_LARGE => "File too large".to_string(),
        r if r == DownloadInterruptReason::FILE_VIRUS_INFECTED => "Blocked: virus detected".to_string(),
        r if r == DownloadInterruptReason::FILE_BLOCKED => "Blocked by policy".to_string(),
        r if r == DownloadInterruptReason::FILE_SECURITY_CHECK_FAILED => "Security check failed".to_string(),
        r if r == DownloadInterruptReason::FILE_FAILED => "File write failed".to_string(),
        r if r == DownloadInterruptReason::NETWORK_TIMEOUT => "Network timed out".to_string(),
        r if r == DownloadInterruptReason::NETWORK_DISCONNECTED => "Network disconnected".to_string(),
        r if r == DownloadInterruptReason::NETWORK_SERVER_DOWN => "Server unavailable".to_string(),
        r if r == DownloadInterruptReason::NETWORK_INVALID_REQUEST => "Invalid request".to_string(),
        r if r == DownloadInterruptReason::NETWORK_FAILED => "Network error".to_string(),
        r if r == DownloadInterruptReason::SERVER_UNAUTHORIZED => "Unauthorized".to_string(),
        r if r == DownloadInterruptReason::SERVER_FORBIDDEN => "Forbidden".to_string(),
        r if r == DownloadInterruptReason::SERVER_BAD_CONTENT => "File not found on server".to_string(),
        r if r == DownloadInterruptReason::SERVER_CERT_PROBLEM => "Certificate error".to_string(),
        r if r == DownloadInterruptReason::SERVER_UNREACHABLE => "Server unreachable".to_string(),
        r if r == DownloadInterruptReason::SERVER_FAILED => "Server error".to_string(),
        r if r == DownloadInterruptReason::USER_CANCELED => "Canceled".to_string(),
        r if r == DownloadInterruptReason::USER_SHUTDOWN => "Browser closed".to_string(),
        r if r == DownloadInterruptReason::CRASH => "Download crashed".to_string(),
        _ => "Download interrupted".to_string(),
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn read_history(path: &Path) -> Option<Vec<DownloadRecord>> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice::<Vec<DownloadRecord>>(&bytes).ok()
}

fn write_history_atomic(
    data_dir: &Path,
    path: &Path,
    items: &[DownloadRecord],
) -> std::io::Result<()> {
    fs::create_dir_all(data_dir)?;
    let json = serde_json::to_vec_pretty(items)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let mut tmp = tempfile::NamedTempFile::new_in(data_dir)?;
    tmp.write_all(&json)?;
    tmp.write_all(b"\n")?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn sanitize_filename_strips_traversal_and_falls_back_to_url() {
        assert_eq!(
            sanitize_filename("report.pdf", "https://ex.com/a", "application/pdf"),
            "report.pdf"
        );
        assert_eq!(
            sanitize_filename("../../etc/passwd", "https://ex.com/a", ""),
            "passwd"
        );
        assert_eq!(
            sanitize_filename("foo\\bar\\baz?.zip", "https://ex.com/a", ""),
            "baz_.zip"
        );
        assert_eq!(
            sanitize_filename(
                "",
                "https://cdn.example.com/files/My%20Resume%202026.pdf?token=1",
                "application/pdf",
            ),
            "My Resume 2026.pdf"
        );
        assert_eq!(
            sanitize_filename("", "data:image/png;base64,iVBORw0KGgo=", "image/png"),
            "download.png"
        );
        assert_eq!(
            sanitize_filename("", "blob:https://app.example/1234", "text/csv; charset=utf-8"),
            "download.csv"
        );
        assert_eq!(sanitize_filename("...", "https://ex.com/", ""), "download");
        assert_eq!(sanitize_filename(".env", "https://ex.com/", ""), "env");
    }

    #[test]
    fn unique_target_path_deduplicates_files_and_compound_extensions() {
        let tmp = TempDir::new().unwrap();
        let mut reserved = HashSet::new();

        let p0 = unique_target_path(tmp.path(), "archive.tar.gz", &reserved);
        assert_eq!(p0, tmp.path().join("archive.tar.gz"));

        // Reserve active download before disk file exists
        reserved.insert(p0.clone());
        let p1 = unique_target_path(tmp.path(), "archive.tar.gz", &reserved);
        assert_eq!(p1, tmp.path().join("archive (1).tar.gz"));

        // Create actual file and .crdownload partial
        fs::write(&p0, b"data").unwrap();
        fs::write(tmp.path().join("archive (1).tar.gz.crdownload"), b"part").unwrap();
        reserved.clear();
        let p2 = unique_target_path(tmp.path(), "archive.tar.gz", &reserved);
        assert_eq!(p2, tmp.path().join("archive (2).tar.gz"));
    }

    #[test]
    fn resolve_download_dir_supports_custom_tilde_and_xdg() {
        let env = HashMap::from([
            ("HOME", "/home/alice"),
            ("XDG_CONFIG_HOME", "/home/alice/.config"),
        ]);
        let get_env = |k: &str| env.get(k).map(|v| (*v).to_string());

        // Custom override with tilde
        assert_eq!(
            resolve_download_dir_with_env(Some("~/CustomDL"), get_env, |_| None),
            PathBuf::from("/home/alice/CustomDL")
        );

        // Default ~/Downloads when no XDG user-dirs file exists
        assert_eq!(
            resolve_download_dir_with_env(None, get_env, |_| None),
            PathBuf::from("/home/alice/Downloads")
        );

        // XDG user-dirs.dirs on Linux
        #[cfg(target_os = "linux")]
        {
            let xdg_contents = r#"
# comment
XDG_DESKTOP_DIR="$HOME/Desktop"
XDG_DOWNLOAD_DIR="$HOME/MyDownloads"
"#;
            assert_eq!(
                resolve_download_dir_with_env(None, get_env, |_| Some(xdg_contents.to_string())),
                PathBuf::from("/home/alice/MyDownloads")
            );
        }
    }

    #[test]
    fn path_to_file_uri_encodes_spaces_and_special_chars() {
        let uri = path_to_file_uri(Path::new("/home/wlane/Downloads/My File #1 (copy).pdf"));
        assert_eq!(
            uri,
            "file:///home/wlane/Downloads/My%20File%20%231%20%28copy%29.pdf"
        );
    }

    #[test]
    fn manager_lifecycle_progress_and_persistence_round_trip() {
        let data_tmp = TempDir::new().unwrap();
        let dl_tmp = TempDir::new().unwrap();
        let dl_dir = dl_tmp.path().to_string_lossy().into_owned();

        let mut mgr = DownloadManager::load(data_tmp.path().to_path_buf());
        let target = mgr.register_before_download(
            42,
            "https://example.com/app.dmg".into(),
            "https://example.com/app.dmg".into(),
            "app.dmg",
            "application/octet-stream".into(),
            1000,
            Some(&dl_dir),
        );
        assert_eq!(target, dl_tmp.path().join("app.dmg"));
        assert!(mgr.has_active());

        let summary_mid = mgr.summary(false, Some(&dl_dir), false);
        assert_eq!(summary_mid.active_count, 1);
        assert_eq!(summary_mid.overall_percent, 0);

        // Simulate 50% progress
        let eff = mgr.apply_update(
            DownloadProgressUpdate {
                cef_id: 42,
                is_in_progress: true,
                is_paused: false,
                is_complete: false,
                is_canceled: false,
                is_interrupted: false,
                interrupt_reason: DownloadInterruptReason::NONE,
                received_bytes: 500,
                total_bytes: 1000,
                percent_complete: 50,
                current_speed: 250,
                full_path: target.to_string_lossy().into_owned(),
                url: "https://example.com/app.dmg".into(),
                mime_type: "application/octet-stream".into(),
            },
            None,
        );
        assert!(!eff.state_changed);
        assert_eq!(mgr.summary(false, Some(&dl_dir), false).overall_percent, 50);

        // Simulate completion and create the file on disk
        fs::write(&target, b"binary").unwrap();
        let eff_done = mgr.apply_update(
            DownloadProgressUpdate {
                cef_id: 42,
                is_in_progress: false,
                is_paused: false,
                is_complete: true,
                is_canceled: false,
                is_interrupted: false,
                interrupt_reason: DownloadInterruptReason::NONE,
                received_bytes: 1000,
                total_bytes: 1000,
                percent_complete: 100,
                current_speed: 0,
                full_path: target.to_string_lossy().into_owned(),
                url: "https://example.com/app.dmg".into(),
                mime_type: "application/octet-stream".into(),
            },
            None,
        );
        assert!(eff_done.state_changed);
        assert!(eff_done.just_completed);
        let summary_done = mgr.summary(false, Some(&dl_dir), false);
        assert_eq!(summary_done.active_count, 0);
        assert!(summary_done.unseen_completed);
        assert_eq!(summary_done.items.len(), 1);
        assert!(summary_done.items[0].exists);

        // Start a second download and leave it in-progress across reload -> should become Interrupted.
        let _ = mgr.register_before_download(
            43,
            "https://example.com/big.iso".into(),
            "https://example.com/big.iso".into(),
            "big.iso",
            "application/octet-stream".into(),
            5000,
            Some(&dl_dir),
        );

        let reloaded = DownloadManager::load(data_tmp.path().to_path_buf());
        let sum = reloaded.summary(false, Some(&dl_dir), false);
        assert_eq!(sum.items.len(), 2);
        assert_eq!(sum.items[0].filename, "big.iso");
        assert_eq!(sum.items[0].state, DownloadStatus::Interrupted);
        assert_eq!(sum.items[1].filename, "app.dmg");
        assert_eq!(sum.items[1].state, DownloadStatus::Complete);
        assert!(sum.items[1].exists);
    }
}
