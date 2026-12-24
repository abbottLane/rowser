//! UI-thread adapter. The terminal renderer can address only its own native session.
mod input;
use super::*;
use crate::model::{TERMINAL_URL, Tab};
use crate::terminal::{
    Action, Agent, Client as BridgeClient, HerdrTarget, Pairing, Query, Request, Shell, WaitSpec,
    appearance,
};
use base64::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Terminals {
    pub(super) sessions: HashMap<String, Session>,
    // Only an explicit + Pi / + omp click launches an agent. Never replay on workspace restore.
    pub(super) launch_agent: HashMap<String, Agent>,
    pair_dir: std::path::PathBuf,
    recent: Vec<String>,
    bg_keep_awake: HashMap<String, Instant>,
    extensions_upgraded: bool,
    ticking: bool,
}

impl Terminals {
    pub(super) fn new(pair_dir: std::path::PathBuf) -> Self {
        Self {
            pair_dir,
            ..Self::default()
        }
    }

    pub(super) fn viewed(&mut self, id: &str) {
        self.recent.retain(|v| v != id);
        self.recent.insert(0, id.to_owned());
        self.recent.truncate(100);
    }

    /// Extends the temporary keep-awake window for a background tab. Returns `true`
    /// only when `terminal_tick` is active so expired entries are guaranteed to re-hide.
    pub(super) fn keep_bg_awake(&mut self, id: &str, duration: Duration) -> bool {
        if !self.ticking {
            return false;
        }
        let deadline = Instant::now() + duration;
        self.bg_keep_awake
            .entry(id.to_owned())
            .and_modify(|existing| {
                if deadline > *existing {
                    *existing = deadline;
                }
            })
            .or_insert(deadline);
        true
    }

    pub(super) fn is_bg_awake(&self, id: &str) -> bool {
        self.bg_keep_awake
            .get(id)
            .is_some_and(|deadline| Instant::now() < *deadline)
    }

    fn drain_expired_bg_awake(&mut self, now: Instant) -> Vec<String> {
        let expired: Vec<String> = self
            .bg_keep_awake
            .iter()
            .filter_map(|(id, deadline)| (now >= *deadline).then(|| id.clone()))
            .collect();
        for id in &expired {
            self.bg_keep_awake.remove(id);
        }
        expired
    }

    pub(super) fn is_plugin_connected(&self, id: &str) -> bool {
        self.sessions
            .get(id)
            .is_some_and(Session::plugin_connected)
    }

    pub(super) fn sync_auto_connect(&mut self, enabled: bool, auto_approve: bool) {
        let now = Instant::now();
        for session in self.sessions.values_mut() {
            if enabled && !session.manual_disconnect && session.scope == Scope::Off {
                session.scope = Scope::Workspace;
                session.access = Access {
                    screenshots: true,
                    control: true,
                    auto_approve,
                };
                session.next_auto_herdr = now;
            } else if !enabled {
                session.auto_discovery = None;
            }
            session.status = Value::Null;
            session.next_refresh = now;
        }
    }

    pub(super) fn sync_auto_approve(&mut self, enabled: bool) {
        let now = Instant::now();
        for session in self.sessions.values_mut() {
            if session.scope != Scope::Off && session.access.control {
                session.access.auto_approve = enabled;
                if enabled
                    && let Some(p) = session.pending.as_mut()
                    && matches!(p.stage, Stage::Confirm(_))
                {
                    p.stage = Stage::Ready;
                }
            }
            session.status = Value::Null;
            session.next_refresh = now;
        }
    }
}

fn unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Human-readable summary of what a wait was waiting for, for timeout errors.
fn wait_desc(spec: &WaitSpec) -> String {
    let mut parts = Vec::new();
    if spec.load {
        parts.push("page load".into());
    }
    if let Some(pat) = &spec.url_changed {
        parts.push(if pat.is_empty() {
            "a URL change".into()
        } else {
            format!("a URL change matching {pat:?}")
        });
    }
    if let Some(t) = &spec.text {
        parts.push(format!("text {t:?}"));
    }
    if let Some(s) = &spec.selector {
        parts.push(format!("a visible element matching {s:?}"));
    }
    parts.join(" and ")
}

fn wait_timeout(spec: &WaitSpec) -> String {
    format!(
        "Timed out after {}s waiting for {}.",
        (spec.timeout_ms / 1000).max(1),
        wait_desc(spec)
    )
}

fn folder_path(store: &WorkspaceStore, folder_id: &str) -> String {
    let mut parts = Vec::new();
    let mut cur = Some(folder_id);
    for _ in 0..16 {
        let Some(id) = cur else { break };
        let Some(folder) = store.folder(id) else { break };
        parts.push(folder.name.as_str());
        cur = folder.parent_id.as_deref();
    }
    parts.reverse();
    parts.join("/")
}

fn resolve_folder(store: &WorkspaceStore, spec: &str) -> Result<String, String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err("Folder name or ID cannot be empty.".into());
    }
    if let Some(folder) = store.folder(spec) {
        return Ok(folder.id.clone());
    }
    let needle = spec.to_ascii_lowercase();
    let path_matches: Vec<_> = store
        .state
        .folders
        .iter()
        .filter(|f| folder_path(store, &f.id).to_ascii_lowercase() == needle)
        .collect();
    if path_matches.len() == 1 {
        return Ok(path_matches[0].id.clone());
    }
    let name_matches: Vec<_> = store
        .state
        .folders
        .iter()
        .filter(|f| f.name.to_ascii_lowercase() == needle)
        .collect();
    match name_matches.len() {
        1 => Ok(name_matches[0].id.clone()),
        0 => Err(format!(
            "Folder {spec:?} not found. Run rowser folders to see available folders."
        )),
        _ => {
            let paths: Vec<_> = name_matches
                .iter()
                .map(|f| format!("{} ({})", folder_path(store, &f.id), f.id))
                .collect();
            Err(format!(
                "Folder {spec:?} is ambiguous. Specify a folder ID or full path: {}",
                paths.join(", ")
            ))
        }
    }
}

fn png_dimensions_from_b64(b64: &str) -> Option<(u32, u32)> {
    // PNG signature (8 bytes) + IHDR length/type (8 bytes) + width (4) + height (4) = 24 bytes -> 32 base64 chars.
    let prefix = b64.get(..32)?;
    let bytes = BASE64_STANDARD.decode(prefix).ok()?;
    if bytes.len() < 24 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((w, h))
}

#[derive(Default, Deserialize, Clone, Copy)]
#[serde(default)]
struct Access {
    screenshots: bool,
    control: bool,
    auto_approve: bool,
}

impl Access {
    fn check(self, query: &Query) -> Result<(), &'static str> {
        match query {
            Query::Screenshot(_) if !self.screenshots => {
                Err("Enable screenshots in Browser access and choose a scope")
            }
            Query::Act(..) | Query::Annotate(..) if !self.control => {
                Err("Enable control in Browser access and choose a scope")
            }
            Query::Annotate(_, Some(text))
                if text.is_empty() || text.chars().count() > 4000 || text.contains('\0') =>
            {
                Err("Expected 1–4000 characters of annotation text")
            }
            Query::SaveLayout(_) | Query::RestoreLayout(_) | Query::DeleteLayout(_)
                if !self.control =>
            {
                Err("Enable control in Browser access and choose a scope")
            }
            Query::SaveLayout(name) | Query::RestoreLayout(name) | Query::DeleteLayout(name)
                if name.trim().is_empty() || name.chars().count() > 80 || name.contains('\0') =>
            {
                Err("Expected a layout name of 1–80 characters")
            }
            Query::Wait(_, spec)
                if !spec.load
                    && spec.url_changed.is_none()
                    && spec.text.is_none()
                    && spec.selector.is_none() =>
            {
                Err("Wait needs --load, --url-changed, --text or --selector")
            }
            Query::Wait(_, spec)
                if spec.timeout_ms == 0
                    || spec.timeout_ms > 120_000
                    || spec.text
                        .as_ref()
                        .is_some_and(|t| t.is_empty() || t.chars().count() > 512)
                    || spec.selector
                        .as_ref()
                        .is_some_and(|s| s.is_empty() || s.chars().count() > 512)
                    || spec.url_changed.as_ref().is_some_and(|p| p.chars().count() > 512) =>
            {
                Err("Expected a timeout of 1–120 seconds and conditions of at most 512 characters")
            }
            Query::Extract(_, selector)
                if selector.is_empty() || selector.chars().count() > 512 =>
            {
                Err("Expected a CSS selector of 1–512 characters")
            }
            Query::Act(_, Action::Insert { text, .. })
                if text.is_empty() || text.chars().count() > 16000 || text.contains('\0') =>
            {
                Err("Expected 1–16000 characters of plain text")
            }
            Query::Act(_, Action::Press { key, .. }) if !input::valid_key(key) => {
                Err("Unsupported key. Use editing/navigation keys, Shift+Tab, or Mod+A/B/I/U/Z.")
            }
            Query::Act(
                _,
                Action::ClickAt {
                    x,
                    y,
                    button,
                    clicks,
                },
            ) if !input::valid_click_at(*x, *y, button.as_deref(), *clicks) => {
                Err("Expected viewport coordinates 0–10000, button left|right|middle, clicks 1–2")
            }
            Query::Act(_, Action::CreateFolder { name, .. })
                if name.trim().is_empty() || name.trim().chars().count() > 80 =>
            {
                Err("Expected a folder name between 1 and 80 characters")
            }
            Query::Act(_, Action::Navigate { url } | Action::NewTab { url, .. })
                if !valid_destination(url) =>
            {
                Err("Expected an HTTP(S) or local document URL")
            }
            _ => Ok(()),
        }
    }
}

#[derive(Default, PartialEq)]
enum Scope {
    #[default]
    Off,
    Page(String, String), // fix both tab and URL at grant time
    Folder(Option<String>),
    Workspace,
}

pub(super) fn is_web(url: &str) -> bool {
    // Web pages plus opt-in local documents: the same safe markup/PDF/image
    // whitelist the OS-open path trusts, so agents can read local study files
    // without exposing arbitrary paths on disk.
    url.starts_with("https://") || url.starts_with("http://") || super::is_safe_local_document(url)
}

fn valid_destination(url: &str) -> bool {
    if url.contains('\\') || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    if url.starts_with("file://") {
        // Opt-in local documents: safe read-only markup/PDF/image types only.
        return super::is_safe_local_document(url);
    }
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return false;
    }
    let authority = url
        .split_once("://")
        .unwrap()
        .1
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    !authority.is_empty() && !authority.contains('@')
}

impl Scope {
    fn resolve_new_tab_folder(
        &self,
        store: &WorkspaceStore,
        requested: Option<&str>,
    ) -> Result<Option<String>, String> {
        match self {
            Self::Workspace => match requested {
                None => Ok(None),
                Some(spec)
                    if spec.eq_ignore_ascii_case("none")
                        || spec.eq_ignore_ascii_case("unfiled") =>
                {
                    Ok(None)
                }
                Some(spec) => resolve_folder(store, spec).map(Some),
            },
            Self::Folder(scoped) => match requested {
                None => Ok(scoped.clone()),
                Some(spec)
                    if (spec.eq_ignore_ascii_case("none")
                        || spec.eq_ignore_ascii_case("unfiled"))
                        && scoped.is_none() =>
                {
                    Ok(None)
                }
                Some(spec) => {
                    let resolved = resolve_folder(store, spec)?;
                    if scoped.as_deref() == Some(resolved.as_str()) {
                        Ok(Some(resolved))
                    } else {
                        Err("This terminal only has access to its current folder.".into())
                    }
                }
            },
            _ => Err("Share a folder or all web tabs to open new tabs.".into()),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Workspace => "workspace",
            Self::Folder(_) => "folder",
            Self::Page(..) => "page",
        }
    }

    fn allows(&self, tab: &Tab) -> bool {
        if !is_web(&tab.url) || tab.terminal_cwd.is_some() {
            return false;
        }
        match self {
            Self::Off => false,
            Self::Page(id, url) => id == &tab.id && url == &tab.url,
            Self::Folder(folder) => folder == &tab.folder_id,
            Self::Workspace => true,
        }
    }

    fn valid(&self, store: &WorkspaceStore, owner: &str) -> bool {
        match self {
            Self::Page(id, _) => store.tab(id).is_some_and(|t| self.allows(t)),
            Self::Folder(folder) => store.tab(owner).is_some_and(|t| t.folder_id == *folder),
            _ => true,
        }
    }
}

struct Pending {
    key: String,
    id: String,
    url: String,
    request: Request,
    stage: Stage,
}

enum Stage {
    Confirm(String),
    Ready,
    Loading,
    Renderer,
    /// `Query::Wait` with text/selector conditions: next renderer probe time.
    Waiting { check_due: Instant },
    NativeInput(i32),
    ScreenshotStarting,
    Screenshot {
        rx: Receiver<Option<String>>,
        _registration: Registration,
        restore_hidden: bool,
        viewport: (i32, i32),
    },
}

enum Dispatch {
    Open(Option<String>, bool, Pending),
    MoveTab(String, Option<String>, Pending),
    CloseTab(String, Pending),
    ActivateTab(String, Pending),
    CreateFolder(String, Option<String>, Pending),
    Annotate(String, Option<String>, Pending),
    SaveLayout(String, Pending),
    RestoreLayout(String, Pending),
    DeleteLayout(String, Pending),
    Wake(String),
    Input(Browser, Pending),
    Renderer(Browser, String, String, Option<String>),
    StartScreenshot(String, String, Browser),
    RestoreHidden(String),
    Navigate(Browser, Pending),
}

pub(super) struct Session {
    shell: Shell,
    launched_agent: Option<Agent>,
    pairing: Pairing,
    discovery: Option<Receiver<Result<HerdrTarget, &'static str>>>,
    auto_discovery: Option<Receiver<Result<Option<HerdrTarget>, &'static str>>>,
    next_auto_herdr: Instant,
    target: Option<HerdrTarget>,
    manual_disconnect: bool,
    pi_seen: bool,
    shell_seen: bool,
    last_plugin_connected: bool,
    appearance: Option<Receiver<Value>>,
    scope: Scope,
    access: Access,
    last_command: Option<&'static str>,
    // Bind approvals to elements actually returned to this terminal, not agent-supplied labels.
    elements: HashMap<String, (String, String)>,
    /// Ring buffer of requests this terminal's clients made, for `rowser audit`.
    audit: VecDeque<Value>,
    pending: Option<Pending>,
    waiting: bool,
    next_refresh: Instant,
    status: Value,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Command {
    Open {
        cols: u16,
        rows: u16,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    Input {
        data: String,
    },
    OpenLink {
        url: String,
    },
    Ack,
    Discover,
    Invite {
        #[serde(default)]
        herdr: bool,
    },
    Unpair,
    Share {
        scope: String,
        agent: Option<String>,
        page: Option<String>,
        url: Option<String>,
        #[serde(default)]
        access: Access,
    },
    Decide {
        key: String,
        allow: bool,
    },
}

fn emit(browser: &Browser, value: Value) {
    let Some(frame) = browser.main_frame() else {
        return;
    };
    if CefString::from(&frame.url()).to_string() != TERMINAL_URL {
        return;
    }
    let script = CefString::from(format!("window.terminalEvent?.({value})").as_str());
    frame.execute_java_script(Some(&script), Some(&CefString::from(TERMINAL_URL)), 0);
}

impl Session {
    fn plugin_connected(&self) -> bool {
        self.scope != Scope::Off && (self.pi_seen || self.shell_seen)
    }

    fn default_access(auto_approve: bool) -> Access {
        Access {
            screenshots: true,
            control: true,
            auto_approve,
        }
    }

    fn refresh(&mut self, store: &WorkspaceStore, id: &str, last: Option<&str>) -> Option<Value> {
        let page = last.and_then(|id| store.tab(id)).filter(|t| is_web(&t.url));
        let tab = store.tab(id)?;
        let scope = self.scope.name();
        let label = match &self.scope {
            Scope::Off => "Off",
            Scope::Workspace => "All web tabs",
            Scope::Folder(Some(_)) => "This folder",
            Scope::Folder(None) => "Unfiled tabs",
            Scope::Page(page, _) => store.tab(page)?.display_title(),
        };
        let prompt = self.pending.as_ref().and_then(|p| match &p.stage {
            Stage::Confirm(description) => {
                Some(json!({"key":p.key,"description":description,"url":p.url}))
            }
            _ => None,
        });
        let status = json!({"scope":scope, "label":label, "cwd":tab.terminal_cwd, "skin":store.state.skin,
            "ready":self.shell.bridge_ready(), "command":self.last_command, "prompt":prompt,
            "piSeen":self.pi_seen, "shellSeen":self.shell_seen, "pluginConnected":self.plugin_connected(),
            "launchedAgent":self.launched_agent.map(Agent::title),
            "paired":self.pairing.paired(),"invite":self.pairing.code(),"herdr":self.pairing.herdr(),
            "screenshots":self.access.screenshots,"control":self.access.control,
            "autoConnect":store.state.agent_auto_connect,
            "autoApprove":self.access.auto_approve,"defaultAutoApprove":store.state.agent_auto_approve,
            "folder":tab.folder_id.is_some(), "page":page.map(|p| &p.id),
            "title":page.map(Tab::display_title), "url":page.map(|p| &p.url)});
        if status == self.status {
            return None;
        }
        self.status = status.clone();
        Some(status)
    }

    fn query(
        &mut self,
        store: &WorkspaceStore,
        recent: &[String],
        live: &HashMap<String, LiveTab>,
        console: &HashMap<String, VecDeque<Value>>,
    ) -> Option<Dispatch> {
        if self.pending.is_some() {
            return self.poll(store, live);
        }
        let req = self.shell.request()?;
        if Instant::now() >= req.deadline {
            return None;
        }
        self.next_refresh = Instant::now();
        match &req.client {
            BridgeClient::Pair(pin, herdr) => {
                if self.scope == Scope::Off {
                    let _ = req
                        .reply
                        .send(json!({"error":"Turn on sharing before pairing an agent."}));
                    return None;
                }
                let _ = req.reply.send(self.pairing.redeem(pin, herdr.as_deref()));
                return None;
            }
            BridgeClient::Paired(token) if !self.pairing.authorize(token) => {
                let _ = req.reply.send(
                    json!({"error":"Agent link expired or removed. Pair again with /rowser pair."}),
                );
                return None;
            }
            BridgeClient::Paired(_) => self.pi_seen = true,
            BridgeClient::Shell => self.shell_seen = true,
        }
        let command_name = match req.query {
            Query::Status => "status",
            Query::Tabs => "tabs",
            Query::Recent => "recent",
            Query::Folders => "folders",
            Query::Read(_) => "read",
            Query::Selection(_) => "selection",
            Query::Snapshot(_) => "snapshot",
            Query::Screenshot(_) => "screenshot",
            Query::Wait(..) => "wait",
            Query::Console(_) => "console",
            Query::Requests(_) => "requests",
            Query::Extract(..) => "extract",
            Query::Audit => "audit",
            Query::Note(_) => "note",
            Query::Annotate(..) => "annotate",
            Query::Layouts => "layouts",
            Query::SaveLayout(_) => "save_layout",
            Query::RestoreLayout(_) => "restore_layout",
            Query::DeleteLayout(_) => "delete_layout",
            Query::ExportLayout(_) => "export_layout",
            Query::Act(..) => "control",
        };
        if command_name != "status" || self.last_command.is_none() {
            self.last_command = Some(command_name);
        }
        let client_name = match &req.client {
            BridgeClient::Shell => "shell",
            BridgeClient::Paired(..) => "agent",
            BridgeClient::Pair(..) => "pair",
        };
        let dup_status = command_name == "status"
            && self
                .audit
                .back()
                .is_some_and(|e| e["command"] == "status" && e["client"] == client_name);
        if !dup_status {
            self.audit.push_back(json!({
                "time": unix_secs(),
                "client": client_name,
                "command": command_name,
            }));
            if self.audit.len() > 100 {
                self.audit.pop_front();
            }
        }
        if matches!(req.query, Query::Status) {
            let _ = req
                .reply
                .send(json!({"connected":true,"scope":self.scope.name(),"paired":matches!(req.client,BridgeClient::Paired(_)),
                "screenshots":self.access.screenshots,"control":self.access.control,"auto_approve":self.access.auto_approve,
                "shared_tabs":store.state.tabs.iter().filter(|t|self.scope.allows(t)).count()}));
            return None;
        }
        if matches!(req.query, Query::Audit) {
            let entries: Vec<Value> = self.audit.iter().cloned().collect();
            let _ = req.reply.send(json!(entries));
            return None;
        }
        if self.scope == Scope::Off {
            let _ = req.reply.send(
                json!({"error":"Sharing is off. Choose browser access in the terminal header."}),
            );
            return None;
        }
        if let Err(error) = self.access.check(&req.query) {
            let _ = req.reply.send(json!({"error":error}));
            return None;
        }
        let auto_approve = self.access.auto_approve || store.state.agent_auto_approve;
        let confirm_or_ready = |desc: String| {
            if auto_approve {
                Stage::Ready
            } else {
                Stage::Confirm(desc)
            }
        };
        // Creating a tab or folder needs no existing web tab or implicit default target.
        if let Query::Act(_, Action::NewTab { url, folder, activate }) = &req.query {
            let resolved_folder = match self.scope.resolve_new_tab_folder(store, folder.as_deref()) {
                Ok(f) => f,
                Err(reason) => {
                    let _ = req.reply.send(json!({"error":reason}));
                    return None;
                }
            };
            let where_desc = match resolved_folder.as_deref() {
                Some(fid) => format!(" in folder {:?}", folder_path(store, fid)),
                None => String::new(),
            };
            let kind_desc = if *activate { "tab" } else { "background tab" };
            self.pending = Some(Pending {
                key: uuid::Uuid::new_v4().to_string(),
                id: String::new(),
                url: url.clone(),
                stage: confirm_or_ready(format!(
                    "Open this URL in a new {kind_desc}{where_desc}"
                )),
                request: req,
            });
            return self.poll(store, live);
        }
        if let Query::Act(_, Action::CreateFolder { name, parent }) = &req.query {
            if self.scope != Scope::Workspace {
                let _ = req
                    .reply
                    .send(json!({"error":"Share all web tabs to create folders."}));
                return None;
            }
            let parent_desc = match parent.as_deref() {
                None => String::new(),
                Some(spec) => match resolve_folder(store, spec) {
                    Ok(pid) => format!(" under {:?}", folder_path(store, &pid)),
                    Err(reason) => {
                        let _ = req.reply.send(json!({"error":reason}));
                        return None;
                    }
                },
            };
            let trimmed = name.trim();
            self.pending = Some(Pending {
                key: uuid::Uuid::new_v4().to_string(),
                id: String::new(),
                url: String::new(),
                stage: confirm_or_ready(format!("Create folder {trimmed:?}{parent_desc}")),
                request: req,
            });
            return self.poll(store, live);
        }
        // Workspace layout snapshots. Listing/export are read-only; save/restore/delete
        // are workspace-level mutations with no target tab, control-gated and unprompted.
        if let Query::Layouts = &req.query {
            let layouts: Vec<Value> = store
                .list_layouts()
                .into_iter()
                .map(|(name, created_at, folders, tabs)| {
                    json!({"name": name, "created_at": created_at, "folders": folders, "tabs": tabs})
                })
                .collect();
            let _ = req.reply.send(json!(layouts));
            return None;
        }
        if let Query::ExportLayout(name) = &req.query {
            match store.layout_markdown(name) {
                Some(markdown) => {
                    let _ = req
                        .reply
                        .send(json!({"name": name.trim(), "markdown": markdown}));
                }
                None => {
                    let _ = req.reply.send(json!({"error":
                        "No saved layout with that name. Use rowser layouts to list them."}));
                }
            }
            return None;
        }
        if matches!(
            req.query,
            Query::SaveLayout(_) | Query::RestoreLayout(_) | Query::DeleteLayout(_)
        ) {
            self.pending = Some(Pending {
                key: uuid::Uuid::new_v4().to_string(),
                id: String::new(),
                url: String::new(),
                stage: Stage::Ready,
                request: req,
            });
            return self.poll(store, live);
        }
        if matches!(req.query, Query::Folders) {
            let folders: Vec<_> = match &self.scope {
                Scope::Workspace => store
                    .state
                    .folders
                    .iter()
                    .map(|f| {
                        json!({
                            "id": f.id,
                            "name": f.name,
                            "parent_id": f.parent_id,
                            "path": folder_path(store, &f.id),
                            "color": f.color,
                        })
                    })
                    .collect(),
                Scope::Folder(Some(fid)) => store
                    .folder(fid)
                    .map(|f| {
                        vec![json!({
                            "id": f.id,
                            "name": f.name,
                            "parent_id": f.parent_id,
                            "path": folder_path(store, &f.id),
                            "color": f.color,
                        })]
                    })
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            let _ = req.reply.send(json!(folders));
            return None;
        }
        let viewed = || {
            recent
                .iter()
                .filter_map(|id| store.tab(id))
                .filter(|t| self.scope.allows(t))
        };
        let default = match &self.scope {
            Scope::Page(id, _) => Some(id.as_str()),
            _ => viewed().next().map(|t| t.id.as_str()),
        };
        let target = match &req.query {
            Query::Status | Query::Folders | Query::Audit => unreachable!(),
            // Handled inline (Layouts/ExportLayout) or via pending (Save/Restore/Delete)
            // before this match, so they never reach target resolution.
            Query::Layouts
            | Query::SaveLayout(_)
            | Query::RestoreLayout(_)
            | Query::DeleteLayout(_)
            | Query::ExportLayout(_) => unreachable!(),
            Query::Tabs | Query::Recent => {
                let describe = |t: &Tab| {
                    let folder = t
                        .folder_id
                        .as_deref()
                        .filter(|fid| store.folder(fid).is_some())
                        .map(|fid| folder_path(store, fid));
                    json!({
                        "id": t.id,
                        "title": t.display_title(),
                        "url": t.url,
                        "folder_id": t.folder_id,
                        "folder": folder,
                        "note": t.note,
                        "loaded": live.get(&t.id).is_some_and(|l| l.browser.is_some()),
                        "current": Some(t.id.as_str()) == default,
                    })
                };
                let tabs: Vec<_> = if matches!(req.query, Query::Recent) {
                    viewed().map(describe).collect()
                } else {
                    store
                        .state
                        .tabs
                        .iter()
                        .filter(|t| self.scope.allows(t))
                        .map(describe)
                        .collect()
                };
                let _ = req.reply.send(json!(tabs));
                return None;
            }
            Query::Read(id)
            | Query::Selection(id)
            | Query::Snapshot(id)
            | Query::Screenshot(id)
            | Query::Console(id)
            | Query::Requests(id)
            | Query::Wait(id, _)
            | Query::Extract(id, _)
            | Query::Note(id)
            | Query::Annotate(id, _) => id.as_deref().or(default),
            Query::Act(id, _) => id.as_deref().or(default),
        };
        let Some(tab) = target
            .and_then(|id| store.tab(id))
            .filter(|t| self.scope.allows(t))
        else {
            let _ = req
                .reply
                .send(json!({"error":"Tab not shared. Use rowser tabs to choose an ID."}));
            return None;
        };
        if let Query::Console(_) = &req.query {
            let messages = console.get(tab.id.as_str()).cloned().unwrap_or_default();
            let _ = req
                .reply
                .send(json!({"id": tab.id, "url": tab.url, "messages": messages}));
            return None;
        }
        if let Query::Note(_) = &req.query {
            let _ = req
                .reply
                .send(json!({"id": tab.id, "url": tab.url, "note": tab.note}));
            return None;
        }
        if let Query::Act(_, Action::MoveTab { folder }) = &req.query {
            if self.scope != Scope::Workspace {
                let _ = req
                    .reply
                    .send(json!({"error":"Share all web tabs to move tabs between folders."}));
                return None;
            }
            let dest_desc = match folder.as_deref() {
                None => "Unfiled".to_string(),
                Some(spec)
                    if spec.eq_ignore_ascii_case("none")
                        || spec.eq_ignore_ascii_case("unfiled") =>
                {
                    "Unfiled".to_string()
                }
                Some(spec) => match resolve_folder(store, spec) {
                    Ok(fid) => format!("folder {:?}", folder_path(store, &fid)),
                    Err(reason) => {
                        let _ = req.reply.send(json!({"error":reason}));
                        return None;
                    }
                },
            };
            self.pending = Some(Pending {
                key: uuid::Uuid::new_v4().to_string(),
                id: tab.id.clone(),
                url: tab.url.clone(),
                stage: confirm_or_ready(format!("Move {:?} to {dest_desc}", tab.display_title())),
                request: req,
            });
            return self.poll(store, live);
        }
        if matches!(req.query, Query::Act(_, Action::CloseTab)) {
            self.pending = Some(Pending {
                key: uuid::Uuid::new_v4().to_string(),
                id: tab.id.clone(),
                url: tab.url.clone(),
                stage: confirm_or_ready(format!("Close tab {:?}", tab.display_title())),
                request: req,
            });
            return self.poll(store, live);
        }
        if matches!(req.query, Query::Act(_, Action::ActivateTab)) {
            self.pending = Some(Pending {
                key: uuid::Uuid::new_v4().to_string(),
                id: tab.id.clone(),
                url: tab.url.clone(),
                stage: confirm_or_ready(format!("Switch to tab {:?}", tab.display_title())),
                request: req,
            });
            return self.poll(store, live);
        }
        let element = match &req.query {
            Query::Act(
                _,
                Action::Click { target } | Action::Fill { target, .. },
            ) => {
                let Some((_, label)) = self.elements.get(target).filter(|(id, _)| id == &tab.id)
                else {
                    let _=req.reply.send(json!({"error":"Unknown reference. Run rowser snapshot for this tab first."}));
                    return None;
                };
                format!("{label:?} ({target})")
            }
            Query::Act(
                _,
                Action::Insert { target, .. } | Action::Press { target, .. },
            ) => match target.as_deref() {
                None | Some("@active") => "focused element".into(),
                Some(ref_id) => {
                    let Some((_, label)) =
                        self.elements.get(ref_id).filter(|(id, _)| id == &tab.id)
                    else {
                        let _=req.reply.send(json!({"error":"Unknown reference. Run rowser snapshot for this tab first, or use @active."}));
                        return None;
                    };
                    format!("{label:?} ({ref_id})")
                }
            },
            _ => String::new(),
        };
        let stage = match &req.query {
            Query::Act(_, action) => match action {
                Action::NewTab { .. }
                | Action::MoveTab { .. }
                | Action::CloseTab
                | Action::ActivateTab
                | Action::CreateFolder { .. } => {
                    unreachable!()
                }
                Action::ClickAt {
                    x,
                    y,
                    button,
                    clicks,
                } => {
                    let verb = if *clicks == Some(2) {
                        "Double-click"
                    } else if button.as_deref() == Some("right") {
                        "Right-click"
                    } else if button.as_deref() == Some("middle") {
                        "Middle-click"
                    } else {
                        "Click"
                    };
                    confirm_or_ready(format!("{verb} at ({x}, {y})"))
                }
                Action::Insert { text, .. } => {
                    confirm_or_ready(format!("Insert {text:?} at {element}"))
                }
                Action::Press { key, .. } => {
                    confirm_or_ready(format!("Press {key} on {element}"))
                }
                Action::Click { .. } => confirm_or_ready(format!("Click {element}")),
                Action::Fill { value, .. } => {
                    confirm_or_ready(format!("Fill {element} with {value:?}"))
                }
                Action::Navigate { url } => confirm_or_ready(format!("Navigate to {url}")),
                Action::Reload => confirm_or_ready("Reload page".into()),
                Action::Scroll { .. } => Stage::Ready,
            },
            _ => Stage::Ready,
        };
        let key = format!("terminal:page:{}", uuid::Uuid::new_v4());
        self.pending = Some(Pending {
            key,
            id: tab.id.clone(),
            url: tab.url.clone(),
            request: req,
            stage,
        });
        self.poll(store, live)
    }

    fn poll(
        &mut self,
        store: &WorkspaceStore,
        live: &HashMap<String, LiveTab>,
    ) -> Option<Dispatch> {
        Self::poll_pending(
            &mut self.pending,
            &self.scope,
            self.access,
            &self.pairing,
            store,
            live,
        )
    }

    // Keep the approval/loading state machine independent of the terminal PTY.
    fn poll_pending(
        pending: &mut Option<Pending>,
        scope: &Scope,
        access: Access,
        pairing: &Pairing,
        store: &WorkspaceStore,
        live: &HashMap<String, LiveTab>,
    ) -> Option<Dispatch> {
        let mut p = pending.take()?;
        let restore_if_screenshot = |stage: &Stage, id: &str| -> Option<Dispatch> {
            matches!(stage, Stage::Screenshot { restore_hidden: true, .. })
                .then(|| Dispatch::RestoreHidden(id.to_owned()))
        };
        let fail = |p: Pending, error: &str| {
            let restore = restore_if_screenshot(&p.stage, &p.id);
            let _ = p.request.reply.send(json!({"error":error}));
            restore
        };
        if matches!(&p.request.client, BridgeClient::Paired(token) if !pairing.authorize(token)) {
            return fail(p, "Agent link expired. Run /rowser pair.");
        }
        if let Err(reason) = access.check(&p.request.query) {
            return fail(p, reason);
        }
        // Waits have their own deadline handling so timeouts describe the condition.
        if matches!(p.request.query, Query::Wait(_, _)) {
            let Query::Wait(_, spec) = &p.request.query else {
                unreachable!()
            };
            let spec = spec.clone();
            return Self::poll_wait(p, spec, scope, store, live, pending);
        }
        if Instant::now() + Duration::from_millis(250) >= p.request.deadline {
            return fail(p, "Browser request timed out");
        }
        if let Query::Act(_, Action::NewTab { folder, activate, .. }) = &p.request.query {
            let folder = folder.clone();
            let activate = *activate;
            let Ok(resolved) = scope.resolve_new_tab_folder(store, folder.as_deref()) else {
                return fail(p, "Sharing or folder changed");
            };
            if matches!(p.stage, Stage::Ready) {
                return Some(Dispatch::Open(resolved, activate, p));
            }
            *pending = Some(p);
            return None;
        }
        if let Query::Act(_, Action::CreateFolder { name, parent }) = &p.request.query {
            if *scope != Scope::Workspace {
                return fail(p, "Sharing changed");
            }
            let name = name.trim().to_owned();
            let resolved_parent = match parent.as_deref() {
                None => None,
                Some(spec) => match resolve_folder(store, spec) {
                    Ok(pid) => Some(pid),
                    Err(reason) => return fail(p, &reason),
                },
            };
            if matches!(p.stage, Stage::Ready) {
                return Some(Dispatch::CreateFolder(name, resolved_parent, p));
            }
            *pending = Some(p);
            return None;
        }
        // Workspace layout snapshots are workspace-level (no target tab) and always
        // dispatched at Stage::Ready; they were control-gated in Access::check.
        if let Query::SaveLayout(name) = &p.request.query {
            let name = name.trim().to_owned();
            return Some(Dispatch::SaveLayout(name, p));
        }
        if let Query::DeleteLayout(name) = &p.request.query {
            let name = name.trim().to_owned();
            return Some(Dispatch::DeleteLayout(name, p));
        }
        if let Query::RestoreLayout(name) = &p.request.query {
            let name = name.trim().to_owned();
            return Some(Dispatch::RestoreLayout(name, p));
        }
        let Some(tab) = store
            .tab(&p.id)
            .filter(|t| t.url == p.url && scope.allows(t))
        else {
            return fail(p, "Tab changed or access revoked");
        };
        if let Query::Annotate(_, note) = &p.request.query {
            // Benign, control-gated metadata write; no per-action prompt.
            let id = p.id.clone();
            let note = note.clone();
            return Some(Dispatch::Annotate(id, note, p));
        }
        if let Query::Act(_, Action::MoveTab { folder }) = &p.request.query {
            if *scope != Scope::Workspace {
                return fail(p, "Sharing changed");
            }
            let resolved = match folder.as_deref() {
                None => None,
                Some(spec)
                    if spec.eq_ignore_ascii_case("none")
                        || spec.eq_ignore_ascii_case("unfiled") =>
                {
                    None
                }
                Some(spec) => match resolve_folder(store, spec) {
                    Ok(fid) => Some(fid),
                    Err(reason) => return fail(p, &reason),
                },
            };
            if matches!(p.stage, Stage::Ready) {
                let id = p.id.clone();
                return Some(Dispatch::MoveTab(id, resolved, p));
            }
            *pending = Some(p);
            return None;
        }
        if matches!(p.request.query, Query::Act(_, Action::CloseTab)) {
            if matches!(p.stage, Stage::Ready) {
                let id = p.id.clone();
                return Some(Dispatch::CloseTab(id, p));
            }
            *pending = Some(p);
            return None;
        }
        if matches!(p.request.query, Query::Act(_, Action::ActivateTab)) {
            if matches!(p.stage, Stage::Ready) {
                let id = p.id.clone();
                return Some(Dispatch::ActivateTab(id, p));
            }
            *pending = Some(p);
            return None;
        }
        // Never load a page just to enumerate tabs, or before an action is approved.
        // Wait for the first navigation, but do not replay an action after a redirect.
        if matches!(p.stage, Stage::Confirm(_)) {
            *pending = Some(p);
            return None;
        }
        let live_tab = live.get(&p.id);
        if matches!(p.stage, Stage::Ready | Stage::Loading) {
            if live_tab.is_none() && !access.control {
                return fail(p, "Tab asleep. Open it or enable control for automatic wake.");
            }
            if live_tab.is_none() && matches!(p.stage, Stage::Loading) {
                return fail(p, "Tab closed or could not wake. Inspect again.");
            }
            if live_tab.is_none_or(|l| l.browser.is_none() || l.runtime.is_loading) {
                let wake = live_tab.is_none().then(|| Dispatch::Wake(p.id.clone()));
                p.stage = Stage::Loading;
                *pending = Some(p);
                return wake;
            }
        }
        let Some(browser) = live_tab.and_then(|l| l.browser.as_ref()) else {
            return fail(p, "Tab closed or asleep. Inspect again.");
        };
        if !browser
            .main_frame()
            .is_some_and(|f| CefString::from(&f.url()).to_string() == p.url)
        {
            return fail(p, "Page changed. Refresh the tab list.");
        }
        let mut dispatch = None;
        match &p.stage {
            // Waits branch off before this match; their stage is managed by poll_wait.
            Stage::Confirm(_) | Stage::Renderer | Stage::ScreenshotStarting | Stage::Waiting { .. } => (),
            Stage::NativeInput(browser_id) => {
                if browser.identifier() != *browser_id || browser.is_loading() != 0 {
                    return fail(p, "Page changed before input. Inspect again.");
                }
                return Some(Dispatch::Input(browser.clone(), p));
            }
            Stage::Screenshot {
                rx,
                restore_hidden,
                viewport,
                ..
            } => match rx.try_recv() {
                Ok(Some(data)) if data.len() < 30 * 1024 * 1024 => {
                    let restore = restore_hidden.then(|| Dispatch::RestoreHidden(p.id.clone()));
                    let mut reply = json!({
                        "id": tab.id,
                        "url": p.url,
                        "png": data,
                        "viewport": {"width": viewport.0, "height": viewport.1},
                    });
                    if let Some((iw, ih)) = png_dimensions_from_b64(&data) {
                        reply["image"] = json!({"width": iw, "height": ih});
                    }
                    let _ = p.request.reply.send(reply);
                    return restore;
                }
                Err(TryRecvError::Empty) => (),
                _ => {
                    return fail(
                        p,
                        "Viewport unavailable or too large. Open the tab and retry.",
                    );
                }
            },
            Stage::Ready | Stage::Loading => match &p.request.query {
                Query::Screenshot(_) => {
                    p.stage = Stage::ScreenshotStarting;
                    dispatch = Some(Dispatch::StartScreenshot(
                        p.id.clone(),
                        p.key.clone(),
                        browser.clone(),
                    ));
                }
                Query::Act(_, Action::Navigate { .. } | Action::Reload) => {
                    return Some(Dispatch::Navigate(browser.clone(), p));
                }
                Query::Act(_, Action::ClickAt { .. }) => {
                    return Some(Dispatch::Input(browser.clone(), p));
                }
                Query::Act(
                    _,
                    Action::Insert { target, .. } | Action::Press { target, .. },
                ) if matches!(target.as_deref(), None | Some("@active")) => {
                    return Some(Dispatch::Input(browser.clone(), p));
                }
                q => {
                    let payload = match q {
                        Query::Snapshot(_) => Some(
                            json!({"url":p.url,"action":{"kind":"snapshot"},"prefix":&uuid::Uuid::new_v4().simple().to_string()[..10]}),
                        ),
                        Query::Read(_) => Some(json!({"url":p.url,"action":{"kind":"read"}})),
                        Query::Selection(_) => {
                            Some(json!({"url":p.url,"action":{"kind":"selection"}}))
                        }
                        Query::Requests(_) => {
                            Some(json!({"url":p.url,"action":{"kind":"network"}}))
                        }
                        Query::Extract(_, selector) => Some(json!({"url":p.url,
                            "action":{"kind":"extract","selector":selector}})),
                        // Do not send key or text content to the renderer for the focus check.
                        Query::Act(
                            _,
                            Action::Insert {
                                target: Some(target),
                                ..
                            }
                            | Action::Press {
                                target: Some(target),
                                ..
                            },
                        ) => Some(json!({
                            "url":p.url, "action":{"kind":"focus", "target":target,
                            "editable": matches!(q, Query::Act(_, Action::Insert {..}))}
                        })),
                        Query::Act(_, action) => Some(json!({"url":p.url,"action":action})),
                        _ => None,
                    };
                    p.stage = Stage::Renderer;
                    dispatch = Some(Dispatch::Renderer(
                        browser.clone(),
                        p.id.clone(),
                        p.key.clone(),
                        payload.map(|v| v.to_string()),
                    ));
                }
            },
        }
        *pending = Some(p);
        dispatch
    }

    /// One tick of a `Query::Wait`. Store/runtime conditions complete without the
    /// renderer; text/selector conditions probe the page until they hold or time out.
    fn poll_wait(
        mut p: Pending,
        spec: WaitSpec,
        scope: &Scope,
        store: &WorkspaceStore,
        live: &HashMap<String, LiveTab>,
        pending: &mut Option<Pending>,
    ) -> Option<Dispatch> {
        let finish = |p: Pending, result: Value| {
            let _ = p.request.reply.send(result);
            None
        };
        let Some(tab) = store.tab(&p.id).filter(|t| scope.allows(t)) else {
            return finish(p, json!({"error":"Tab not shared. Use rowser tabs to choose an ID."}));
        };
        if live.get(&p.id).is_none() {
            return finish(p, json!({"error":"Tab asleep or closed. Open it and wait again."}));
        }
        let url_ok = match &spec.url_changed {
            None => true,
            Some(pat) => tab.url != p.url && (pat.is_empty() || tab.url.contains(pat.as_str())),
        };
        let loading = live
            .get(&p.id)
            .and_then(|l| l.browser.as_ref())
            .map(|b| b.is_loading() != 0);
        let load_ok = !spec.load || loading == Some(false);
        let expired = Instant::now() + Duration::from_millis(500) >= p.request.deadline;
        if spec.text.is_none() && spec.selector.is_none() {
            if load_ok && url_ok {
                return finish(p, json!({"id": tab.id, "url": tab.url, "ok": true}));
            }
            if expired {
                *pending = None;
                return finish(p, json!({"error": wait_timeout(&spec)}));
            }
            *pending = Some(p);
            return None;
        }
        if expired {
            *pending = None;
            return finish(p, json!({"error": wait_timeout(&spec)}));
        }
        let due = match &p.stage {
            Stage::Waiting { check_due } => *check_due,
            _ => Instant::now(),
        };
        if Instant::now() < due {
            *pending = Some(p);
            return None;
        }
        let Some(browser) = live.get(&p.id).and_then(|l| l.browser.as_ref()) else {
            *pending = None;
            return finish(p, json!({"error":"Tab asleep or closed. Open it and wait again."}));
        };
        let (key, id) = (p.key.clone(), p.id.clone());
        let payload = json!({"url": tab.url, "action": {"kind": "check",
            "text": spec.text, "selector": spec.selector}});
        p.stage = Stage::Waiting { check_due: Instant::now() + Duration::from_millis(700) };
        *pending = Some(p);
        Some(Dispatch::Renderer(
            browser.clone(),
            id,
            key,
            Some(payload.to_string()),
        ))
    }
}

impl BrowserController {
    pub fn stop_terminals(this: &Arc<Mutex<Self>>) {
        this.lock().unwrap().terminals.sessions.clear();
    }

    pub fn terminal_message(this: &Arc<Mutex<Self>>, id: &str, browser: &Browser, payload: &str) {
        let Ok(cmd) = serde_json::from_str::<Command>(payload) else {
            return;
        };
        let mut ctrl = this.lock().unwrap();
        let Some(tab) = ctrl.store.tab(id) else {
            return;
        };
        let Some(cwd) = tab.terminal_cwd.clone() else {
            return;
        };
        if !ctrl
            .live_tabs
            .get(id)
            .and_then(|l| l.browser.as_ref())
            .is_some_and(|b| b.identifier() == browser.identifier())
        {
            return;
        }
        let active = ctrl.visible_tab_id.as_deref() == Some(id);
        // A user's terminal click is independent of agent sharing and remains
        // available in scrollback after the shell exits. Never navigate the PTY.
        if let Command::OpenLink { url } = cmd {
            if active && is_safe_web_url(&url) {
                drop(ctrl);
                Self::post_open_popup_as_tab(this, id.to_owned(), url);
            }
            return;
        }
        let folder = tab.folder_id.clone();
        let mut event = None;
        if let Command::Open { cols, rows } = cmd {
            if !ctrl.terminals.extensions_upgraded {
                ctrl.terminals.extensions_upgraded = true;
                HerdrTarget::upgrade_installed_extensions();
            }
            let auto_connect = ctrl.store.state.agent_auto_connect;
            let auto_approve = ctrl.store.state.agent_auto_approve;
            let (initial_scope, initial_access) = if auto_connect {
                (Scope::Workspace, Session::default_access(auto_approve))
            } else {
                (Scope::Off, Access::default())
            };
            let now = Instant::now();
            if let Some(s) = ctrl.terminals.sessions.get_mut(id) {
                s.waiting = false;
                s.discovery = None;
                s.auto_discovery = None;
                s.next_auto_herdr = now;
                s.target = None;
                s.manual_disconnect = false;
                s.pi_seen = false;
                s.shell_seen = false;
                s.shell.resize(cols, rows);
                s.appearance = Some(appearance::load());
                s.scope = initial_scope;
                s.pairing.cancel();
                s.access = initial_access;
                s.last_command = None;
                s.elements.clear();
                s.pending = None;
                s.status = Value::Null;
                s.next_refresh = now;
            } else {
                let agent = ctrl.terminals.launch_agent.remove(id);
                let shell = match Shell::start(cwd.as_ref(), cols, rows, agent) {
                    Ok(shell) => shell,
                    Err(error) => {
                        drop(ctrl);
                        emit(browser, json!({"exit":error}));
                        return;
                    }
                };
                let pairing = Pairing::restore(&ctrl.terminals.pair_dir, id, shell.endpoint());
                ctrl.terminals.sessions.insert(
                    id.into(),
                    Session {
                        shell,
                        launched_agent: agent,
                        pairing,
                        discovery: None,
                        auto_discovery: None,
                        next_auto_herdr: now,
                        target: None,
                        manual_disconnect: false,
                        pi_seen: false,
                        shell_seen: false,
                        last_plugin_connected: false,
                        appearance: Some(appearance::load()),
                        scope: initial_scope,
                        access: initial_access,
                        last_command: None,
                        elements: HashMap::new(),
                        audit: VecDeque::new(),
                        pending: None,
                        waiting: false,
                        next_refresh: now,
                        status: Value::Null,
                    },
                );
            }
            if !ctrl.terminals.ticking {
                ctrl.terminals.ticking = true;
                drop(ctrl);
                Self::terminal_tick(this);
            }
            return;
        }
        let BrowserController {
            store, terminals, ..
        } = &mut *ctrl;
        let Some(s) = terminals.sessions.get_mut(id) else {
            return;
        };
        match cmd {
            Command::Resize { cols, rows } => s.shell.resize(cols, rows),
            Command::Input { data } => {
                if !s.shell.enqueue(data.as_bytes()) {
                    event = Some(json!({"warning":"Input buffer full; paste rejected"}));
                }
            }
            Command::Ack => s.waiting = false,
            Command::Discover if active && !s.pairing.paired() => {
                s.target = None;
                s.auto_discovery = None;
                s.discovery.get_or_insert_with(HerdrTarget::discover);
            }
            Command::Invite { herdr } if active && s.scope != Scope::Off => {
                s.target = None;
                s.auto_discovery = None;
                s.pairing.invite(herdr);
                s.next_refresh = Instant::now();
            }
            Command::Unpair if active => {
                s.target = None;
                s.auto_discovery = None;
                s.manual_disconnect = true;
                s.pi_seen = false;
                s.pending = None;
                s.elements.clear();
                if s.pairing.forget().is_err() {
                    event = Some(
                        json!({"warning":"Could not remove saved agent link. Check data directory permissions."}),
                    );
                }
                s.next_refresh = Instant::now();
            }
            Command::Decide { key, allow } if active => {
                if let Some(p) = &mut s.pending
                    && p.key == key
                    && matches!(p.stage, Stage::Confirm(_))
                {
                    if allow {
                        p.stage = Stage::Ready;
                    } else {
                        let _ = p.request.reply.send(json!({"error":"Action declined"}));
                        s.pending = None;
                    }
                    s.next_refresh = Instant::now();
                }
            }
            Command::Share {
                scope,
                agent,
                page,
                url,
                access,
            } if active => {
                let requested = match scope.as_str() {
                    "page" => page
                        .as_deref()
                        .filter(|p| Some(*p) == terminals.recent.first().map(String::as_str))
                        .and_then(|p| store.tab(p))
                        .filter(|p| is_web(&p.url) && Some(&p.url) == url.as_ref())
                        .map(|p| Scope::Page(p.id.clone(), p.url.clone()))
                        .unwrap_or_default(),
                    "folder" => Scope::Folder(folder),
                    "workspace" => Scope::Workspace,
                    _ => Scope::Off,
                };
                let target = s.target.take();
                s.discovery = None;
                s.auto_discovery = None;
                let connecting_new_agent = agent.is_some();
                if let Some(choice) = agent {
                    // A failed connection must not turn on even shell-only sharing.
                    let result = if requested == Scope::Off || s.pairing.code().is_some() {
                        Err("Sharing options changed. Open Connect agents again.")
                    } else {
                        target
                            .ok_or("Open Connect agents again to check the workspace.")
                            .and_then(|t| t.connect(&choice, &mut s.pairing))
                    };
                    if let Err(reason) = result {
                        drop(ctrl);
                        emit(browser, json!({"agentError": reason}));
                        return;
                    }
                }
                s.pending = None;
                s.scope = requested;
                s.pairing.cancel();
                s.access = if s.scope == Scope::Off {
                    s.manual_disconnect = true;
                    s.pi_seen = false;
                    s.shell_seen = false;
                    let pause = scope == "pause" && s.pairing.herdr().is_some();
                    if !pause && s.pairing.forget().is_err() {
                        event = Some(
                            json!({"warning":"Could not remove saved agent link. Check data directory permissions."}),
                        );
                    }
                    Access::default()
                } else {
                    s.manual_disconnect = false;
                    if connecting_new_agent {
                        s.pi_seen = false;
                    }
                    s.next_auto_herdr = Instant::now();
                    let mut granted = access;
                    if granted.auto_approve {
                        granted.control = true;
                    }
                    granted
                };
                s.last_command = None;
                s.elements.clear();
                s.status = Value::Null;
                s.next_refresh = Instant::now();
            }
            _ => (),
        }
        drop(ctrl);
        if let Some(event) = event {
            emit(browser, event);
        }
    }

    pub fn terminal_context(this: &Arc<Mutex<Self>>, id: &str, url: &str, key: &str, raw: &str) {
        let mut ctrl = this.lock().unwrap();
        let BrowserController {
            store,
            terminals,
            live_tabs,
            ..
        } = &mut *ctrl;
        for (owner, session) in &mut terminals.sessions {
            if !session.pending.as_ref().is_some_and(|p| p.key == key) {
                continue;
            }
            let p = session.pending.take().unwrap();
            let Some(tab) = store.tab(id) else { return };
            let revoked = (matches!(&p.request.client,BridgeClient::Paired(token) if !session.pairing.authorize(token)))
                || !session.scope.valid(store, owner)
                || !session.scope.allows(tab);
            if matches!(p.stage, Stage::Waiting { .. }) {
                // A wait re-evaluates every condition on each probe; only an invalid
                // selector ends early. A navigation during a wait is not a revocation.
                if id != p.id || revoked {
                    return;
                }
                let Ok(data) = serde_json::from_str::<Value>(raw) else {
                    return;
                };
                if data["selector_error"] == true {
                    let _ = p.request.reply
                        .send(json!({"error":"Invalid CSS selector. Inspect the page and retry."}));
                    return;
                }
                let Query::Wait(_, spec) = &p.request.query else {
                    session.pending = Some(p);
                    return;
                };
                let spec = spec.clone();
                let url_ok = match &spec.url_changed {
                    None => true,
                    Some(pat) => {
                        tab.url != p.url && (pat.is_empty() || tab.url.contains(pat.as_str()))
                    }
                };
                let load_ok = !spec.load
                    || live_tabs
                        .get(id)
                        .and_then(|l| l.browser.as_ref())
                        .is_some_and(|b| b.is_loading() == 0);
                let text_ok = spec.text.is_none() || data["text_found"] == true;
                let sel_ok = spec.selector.is_none() || data["visible"] == true;
                if url_ok && load_ok && text_ok && sel_ok {
                    let _ = p.request.reply
                        .send(json!({"id": id, "url": tab.url, "ok": true}));
                    return;
                }
                if Instant::now() + Duration::from_millis(500) >= p.request.deadline {
                    let _ = p.request.reply.send(json!({"error": wait_timeout(&spec)}));
                    return;
                }
                session.pending = Some(Pending {
                    stage: Stage::Waiting { check_due: Instant::now() + Duration::from_millis(700) },
                    ..p
                });
                return;
            }
            // A navigation, folder move, or revocation during capture must not leak a result.
            if id != p.id || url != p.url || url != tab.url || revoked {
                return;
            }
            let Ok(data) = serde_json::from_str::<Value>(raw) else {
                return;
            };
            if data["url"] != url || !matches!(p.stage, Stage::Renderer) {
                return;
            }
            if matches!(
                p.request.query,
                Query::Act(_, Action::Insert { .. } | Action::Press { .. })
            ) {
                if data["focused"] == true
                    && data.get("error").is_none()
                    && let Some(browser) = live_tabs.get(id).and_then(|l| l.browser.as_ref())
                {
                    session.pending = Some(Pending {
                        stage: Stage::NativeInput(browser.identifier()),
                        ..p
                    });
                } else {
                    let _ = p.request.reply.send(json!({"error":"Could not focus the requested control. Take a fresh snapshot."}));
                }
                return;
            }
            if matches!(p.request.query, Query::Snapshot(_) | Query::Act(..)) {
                if matches!(p.request.query, Query::Snapshot(_)) {
                    session.elements.retain(|_, (tab, _)| {
                        tab != id && store.tab(tab).is_some_and(|t| session.scope.allows(t))
                    });
                    if let Some(elements) = data["elements"].as_array() {
                        for el in elements.iter().take(120) {
                            if let (Some(reference), Some(label)) =
                                (el["ref"].as_str(), el["label"].as_str())
                            {
                                session.elements.insert(
                                    reference.into(),
                                    (
                                        id.into(),
                                        match el["frame"].as_str() {
                                            Some(frame) => format!("{label} in frame {frame}"),
                                            None => label.into(),
                                        },
                                    ),
                                );
                            }
                        }
                    }
                }
                let mut result = data;
                result["id"] = json!(id);
                let _ = p.request.reply.send(result);
                return;
            }
            if matches!(p.request.query, Query::Requests(_) | Query::Extract(..)) {
                let mut result = json!({"id": id, "url": url});
                match &p.request.query {
                    Query::Requests(_) => result["requests"] = data["requests"].clone(),
                    Query::Extract(..) => {
                        result["matches"] = data["matches"].clone();
                        result["count"] = data["count"].clone();
                    }
                    _ => unreachable!(),
                }
                let _ = p.request.reply.send(result);
                return;
            }
            if !data["selection"].is_string() {
                return;
            }
            let mut result = json!({"id":id,"title":tab.display_title(),"url":url,"selection":data["selection"],"note":tab.note});
            if matches!(p.request.query, Query::Read(_)) {
                result["text"] = data["text"].clone();
            }
            let _ = p.request.reply.send(result);
            return;
        }
    }

    fn terminal_tick(this: &Arc<Mutex<Self>>) {
        let mut events = vec![];
        let mut captures = vec![];
        let mut ctrl = this.lock().unwrap();
        let BrowserController {
            store,
            terminals,
            live_tabs,
            console_log,
            visible_tab_id,
            ..
        } = &mut *ctrl;
        let mut dirty = false;
        let mut sidebar_dirty = false;
        let now = Instant::now();
        let mut buf = Vec::new();
        // Pick at most one non-direct terminal session to auto-manage local Herdr workspace links,
        // preferring an already Herdr-linked terminal, then the visible terminal, then any eligible one.
        let herdr_owner: Option<String> = if store.state.agent_auto_connect {
            let eligible = |s: &Session| {
                s.launched_agent.is_none()
                    && !s.manual_disconnect
                    && s.scope != Scope::Off
                    && s.discovery.is_none()
                    && s.pairing.code().is_none()
                    && s.pending.is_none()
            };
            terminals
                .sessions
                .iter()
                .find(|(_, s)| eligible(s) && s.pairing.herdr().is_some())
                .or_else(|| {
                    visible_tab_id
                        .as_deref()
                        .and_then(|vid| terminals.sessions.get_key_value(vid))
                        .filter(|(_, s)| eligible(s))
                })
                .or_else(|| terminals.sessions.iter().find(|(_, s)| eligible(s)))
                .map(|(id, _)| id.clone())
        } else {
            None
        };
        terminals.sessions.retain(|id, session| {
            let Some(browser) = live_tabs.get(id).and_then(|l| l.browser.as_ref()) else {
                if session.last_plugin_connected {
                    sidebar_dirty = true;
                }
                return false;
            };
            if let Some(rx) = session.discovery.take() {
                match rx.try_recv() {
                    Ok(Ok(target)) => {
                        events.push((browser.clone(), json!({"agentTarget":target.description()})));
                        session.target = Some(target);
                    }
                    Ok(Err(reason)) => events.push((browser.clone(), json!({"agentError":reason}))),
                    Err(TryRecvError::Empty) => session.discovery = Some(rx),
                    Err(TryRecvError::Disconnected) => events.push((
                        browser.clone(),
                        json!({"agentError":"Could not check Herdr. Try again."}),
                    )),
                }
            }
            if let Some(rx) = session.auto_discovery.take() {
                match rx.try_recv() {
                    Ok(Ok(Some(target))) => {
                        if store.state.agent_auto_connect
                            && !session.manual_disconnect
                            && session.scope != Scope::Off
                            && session.pending.is_none()
                            && session.pairing.code().is_none()
                        {
                            let same_ws =
                                session.pairing.herdr() == Some(target.workspace_id());
                            if target.connect_auto(&mut session.pairing).is_ok() {
                                if !same_ws {
                                    session.pi_seen = false;
                                }
                                session.next_refresh = now;
                                session.next_auto_herdr = now + Duration::from_secs(3);
                            } else {
                                session.next_auto_herdr = now + Duration::from_secs(10);
                            }
                        }
                    }
                    Ok(Ok(None)) => {
                        session.next_auto_herdr = now + Duration::from_secs(3);
                    }
                    Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
                        session.next_auto_herdr = now + Duration::from_secs(10);
                    }
                    Err(TryRecvError::Empty) => session.auto_discovery = Some(rx),
                }
            } else if herdr_owner.as_deref() == Some(id.as_str())
                && now >= session.next_auto_herdr
            {
                if HerdrTarget::socket_exists() {
                    session.auto_discovery = Some(HerdrTarget::discover_auto(
                        session.pairing.herdr().map(str::to_owned),
                        session.pairing.route().to_path_buf(),
                        session.pairing.verifier_hash().map(str::to_owned),
                    ));
                } else {
                    session.next_auto_herdr = now + Duration::from_secs(3);
                }
            }
            if let Some(rx) = session.appearance.take() {
                match rx.try_recv() {
                    Ok(options) => events.push((browser.clone(), json!({"appearance": options}))),
                    Err(TryRecvError::Empty) => session.appearance = Some(rx),
                    Err(TryRecvError::Disconnected) => (),
                }
            }
            if !session.scope.valid(store, id) {
                session.scope = Scope::Off;
                session.pairing.cancel();
                session.access = Access::default();
                session.elements.clear();
                session.pending = None;
                session.next_refresh = now;
            }
            if now >= session.next_refresh {
                session.next_refresh = now + Duration::from_secs(1);
                if let Some(cwd) = session
                    .shell
                    .cwd()
                    .and_then(|p| p.into_os_string().into_string().ok())
                    && let Some(tab) = store.state.tabs.iter_mut().find(|t| t.id == *id)
                    && tab.terminal_cwd.as_ref() != Some(&cwd)
                {
                    tab.terminal_cwd = Some(cwd);
                    dirty = true;
                }
                if let Some(status) =
                    session.refresh(store, id, terminals.recent.first().map(String::as_str))
                {
                    events.push((browser.clone(), status));
                }
            }
            if let Some(capture) = session.query(store, &terminals.recent, live_tabs, console_log) {
                captures.push(capture);
            }
            let connected_now = session.plugin_connected();
            if connected_now != session.last_plugin_connected {
                session.last_plugin_connected = connected_now;
                sidebar_dirty = true;
            }
            // One in-flight buffer until xterm finishes parsing; large jobs backpressure through the PTY.
            match session.shell.pump((!session.waiting).then_some(&mut buf)) {
                Ok(()) if !session.waiting && !buf.is_empty() => {
                    session.waiting = true;
                    events.push((
                        browser.clone(),
                        json!({"output":BASE64_STANDARD.encode(&buf)}),
                    ));
                }
                Ok(()) => (),
                Err(_) => {
                    if session.last_plugin_connected {
                        sidebar_dirty = true;
                    }
                    events.push((browser.clone(), json!({"exit":"Shell exited"})));
                    return false;
                }
            }
            true
        });
        let expired_bg = terminals.drain_expired_bg_awake(now);
        let again = !terminals.sessions.is_empty();
        terminals.ticking = again;
        if dirty {
            ctrl.schedule_persist_locked();
        }
        drop(ctrl);
        if sidebar_dirty {
            Self::sync_ui_on_ui(this, false);
        }
        for tab_id in expired_bg {
            Self::restore_background_tab_on_ui(this, &tab_id);
        }
        for (browser, event) in events {
            emit(&browser, event);
        }
        for capture in captures {
            match capture {
                Dispatch::Open(folder, activate, p) => {
                    let (tab, folder_name) = {
                        let mut ctrl = this.lock().unwrap();
                        let tab = ctrl.store.create_tab(Some(p.url), folder, activate);
                        let folder_name = tab
                            .folder_id
                            .as_deref()
                            .filter(|fid| ctrl.store.folder(fid).is_some())
                            .map(|fid| folder_path(&ctrl.store, fid));
                        ctrl.schedule_persist_locked();
                        (tab, folder_name)
                    };
                    if activate {
                        Self::show_or_spawn_tab_on_ui(this, &tab.id, true);
                    } else {
                        Self::spawn_background_tab_on_ui(this, &tab.id);
                    }
                    Self::sync_ui_on_ui(this, false);
                    let _ = p.request.reply.send(json!({
                        "id": tab.id,
                        "url": tab.url,
                        "folder_id": tab.folder_id,
                        "folder": folder_name,
                        "requested": true
                    }));
                }
                Dispatch::MoveTab(tab_id, folder, p) => {
                    let (ok, folder_name) = {
                        let mut ctrl = this.lock().unwrap();
                        let ok = ctrl.store.move_tab(&tab_id, folder.clone(), None);
                        let folder_name = folder
                            .as_deref()
                            .filter(|fid| ctrl.store.folder(fid).is_some())
                            .map(|fid| folder_path(&ctrl.store, fid));
                        if ok {
                            ctrl.schedule_persist_locked();
                        }
                        (ok, folder_name)
                    };
                    if ok {
                        Self::sync_ui_on_ui(this, false);
                        let _ = p.request.reply.send(json!({
                            "id": tab_id,
                            "folder_id": folder,
                            "folder": folder_name,
                            "ok": true
                        }));
                    } else {
                        let _ = p
                            .request
                            .reply
                            .send(json!({"error":"Could not move tab."}));
                    }
                }
                Dispatch::CloseTab(tab_id, p) => {
                    let (is_pip_tab, was_visible) = {
                        let ctrl = this.lock().unwrap();
                        let is_pip = ctrl
                            .pip
                            .as_ref()
                            .is_some_and(|pip| pip.tab_id.as_str() == tab_id.as_str());
                        let visible = ctrl.visible_tab_id.as_deref() == Some(tab_id.as_str());
                        (is_pip, visible)
                    };
                    if is_pip_tab {
                        Self::exit_pip_on_ui(this, false);
                    }
                    let (closed, new_active) = {
                        let mut ctrl = this.lock().unwrap();
                        let res = ctrl.store.close_tab(&tab_id);
                        ctrl.terminals.bg_keep_awake.remove(&tab_id);
                        let closed = res.closed_tab.is_some();
                        if closed {
                            ctrl.schedule_persist_locked();
                        }
                        (closed, res.new_active_tab_id)
                    };
                    if closed {
                        Self::destroy_live_tabs_on_ui(this, std::slice::from_ref(&tab_id));
                        if was_visible && let Some(active_id) = new_active {
                            Self::show_or_spawn_tab_on_ui(this, &active_id, true);
                        }
                        Self::sync_ui_on_ui(this, false);
                        let _ = p.request.reply.send(json!({"id": tab_id, "closed": true}));
                    } else {
                        let _ = p
                            .request
                            .reply
                            .send(json!({"error":"Could not close tab."}));
                    }
                }
                Dispatch::ActivateTab(tab_id, p) => {
                    let ok = {
                        let mut ctrl = this.lock().unwrap();
                        let ok = ctrl.store.activate_tab(&tab_id);
                        if ok {
                            ctrl.schedule_persist_locked();
                        }
                        ok
                    };
                    if ok {
                        Self::show_or_spawn_tab_on_ui(this, &tab_id, true);
                        Self::sync_ui_on_ui(this, false);
                        let _ = p.request.reply.send(json!({"id": tab_id, "activated": true}));
                    } else {
                        let _ = p
                            .request
                            .reply
                            .send(json!({"error":"Could not activate tab."}));
                    }
                }
                Dispatch::CreateFolder(name, parent, p) => {
                    let (folder, path) = {
                        let mut ctrl = this.lock().unwrap();
                        let folder = ctrl.store.create_folder(name, None, parent);
                        let path = folder_path(&ctrl.store, &folder.id);
                        ctrl.schedule_persist_locked();
                        (folder, path)
                    };
                    Self::sync_ui_on_ui(this, false);
                    let _ = p.request.reply.send(json!({
                        "id": folder.id,
                        "name": folder.name,
                        "parent_id": folder.parent_id,
                        "path": path,
                        "ok": true
                    }));
                }
                Dispatch::Wake(id) => {
                    Self::spawn_background_tab_on_ui(this, &id);
                    Self::sync_ui_on_ui(this, false);
                }
                Dispatch::Annotate(tab_id, note, p) => {
                    let result = {
                        let mut ctrl = this.lock().unwrap();
                        match ctrl.store.set_tab_note(&tab_id, note) {
                            Some(note) => {
                                ctrl.schedule_persist_locked();
                                json!({"id": tab_id, "note": note, "ok": true})
                            }
                            None => json!({"error": "Could not annotate tab."}),
                        }
                    };
                    let _ = p.request.reply.send(result);
                }
                Dispatch::SaveLayout(name, p) => {
                    let result = {
                        let mut ctrl = this.lock().unwrap();
                        match ctrl.store.save_layout(&name) {
                            Some(saved) => {
                                ctrl.schedule_persist_locked();
                                json!({"name": saved, "ok": true})
                            }
                            None => {
                                json!({"error": "Expected a layout name of 1–80 characters."})
                            }
                        }
                    };
                    let _ = p.request.reply.send(result);
                }
                Dispatch::DeleteLayout(name, p) => {
                    let result = {
                        let mut ctrl = this.lock().unwrap();
                        if ctrl.store.delete_layout(&name) {
                            ctrl.schedule_persist_locked();
                            json!({"name": name.trim(), "deleted": true, "ok": true})
                        } else {
                            json!({"error": "No saved layout with that name."})
                        }
                    };
                    let _ = p.request.reply.send(result);
                }
                Dispatch::RestoreLayout(name, p) => {
                    let outcome = {
                        let mut ctrl = this.lock().unwrap();
                        match ctrl.store.restore_layout(&name) {
                            None => Err("No saved layout with that name. Use rowser layouts to list them.".to_string()),
                            Some((restored_ids, active)) => {
                                let live_web_ids: Vec<String> =
                                    ctrl.live_tabs.keys().cloned().collect();
                                let mut to_close = Vec::new();
                                for id in &live_web_ids {
                                    if restored_ids.contains(id) {
                                        continue;
                                    }
                                    if ctrl.store.tab(id).is_some_and(|t| {
                                        !t.is_permanent()
                                            && t.terminal_cwd.is_none()
                                            && is_web(&t.url)
                                    }) {
                                        to_close.push(id.clone());
                                    }
                                }
                                let to_spawn: Vec<String> = restored_ids
                                    .iter()
                                    .filter(|id| !ctrl.live_tabs.contains_key(*id))
                                    .cloned()
                                    .collect();
                                ctrl.schedule_persist_locked();
                                Ok((restored_ids, active, to_close, to_spawn))
                            }
                        }
                    };
                    match outcome {
                        Err(error) => {
                            let _ = p.request.reply.send(json!({"error": error}));
                        }
                        Ok((restored_ids, active, to_close, to_spawn)) => {
                            if !to_close.is_empty() {
                                Self::destroy_live_tabs_on_ui(this, &to_close);
                            }
                            for id in &to_spawn {
                                Self::spawn_background_tab_on_ui(this, id);
                            }
                            if let Some(active) = active {
                                Self::show_or_spawn_tab_on_ui(this, &active, true);
                            }
                            Self::sync_ui_on_ui(this, false);
                            let _ = p.request.reply.send(json!({
                                "name": name.trim(),
                                "restored": restored_ids.len(),
                                "closed": to_close.len(),
                                "opened": to_spawn.len(),
                                "ok": true
                            }));
                        }
                    }
                }
                Dispatch::Input(browser, p) => {
                    let Query::Act(_, action) = &p.request.query else {
                        continue;
                    };
                    let _ = Self::prepare_background_tab_on_ui(
                        this,
                        &p.id,
                        Duration::from_millis(1200),
                    );
                    let response = if input::dispatch(&browser, action).is_some() {
                        json!({"id":p.id,"url":p.url,"requested":true})
                    } else {
                        json!({"error":"Input dispatch failed. Inspect before retrying."})
                    };
                    let _ = p.request.reply.send(response);
                }
                Dispatch::Renderer(browser, tab_id, key, payload) => {
                    let _ = Self::prepare_background_tab_on_ui(
                        this,
                        &tab_id,
                        Duration::from_millis(1500),
                    );
                    send_renderer_request(
                        &browser,
                        MSG_PAGE_EXTRACT_CONTEXT,
                        Some(&key),
                        payload.as_deref(),
                    );
                }
                Dispatch::StartScreenshot(tab_id, key, browser) => {
                    let (was_bg, viewport) =
                        Self::prepare_background_tab_on_ui(this, &tab_id, Duration::ZERO);
                    let (tx, rx) = std::sync::mpsc::channel();
                    let reg = bridge::capture_viewport(
                        &browser,
                        Box::new(move |data| {
                            let _ = tx.send(data);
                        }),
                    );
                    let mut should_restore = false;
                    {
                        let mut ctrl = this.lock().unwrap();
                        let mut matched = false;
                        for session in ctrl.terminals.sessions.values_mut() {
                            if session.pending.as_ref().is_some_and(|p| p.key == key) {
                                matched = true;
                                if let Some(registration) = reg {
                                    if let Some(p) = session.pending.as_mut() {
                                        p.stage = Stage::Screenshot {
                                            rx,
                                            _registration: registration,
                                            restore_hidden: was_bg,
                                            viewport,
                                        };
                                    }
                                } else if let Some(p) = session.pending.take() {
                                    let _ = p
                                        .request
                                        .reply
                                        .send(json!({"error":"Could not start viewport capture"}));
                                    should_restore = was_bg;
                                }
                                break;
                            }
                        }
                        if !matched && was_bg {
                            should_restore = true;
                        }
                    }
                    if should_restore {
                        Self::restore_background_tab_on_ui(this, &tab_id);
                    }
                }
                Dispatch::RestoreHidden(tab_id) => {
                    Self::restore_background_tab_on_ui(this, &tab_id);
                }
                Dispatch::Navigate(browser, p) => {
                    let Some(frame) = browser.main_frame() else {
                        continue;
                    };
                    if CefString::from(&frame.url()).to_string() != p.url {
                        continue;
                    }
                    let _ = Self::prepare_background_tab_on_ui(
                        this,
                        &p.id,
                        Duration::from_secs(4),
                    );
                    match p.request.query {
                        Query::Act(_, Action::Navigate { url }) => {
                            frame.load_url(Some(&CefString::from(url.as_str())))
                        }
                        Query::Act(_, Action::Reload) => browser.reload(),
                        _ => continue,
                    }
                    let _ = p.request.reply.send(json!({"id":p.id,"requested":true}));
                }
            }
        }
        if again {
            let mut task = TerminalTick::new(this.clone());
            post_delayed_task(ThreadId::UI, Some(&mut task), 16);
        }
    }
}

wrap_task! {
    struct TerminalTick { controller: Arc<Mutex<BrowserController>>, }
    impl Task { fn execute(&self) { BrowserController::terminal_tick(&self.controller); } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_and_viewport_are_distinct_opt_ins() {
        let shot = Query::Screenshot(None);
        let click = Query::Act(
            None,
            Action::Click {
                target: "@test".into(),
            },
        );
        let access = Access::default();
        assert!(access.check(&Query::Snapshot(None)).is_ok());
        assert!(access.check(&shot).is_err() && access.check(&click).is_err());
        let control = Access {
            control: true,
            ..access
        };
        assert!(control.check(&click).is_ok() && control.check(&shot).is_err());
        assert!(
            control
                .check(&Query::Act(
                    None,
                    Action::Navigate {
                        url: "file:///tmp/page".into()
                    }
                ))
                .is_err()
        );
        let visual = Access {
            screenshots: true,
            ..access
        };
        assert!(visual.check(&shot).is_ok() && visual.check(&click).is_err());
    }

    #[test]
    fn opening_tabs_and_typing_are_scoped_control_actions() {
        let mut store = WorkspaceStore::new_default();
        let work = store.create_folder("Work".into(), None, None);
        let docs = store.create_folder("Docs".into(), None, Some(work.id.clone()));
        let control = Access {
            control: true,
            ..Default::default()
        };
        let open = |url: &str| {
            Query::Act(
                None,
                Action::NewTab {
                    url: url.into(),
                    folder: None,
                    activate: false,
                },
            )
        };
        assert!(Scope::Off.resolve_new_tab_folder(&store, None).is_err());
        assert!(
            Scope::Page("tab".into(), "https://example.com".into())
                .resolve_new_tab_folder(&store, None)
                .is_err()
        );
        assert_eq!(
            Scope::Folder(Some(work.id.clone())).resolve_new_tab_folder(&store, None),
            Ok(Some(work.id.clone()))
        );
        assert!(
            Scope::Folder(Some(work.id.clone()))
                .resolve_new_tab_folder(&store, Some("Docs"))
                .is_err()
        );
        assert_eq!(
            Scope::Workspace.resolve_new_tab_folder(&store, None),
            Ok(None)
        );
        assert_eq!(
            Scope::Workspace.resolve_new_tab_folder(&store, Some("work/docs")),
            Ok(Some(docs.id.clone()))
        );
        assert_eq!(
            Scope::Workspace.resolve_new_tab_folder(&store, Some("Docs")),
            Ok(Some(docs.id.clone()))
        );
        for url in [
            "file:///tmp",
            "rowser://terminal/",
            "javascript:alert(1)",
            "https://",
            "http://a b",
            "https://a@b",
        ] {
            assert!(control.check(&open(url)).is_err());
        }
        for q in [
            open("https://docs.new/"),
            Query::Act(
                None,
                Action::ClickAt {
                    x: 100,
                    y: 200,
                    button: None,
                    clicks: None,
                },
            ),
            Query::Act(
                None,
                Action::Press {
                    target: Some("r".into()),
                    key: "Mod+B".into(),
                },
            ),
            Query::Act(
                None,
                Action::Insert {
                    target: None,
                    text: "Hello".into(),
                },
            ),
            Query::Act(
                None,
                Action::CreateFolder {
                    name: "Demos".into(),
                    parent: None,
                },
            ),
        ] {
            assert!(Access::default().check(&q).is_err());
            assert!(control.check(&q).is_ok());
        }
        assert!(
            control
                .check(&Query::Act(
                    None,
                    Action::Insert {
                        target: Some("r".into()),
                        text: "a".repeat(16001)
                    }
                ))
                .is_err()
        );
    }

    #[test]
    fn background_loads_wait_for_permissions_and_do_not_repeat() {
        let temp = tempfile::tempdir().unwrap();
        let pairing = Pairing::restore(temp.path(), "shell", "local");
        let mut store = WorkspaceStore::new_default();
        let demos = store.create_folder("Demos".into(), None, None);
        let web = store.create_tab(Some("https://example.com/".into()), None, false);
        let live = HashMap::new();
        let request = |query, stage| {
            let (reply, rx) = std::sync::mpsc::channel();
            (
                Some(Pending {
                    key: "test".into(),
                    id: web.id.clone(),
                    url: web.url.clone(),
                    stage,
                    request: Request {
                        client: BridgeClient::Shell,
                        query,
                        deadline: Instant::now() + Duration::from_secs(5),
                        reply,
                    },
                }),
                rx,
            )
        };
        let poll = |p: &mut Option<Pending>, scope: &Scope, control| {
            Session::poll_pending(
                p,
                scope,
                Access {
                    control,
                    screenshots: false,
                    auto_approve: false,
                },
                &pairing,
                &store,
                &live,
            )
        };
        let (mut p, rx) = request(Query::Read(None), Stage::Ready);
        assert!(poll(&mut p, &Scope::Workspace, false).is_none());
        assert!(
            rx.try_recv().unwrap()["error"]
                .as_str()
                .unwrap()
                .contains("asleep")
        );
        let (mut p, _) = request(Query::Snapshot(None), Stage::Ready);
        assert!(
            matches!(poll(&mut p,&Scope::Workspace,true),Some(Dispatch::Wake(id)) if id==web.id)
        );
        assert!(poll(&mut p, &Scope::Workspace, true).is_none());
        assert!(p.is_none());
        let (mut p, _) = request(
            Query::Act(
                None,
                Action::NewTab {
                    url: web.url.clone(),
                    folder: Some("Demos".into()),
                    activate: false,
                },
            ),
            Stage::Confirm("Open".into()),
        );
        assert!(poll(&mut p, &Scope::Workspace, true).is_none());
        p.as_mut().unwrap().stage = Stage::Ready;
        assert!(matches!(
            poll(&mut p, &Scope::Workspace, true),
            Some(Dispatch::Open(Some(ref fid), false, _)) if fid == &demos.id
        ));
        assert!(p.is_none());
        let (mut p, _) = request(Query::Read(None), Stage::Ready);
        assert!(poll(&mut p, &Scope::Off, true).is_none());
        assert!(p.is_none());
    }

    #[test]
    fn recent_tabs_are_unique_and_newest_first() {
        let mut tabs = Terminals::default();
        for id in ["a", "b", "c", "b"] {
            tabs.viewed(id);
        }
        assert_eq!(tabs.recent, ["b", "c", "a"]);
    }

    #[test]
    fn sharing_is_opt_in_web_only_and_rechecks_membership() {
        let mut store = WorkspaceStore::new_default();
        let folder = store.state.folders[0].id.clone();
        let shell = store.create_terminal(Some(folder.clone()), "/tmp".into());
        let web = store.create_tab(
            Some("https://example.com/".into()),
            Some(folder.clone()),
            false,
        );
        let local = store.create_tab(Some("file:///tmp/example".into()), None, false);
        let page = Scope::Page(web.id.clone(), web.url.clone());
        let group = Scope::Folder(Some(folder));
        assert!(!Scope::default().allows(&web));
        assert!(!Scope::Workspace.allows(store.tab(&shell).unwrap()));
        assert!(!Scope::Workspace.allows(&local));
        assert!(group.allows(&web) && page.allows(&web));
        store.move_tab(&web.id, None, None);
        assert!(!group.allows(store.tab(&web.id).unwrap()));
        assert!(Scope::Workspace.allows(store.tab(&web.id).unwrap()));
        store.update_tab_url(&web.id, "https://example.com/other".into());
        assert!(!page.valid(&store, &shell));
        store.move_tab(&shell, None, None);
        assert!(!group.valid(&store, &shell));
    }

    #[test]
    fn waits_validate_conditions_and_fail_fast_when_unreachable() {
        let temp = tempfile::tempdir().unwrap();
        let pairing = Pairing::restore(temp.path(), "shell", "local");
        let mut store = WorkspaceStore::new_default();
        let web = store.create_tab(Some("https://example.com/".into()), None, false);
        let live = HashMap::new();
        // Waits are read-only: plain inspection access is enough.
        let access = Access::default();
        let spec = |load: bool| WaitSpec { timeout_ms: 30_000, load, ..Default::default() };
        assert!(access.check(&Query::Wait(None, spec(true))).is_ok());
        assert!(access
            .check(&Query::Wait(None, WaitSpec::default()))
            .unwrap_err()
            .contains("Wait needs"));
        assert!(access
            .check(&Query::Wait(None, WaitSpec { timeout_ms: 121_000, load: true, ..Default::default() }))
            .is_err());
        assert!(access
            .check(&Query::Wait(None, WaitSpec { timeout_ms: 30_000, load: true, selector: Some("x".repeat(513)), ..Default::default() }))
            .is_err());
        assert!(access.check(&Query::Extract(None, "h1".into())).is_ok());
        assert!(access.check(&Query::Extract(None, String::new())).is_err());

        let request = |query| {
            let (reply, rx) = std::sync::mpsc::channel();
            (
                Some(Pending {
                    key: "test".into(),
                    id: web.id.clone(),
                    url: web.url.clone(),
                    stage: Stage::Ready,
                    request: Request {
                        client: BridgeClient::Shell,
                        query,
                        deadline: Instant::now() + Duration::from_secs(30),
                        reply,
                    },
                }),
                rx,
            )
        };
        let poll = |p: &mut Option<Pending>| {
            Session::poll_pending(p, &Scope::Workspace, Access::default(), &pairing, &store, &live)
        };
        // A wait on a known tab without a live browser fails immediately instead of
        // burning its deadline.
        let (mut p, rx) = request(Query::Wait(None, spec(true)));
        assert!(poll(&mut p).is_none());
        assert!(rx.try_recv().unwrap()["error"].as_str().unwrap().contains("asleep"));
    }

    #[test]
    fn notes_are_read_only_and_annotate_requires_control() {
        let temp = tempfile::tempdir().unwrap();
        let pairing = Pairing::restore(temp.path(), "shell", "local");
        let mut store = WorkspaceStore::new_default();
        let web = store.create_tab(Some("https://example.com/".into()), None, false);
        let live = HashMap::new();

        // Reading a note is inspection-only: default access is enough.
        let access = Access::default();
        assert!(access.check(&Query::Note(None)).is_ok());

        // Annotating is a control action; text is validated server-side.
        assert!(access.check(&Query::Annotate(None, Some("hi".into()))).is_err());
        let control = Access { control: true, ..Access::default() };
        assert!(control.check(&Query::Annotate(None, Some("hi".into()))).is_ok());
        assert!(control.check(&Query::Annotate(None, None)).is_ok(), "clear needs control only");
        assert!(access.check(&Query::Annotate(None, None)).is_err());
        assert!(control.check(&Query::Annotate(None, Some(String::new()))).is_err());
        assert!(control.check(&Query::Annotate(None, Some("x".repeat(4001)))).is_err());
        assert!(control.check(&Query::Annotate(None, Some("ok".repeat(2000)))).is_ok());

        // Annotate dispatches through poll_pending as a benign mutation.
        let (reply, _rx) = std::sync::mpsc::channel();
        let mut p = Some(Pending {
            key: "test".into(),
            id: web.id.clone(),
            url: web.url.clone(),
            stage: Stage::Ready,
            request: Request {
                client: BridgeClient::Shell,
                query: Query::Annotate(None, Some("review".into())),
                deadline: Instant::now() + Duration::from_secs(30),
                reply,
            },
        });
        match Session::poll_pending(&mut p, &Scope::Workspace, control, &pairing, &store, &live) {
            Some(Dispatch::Annotate(id, note, _)) => {
                assert_eq!(id, web.id);
                assert_eq!(note.as_deref(), Some("review"));
            }
            _ => panic!("expected Dispatch::Annotate"),
        }
    }

    #[test]
    fn local_documents_are_opt_in_and_extension_gated() {
        // Safe read-only document types are valid destinations; arbitrary paths are not.
        assert!(valid_destination("file:///home/u/study/index.html"));
        assert!(valid_destination("file:///home/u/doc.pdf"));
        assert!(valid_destination("file:///home/u/img.PNG"));
        assert!(!valid_destination("file:///tmp"));
        assert!(!valid_destination("file:///tmp/example"));
        assert!(!valid_destination("file:///home/u/notes.txt"));

        // is_web and sharing admit exactly the same set.
        assert!(is_web("file:///home/u/study/index.html"));
        assert!(!is_web("file:///tmp/example"));
        let mut store = WorkspaceStore::new_default();
        let doc = store.create_tab(Some("file:///home/u/study/index.html".into()), None, false);
        let plain = store.create_tab(Some("file:///tmp/example".into()), None, false);
        assert!(Scope::Workspace.allows(store.tab(&doc.id).unwrap()));
        assert!(!Scope::Workspace.allows(store.tab(&plain.id).unwrap()));

        // Control-gated new-tab accepts local documents, rejects arbitrary paths.
        let control = Access { control: true, ..Access::default() };
        let open = |url: &str| {
            Query::Act(None, Action::NewTab { url: url.into(), folder: None, activate: false })
        };
        assert!(control.check(&open("file:///home/u/study/index.html")).is_ok());
        assert!(control.check(&open("file:///tmp/example")).is_err());
    }

    #[test]
    fn layout_snapshots_are_control_gated_and_dispatch() {
        let temp = tempfile::tempdir().unwrap();
        let pairing = Pairing::restore(temp.path(), "shell", "local");
        let store = WorkspaceStore::new_default();
        let live = HashMap::new();

        // Listing and exporting are read-only: default access is enough.
        let access = Access::default();
        assert!(access.check(&Query::Layouts).is_ok());
        assert!(access.check(&Query::ExportLayout("x".into())).is_ok());

        // Save/restore/delete are control actions with server-side name validation.
        assert!(access.check(&Query::SaveLayout("study".into())).is_err());
        assert!(access.check(&Query::RestoreLayout("study".into())).is_err());
        assert!(access.check(&Query::DeleteLayout("study".into())).is_err());
        let control = Access { control: true, ..Access::default() };
        assert!(control.check(&Query::SaveLayout("study".into())).is_ok());
        assert!(control.check(&Query::RestoreLayout("study".into())).is_ok());
        assert!(control.check(&Query::DeleteLayout("study".into())).is_ok());
        assert!(control.check(&Query::SaveLayout("   ".into())).is_err(), "empty name");
        assert!(control.check(&Query::SaveLayout("x".repeat(81))).is_err(), "over-long name");
        assert!(control.check(&Query::SaveLayout("a\0b".into())).is_err(), "nul byte");
        assert!(control.check(&Query::SaveLayout("x".repeat(80))).is_ok(), "80 chars ok");

        // Each mutation dispatches through poll_pending with no target tab.
        for (query, kind) in [
            (Query::SaveLayout("study".into()), "save"),
            (Query::RestoreLayout("study".into()), "restore"),
            (Query::DeleteLayout("study".into()), "delete"),
        ] {
            let (reply, _rx) = std::sync::mpsc::channel();
            let mut p = Some(Pending {
                key: "test".into(),
                id: String::new(),
                url: String::new(),
                stage: Stage::Ready,
                request: Request {
                    client: BridgeClient::Shell,
                    query,
                    deadline: Instant::now() + Duration::from_secs(30),
                    reply,
                },
            });
            match Session::poll_pending(&mut p, &Scope::Workspace, control, &pairing, &store, &live) {
                Some(Dispatch::SaveLayout(name, _)) if kind == "save" => assert_eq!(name, "study"),
                Some(Dispatch::RestoreLayout(name, _)) if kind == "restore" => assert_eq!(name, "study"),
                Some(Dispatch::DeleteLayout(name, _)) if kind == "delete" => assert_eq!(name, "study"),
                _ => panic!("expected a layout dispatch for {kind}"),
            }
        }
    }
}
