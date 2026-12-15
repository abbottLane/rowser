//! Assistant engines other than Gemini/agy:
//!
//! - **Claude account** via the Claude Code CLI (`claude -p`, Claude.ai subscription login)
//! - **ChatGPT account** via the Codex CLI (`codex exec`, ChatGPT login)
//! - **API keys** for Anthropic, OpenAI and OpenRouter (streamed over HTTPS with `ureq`)
//!
//! Account sign-in runs the CLIs' own login commands (`claude auth login`, `codex login`);
//! API keys live in the macOS Keychain (a 0600 file elsewhere), never in `workspace.json`.

use super::assistant::{ActiveAgyRun, AssistantEvent, StreamLine, extract_rowser_actions};
use serde::Serialize;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Providers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provider {
    Gemini,
    Claude,
    Codex,
    Anthropic,
    OpenAi,
    OpenRouter,
}

impl Provider {
    pub const ALL: [Provider; 6] = [
        Provider::Gemini,
        Provider::Claude,
        Provider::Codex,
        Provider::Anthropic,
        Provider::OpenAi,
        Provider::OpenRouter,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Provider::Gemini => "gemini",
            Provider::Claude => "claude",
            Provider::Codex => "codex",
            Provider::Anthropic => "anthropic",
            Provider::OpenAi => "openai",
            Provider::OpenRouter => "openrouter",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    pub fn label(self) -> &'static str {
        match self {
            Provider::Gemini => "Gemini — Google account (agy)",
            Provider::Claude => "Claude — Claude account (Claude Code)",
            Provider::Codex => "ChatGPT — OpenAI account (Codex)",
            Provider::Anthropic => "Claude — Anthropic API key",
            Provider::OpenAi => "OpenAI — API key",
            Provider::OpenRouter => "OpenRouter — API key",
        }
    }

    /// Short uppercase name used for message headers and the panel title.
    pub fn short(self) -> &'static str {
        match self {
            Provider::Gemini => "GEMINI",
            Provider::Claude | Provider::Anthropic => "CLAUDE",
            Provider::Codex => "CHATGPT",
            Provider::OpenAi => "OPENAI",
            Provider::OpenRouter => "OPENROUTER",
        }
    }

    /// Name the model is told it has in the system instructions.
    pub fn assistant_name(self) -> &'static str {
        match self {
            Provider::Gemini => "Gemini",
            Provider::Claude | Provider::Anthropic => "Claude",
            Provider::Codex | Provider::OpenAi => "ChatGPT",
            Provider::OpenRouter => "an AI assistant",
        }
    }

    /// What runs the turns, shown as "Powered by …".
    pub fn engine(self) -> &'static str {
        match self {
            Provider::Gemini => "agy CLI",
            Provider::Claude => "Claude Code",
            Provider::Codex => "Codex CLI",
            Provider::Anthropic => "Anthropic API",
            Provider::OpenAi => "OpenAI API",
            Provider::OpenRouter => "OpenRouter",
        }
    }

    /// Model used when the model field is left blank ("" = the CLI's own default).
    pub fn default_model(self) -> &'static str {
        match self {
            Provider::Gemini | Provider::Codex => "",
            Provider::Claude => "sonnet",
            Provider::Anthropic => "claude-sonnet-5-5",
            Provider::OpenAi => "gpt-5.4",
            Provider::OpenRouter => "anthropic/claude-sonnet-5.5",
        }
    }

    pub fn uses_api_key(self) -> bool {
        matches!(self, Provider::Anthropic | Provider::OpenAi | Provider::OpenRouter)
    }

    pub fn key_placeholder(self) -> &'static str {
        match self {
            Provider::Anthropic => "Anthropic API key (sk-ant-…)",
            Provider::OpenAi => "OpenAI API key (sk-…)",
            Provider::OpenRouter => "OpenRouter API key (sk-or-…)",
            _ => "",
        }
    }

    pub fn key_url(self) -> &'static str {
        match self {
            Provider::Anthropic => "https://console.anthropic.com/settings/keys",
            Provider::OpenAi => "https://platform.openai.com/api-keys",
            Provider::OpenRouter => "https://openrouter.ai/settings/keys",
            _ => "",
        }
    }
}

/// Status of one provider, sent to the assistant panel.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ProviderInfo {
    pub id: String,
    pub label: String,
    pub short: String,
    pub engine: String,
    /// Can run a turn right now.
    pub ready: bool,
    /// Human-readable status ("Signed in as …", "No API key", …).
    pub status: String,
    /// What the status pill does when clicked: `sign_in`, `set_key`, `install` or "".
    pub action: String,
    pub uses_key: bool,
    pub has_key: bool,
    pub key_placeholder: String,
    pub key_url: String,
    /// Model chosen by the user ("" = default).
    pub model: String,
    pub default_model: String,
}

impl ProviderInfo {
    fn new(provider: Provider, model: &str) -> Self {
        Self {
            id: provider.id().into(),
            label: provider.label().into(),
            short: provider.short().into(),
            engine: provider.engine().into(),
            ready: false,
            status: String::new(),
            action: String::new(),
            uses_key: provider.uses_api_key(),
            has_key: false,
            key_placeholder: provider.key_placeholder().into(),
            key_url: provider.key_url().into(),
            model: model.into(),
            default_model: provider.default_model().into(),
        }
    }
}

/// Checks every provider (spawns CLIs / reads the keychain, so run off the UI thread).
/// Gemini's Google sign-in is checked separately with cookies.
pub fn provider_statuses(models: &dyn Fn(Provider) -> String, keys: &KeyStore) -> Vec<ProviderInfo> {
    Provider::ALL
        .into_iter()
        .map(|p| {
            let mut info = ProviderInfo::new(p, &models(p));
            match p {
                Provider::Gemini => {
                    info.ready = resolve_cli("agy").is_some();
                    info.status = if info.ready { "agy CLI ready" } else { "agy CLI not found" }.into();
                    info.action = if info.ready { "sign_in" } else { "install" }.into();
                }
                Provider::Claude => claude_status(&mut info),
                Provider::Codex => codex_status(&mut info),
                _ => {
                    info.has_key = keys.get(p).is_some();
                    info.ready = info.has_key;
                    info.status = if info.has_key { "API key saved" } else { "No API key" }.into();
                    info.action = "set_key".into();
                }
            }
            info
        })
        .collect()
}

fn claude_status(info: &mut ProviderInfo) {
    let Some(bin) = resolve_cli("claude") else {
        info.status = "Claude Code not installed".into();
        info.action = "install".into();
        return;
    };
    let mut cmd = cli_command(&bin);
    cmd.args(["auth", "status", "--json"]);
    strip_api_keys(&mut cmd);
    let parsed = run_with_timeout(cmd, Duration::from_secs(15))
        .and_then(|out| serde_json::from_slice::<serde_json::Value>(&out.stdout).ok());
    let logged_in = parsed.as_ref().and_then(|v| v["loggedIn"].as_bool()).unwrap_or(false);
    if logged_in {
        let who = parsed
            .as_ref()
            .and_then(|v| v["email"].as_str().or(v["orgName"].as_str()))
            .unwrap_or("your Claude account");
        info.ready = true;
        info.status = format!("Signed in as {who}");
        info.action = "sign_in".into(); // lets the user switch accounts
    } else {
        info.status = "Not signed in".into();
        info.action = "sign_in".into();
    }
}

fn codex_status(info: &mut ProviderInfo) {
    let Some(bin) = resolve_cli("codex") else {
        info.status = "Codex CLI not installed".into();
        info.action = "install".into();
        return;
    };
    let mut cmd = cli_command(&bin);
    cmd.args(["login", "status"]);
    let out = run_with_timeout(cmd, Duration::from_secs(15));
    let text = out
        .as_ref()
        .map(|o| format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
        .unwrap_or_default();
    let line = text.lines().map(str::trim).find(|l| l.starts_with("Logged in")).map(str::to_string);
    if let (Some(line), true) = (line, out.as_ref().is_some_and(|o| o.status.success())) {
        info.ready = true;
        info.status = line;
        info.action = "sign_in".into();
    } else {
        info.status = "Not signed in".into();
        info.action = "sign_in".into();
    }
}

// ---------------------------------------------------------------------------
// CLI discovery (Dock-launched apps get a minimal PATH)
// ---------------------------------------------------------------------------

fn extra_bin_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for rel in [
            ".local/bin",
            ".claude/local",
            ".bun/bin",
            ".npm-global/bin",
            ".volta/bin",
            ".local/share/mise/shims",
            ".cargo/bin",
        ] {
            dirs.push(home.join(rel));
        }
    }
    for abs in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        dirs.push(PathBuf::from(abs));
    }
    dirs
}

/// `PATH` for child CLIs: the inherited PATH plus the usual user/Homebrew bin dirs.
pub fn child_path_env() -> std::ffi::OsString {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    for d in extra_bin_dirs() {
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    std::env::join_paths(dirs).unwrap_or_default()
}

/// Finds a CLI on PATH or in the usual install locations.
pub fn resolve_cli(name: &str) -> Option<PathBuf> {
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    path_dirs
        .into_iter()
        .chain(extra_bin_dirs())
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn cli_command(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env("PATH", child_path_env())
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// Make the CLIs use the signed-in account rather than a key from the environment.
fn strip_api_keys(cmd: &mut Command) {
    cmd.env_remove("ANTHROPIC_API_KEY").env_remove("ANTHROPIC_AUTH_TOKEN");
}

fn run_with_timeout(mut cmd: Command, timeout: Duration) -> Option<Output> {
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// API keys
// ---------------------------------------------------------------------------

/// Stores API keys per provider and per Rowser profile (data dir).
#[derive(Debug, Clone)]
pub struct KeyStore {
    data_dir: PathBuf,
}

#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "Rowser Assistant";

/// Keys are pasted by the user; strictly allowlist URL/API-key safe ASCII characters
/// (eliminating any quoting/escaping ambiguity for macOS `security -i`).
pub fn is_plausible_api_key(key: &str) -> bool {
    (8..=512).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'+' | b'/' | b'='))
}

impl KeyStore {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    #[cfg(target_os = "macos")]
    fn account(&self, provider: Provider) -> String {
        // FNV-1a of the data dir so separate profiles keep separate keys.
        let mut hash: u32 = 0x811c_9dc5;
        for b in self.data_dir.to_string_lossy().bytes() {
            hash = (hash ^ b as u32).wrapping_mul(0x0100_0193);
        }
        format!("{}-{hash:08x}", provider.id())
    }

    #[cfg(target_os = "macos")]
    pub fn get(&self, provider: Provider) -> Option<String> {
        let out = Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", KEYCHAIN_SERVICE, "-a", &self.account(provider), "-w"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let key = String::from_utf8(out.stdout).ok()?.trim().to_string();
        (out.status.success() && !key.is_empty()).then_some(key)
    }

    /// Saves (or with an empty key, deletes) a provider's key.
    #[cfg(target_os = "macos")]
    pub fn set(&self, provider: Provider, key: &str) -> Result<(), String> {
        let account = self.account(provider);
        if key.is_empty() {
            let _ = Command::new("/usr/bin/security")
                .args(["delete-generic-password", "-s", KEYCHAIN_SERVICE, "-a", &account])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            return Ok(());
        }
        if !is_plausible_api_key(key) {
            return Err("That doesn't look like an API key.".into());
        }
        // `security -i` reads the command from stdin, so the key never appears in `ps`.
        let mut child = Command::new("/usr/bin/security")
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Could not run security: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let line = format!(
                "add-generic-password -U -s \"{KEYCHAIN_SERVICE}\" -a \"{account}\" -l \"Rowser Assistant ({})\" -w \"{key}\"\n",
                provider.label()
            );
            stdin.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if self.get(provider).as_deref() == Some(key) {
            Ok(())
        } else {
            Err(format!("Could not save the key in the Keychain. {}", String::from_utf8_lossy(&out.stderr).trim()))
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn file(&self) -> PathBuf {
        self.data_dir.join("assistant-keys.json")
    }

    #[cfg(not(target_os = "macos"))]
    fn read_all(&self) -> serde_json::Map<String, serde_json::Value> {
        std::fs::read(self.file())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    #[cfg(not(target_os = "macos"))]
    pub fn get(&self, provider: Provider) -> Option<String> {
        self.read_all().get(provider.id()).and_then(|v| v.as_str()).map(str::to_string)
    }

    #[cfg(not(target_os = "macos"))]
    pub fn set(&self, provider: Provider, key: &str) -> Result<(), String> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        if !key.is_empty() && !is_plausible_api_key(key) {
            return Err("That doesn't look like an API key.".into());
        }
        let mut all = self.read_all();
        if key.is_empty() {
            all.remove(provider.id());
        } else {
            all.insert(provider.id().into(), key.into());
        }
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.data_dir)
            .map_err(|e| e.to_string())?;
        let _ = std::fs::set_permissions(&self.data_dir, std::fs::Permissions::from_mode(0o700));
        let mut tmp = tempfile::NamedTempFile::new_in(&self.data_dir).map_err(|e| e.to_string())?;
        tmp.write_all(serde_json::Value::Object(all).to_string().as_bytes())
            .map_err(|e| e.to_string())?;
        tmp.as_file().sync_all().map_err(|e| e.to_string())?;
        tmp.persist(self.file()).map_err(|e| e.to_string())?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Sign-in (Claude Code / Codex login commands)
// ---------------------------------------------------------------------------

/// Runs the provider's login command. Login pages are opened in Rowser tabs via
/// `AssistantEvent::SignIn { state: "open_url" }`; the run ends with `done` or `failed`.
pub fn spawn_login(
    provider: Provider,
    work_dir: &Path,
    on_event: impl Fn(AssistantEvent) + Send + Sync + 'static,
) -> Arc<ActiveAgyRun> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
    let handle = Arc::new(ActiveAgyRun { cancelled: cancelled.clone(), child: child_slot.clone() });
    let id = provider.id().to_string();
    let event = move |state: &str, message: String, url: Option<String>| AssistantEvent::SignIn {
        provider: id.clone(),
        state: state.into(),
        message,
        url,
    };

    let bin_name = match provider {
        Provider::Claude => "claude",
        Provider::Codex => "codex",
        _ => {
            on_event(event("failed", "This engine has no account sign-in.".into(), None));
            return handle;
        }
    };
    let Some(bin) = resolve_cli(bin_name) else {
        on_event(event("failed", format!("`{bin_name}` is not installed."), None));
        return handle;
    };

    // A private 0o700 `open` shim on PATH: the CLI's "open the browser" call lands in Rowser.
    let _ = work_dir;
    let mut shim_builder = tempfile::Builder::new();
    shim_builder.prefix("rowser-login-").rand_bytes(8);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        shim_builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let Ok(shim_tempdir) = shim_builder.tempdir() else {
        on_event(event("failed", "Could not create private login shim directory.".into(), None));
        return handle;
    };
    let shim_dir = shim_tempdir.path().to_path_buf();
    let urls_file = shim_dir.join("urls.txt");
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let _ = opts.open(&urls_file);
    }
    let shim = shim_dir.join("open");
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o700);
        }
        if let Ok(mut f) = opts.open(&shim) {
            let _ = f.write_all(
                b"#!/bin/sh\nfor a in \"$@\"; do case \"$a\" in https://*|http://*) printf '%s\\n' \"$a\" >> \"$ROWSER_LOGIN_URLS\";; esac; done\n",
            );
        }
    }
    let mut path = std::ffi::OsString::from(shim_dir.as_os_str());
    path.push(":");
    path.push(child_path_env());

    let mut cmd = cli_command(&bin);
    match provider {
        Provider::Claude => {
            cmd.args(["auth", "login", "--claudeai"]);
            strip_api_keys(&mut cmd);
        }
        _ => {
            cmd.arg("login");
        }
    }
    cmd.env("PATH", path).env("ROWSER_LOGIN_URLS", &urls_file).stdin(Stdio::piped());

    let on_event = Arc::new(on_event);
    thread::spawn(move || {
        let _shim_tempdir = shim_tempdir;
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                on_event(event("failed", format!("Could not start sign-in: {err}"), None));
                return;
            }
        };
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let _stdin = child.stdin.take(); // keep open: closing it can abort the CLI's prompt
        if let Ok(mut g) = child_slot.lock() {
            *g = Some(child);
        }
        // Collect output (for printed URLs and error messages).
        let output = Arc::new(Mutex::new(String::new()));
        let mut readers = Vec::new();
        for pipe in [stdout.map(|s| Box::new(s) as Box<dyn Read + Send>), stderr.map(|s| Box::new(s) as Box<dyn Read + Send>)]
            .into_iter()
            .flatten()
        {
            let output = output.clone();
            readers.push(thread::spawn(move || {
                for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                    if let Ok(mut o) = output.lock() {
                        o.push_str(&line);
                        o.push('\n');
                    }
                }
            }));
        }
        on_event(event("started", "Finish signing in in the new tab…".into(), None));

        let deadline = Instant::now() + Duration::from_secs(600);
        let mut opened = 0usize;
        let mut printed_url_sent = false;
        let status = loop {
            if (cancelled.load(Ordering::Relaxed) || Instant::now() > deadline)
                && let Ok(mut g) = child_slot.lock()
                && let Some(c) = g.as_mut()
            {
                let _ = c.kill();
            }
            // URLs the CLI asked `open` to show.
            let urls: Vec<String> = std::fs::read_to_string(&urls_file)
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect();
            for url in urls.iter().skip(opened) {
                on_event(event("open_url", String::new(), Some(url.clone())));
            }
            opened = opened.max(urls.len());
            // Codex opens the system browser itself; offer the printed URL as a fallback link.
            if !printed_url_sent && opened == 0 {
                let printed = output.lock().ok().and_then(|o| printed_login_url(&o));
                if let Some(url) = printed {
                    printed_url_sent = true;
                    on_event(event("url", "Didn't see the sign-in page?".into(), Some(url)));
                }
            }
            let done = child_slot
                .lock()
                .ok()
                .and_then(|mut g| g.as_mut().and_then(|c| c.try_wait().ok().flatten()));
            if let Some(status) = done {
                break status;
            }
            thread::sleep(Duration::from_millis(300));
        };
        for r in readers {
            let _ = r.join();
        }
        if let Ok(mut g) = child_slot.lock() {
            g.take();
        }
        let text = output.lock().map(|o| o.clone()).unwrap_or_default();
        if status.success() {
            on_event(event("done", "Signed in.".into(), None));
        } else if cancelled.load(Ordering::Relaxed) {
            on_event(event("failed", "Sign-in cancelled.".into(), None));
        } else {
            let last = text.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("Sign-in did not finish.");
            on_event(event("failed", strip_ansi(last), None));
        }
    });
    handle
}

/// First `https://` URL printed by a login command.
fn printed_login_url(output: &str) -> Option<String> {
    let clean = strip_ansi(output);
    let start = clean.find("https://")?;
    let url: String = clean[start..].chars().take_while(|c| !c.is_whitespace()).collect();
    (url.len() > 12).then_some(url)
}

/// Removes ANSI escape sequences (colors and OSC 8 hyperlinks).
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            Some(']') => {
                // OSC ... terminated by BEL or ESC \
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

// ---------------------------------------------------------------------------
// CLI turns (Claude Code / Codex)
// ---------------------------------------------------------------------------

/// Parses one line of `claude -p --output-format stream-json --include-partial-messages`.
pub fn parse_claude_stream_line(line: &str) -> StreamLine {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return StreamLine::Ignore;
    };
    match v["type"].as_str().unwrap_or("") {
        "system" if v["subtype"] == "init" => v["session_id"]
            .as_str()
            .map(|s| StreamLine::ConversationId(s.to_string()))
            .unwrap_or(StreamLine::Ignore),
        "stream_event" => {
            let ev = &v["event"];
            if ev["type"] == "content_block_delta" {
                let delta = &ev["delta"];
                match delta["type"].as_str() {
                    Some("text_delta") => {
                        if let Some(t) = delta["text"].as_str().filter(|t| !t.is_empty()) {
                            return StreamLine::TextDelta(t.to_string());
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(t) = delta["thinking"].as_str().filter(|t| !t.is_empty()) {
                            return StreamLine::ThoughtDelta(t.to_string());
                        }
                    }
                    _ => {}
                }
            }
            StreamLine::Ignore
        }
        "assistant" => v["message"]["content"]
            .as_array()
            .and_then(|items| items.iter().find(|i| i["type"] == "tool_use"))
            .map(|tool| StreamLine::ToolEvent {
                name: tool["name"].as_str().unwrap_or("tool").to_string(),
                state: "ACTIVE".into(),
            })
            .unwrap_or(StreamLine::Ignore),
        "result" => {
            let is_error = v["is_error"].as_bool().unwrap_or(false);
            let response = v["result"].as_str().unwrap_or("").to_string();
            let error = is_error.then(|| {
                if response.is_empty() {
                    v["subtype"].as_str().unwrap_or("error").to_string()
                } else {
                    response.clone()
                }
            });
            StreamLine::Result {
                status: if is_error { "ERROR".into() } else { "SUCCESS".into() },
                response: if is_error { String::new() } else { response },
                error,
            }
        }
        _ => StreamLine::Ignore,
    }
}

/// Codex error messages are often a JSON API error serialized into a string.
fn tidy_error_message(msg: &str) -> String {
    serde_json::from_str::<serde_json::Value>(msg)
        .ok()
        .and_then(|v| {
            v["error"]["message"]
                .as_str()
                .or(v["message"].as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| msg.to_string())
}

/// Parses one line of `codex exec --json`.
pub fn parse_codex_stream_line(line: &str) -> StreamLine {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return StreamLine::Ignore;
    };
    match v["type"].as_str().unwrap_or("") {
        "thread.started" => v["thread_id"]
            .as_str()
            .map(|s| StreamLine::ConversationId(s.to_string()))
            .unwrap_or(StreamLine::Ignore),
        kind @ ("item.started" | "item.completed") => {
            let item = &v["item"];
            let item_type = item["type"].as_str().unwrap_or("");
            match (kind, item_type) {
                ("item.completed", "agent_message") => item["text"]
                    .as_str()
                    .filter(|t| !t.is_empty())
                    .map(|t| StreamLine::TextDelta(t.to_string()))
                    .unwrap_or(StreamLine::Ignore),
                ("item.completed", "reasoning") => item["text"]
                    .as_str()
                    .filter(|t| !t.is_empty())
                    .map(|t| StreamLine::ThoughtDelta(t.to_string()))
                    .unwrap_or(StreamLine::Ignore),
                (_, "agent_message" | "reasoning" | "error" | "todo_list") => StreamLine::Ignore,
                (_, other) => StreamLine::ToolEvent {
                    name: other.replace('_', " "),
                    state: if kind == "item.started" { "ACTIVE".into() } else { "DONE".into() },
                },
            }
        }
        "turn.completed" => StreamLine::Result { status: "SUCCESS".into(), response: String::new(), error: None },
        "turn.failed" => StreamLine::Result {
            status: "ERROR".into(),
            response: String::new(),
            error: Some(tidy_error_message(v["error"]["message"].as_str().unwrap_or("Codex turn failed"))),
        },
        "error" => StreamLine::Result {
            status: "ERROR".into(),
            response: String::new(),
            error: Some(tidy_error_message(v["message"].as_str().unwrap_or("Codex error"))),
        },
        _ => StreamLine::Ignore,
    }
}

/// One turn for a CLI engine.
pub struct CliTurn {
    pub provider: Provider,
    pub turn_id: u64,
    /// Instructions + page context + user request.
    pub prompt: String,
    /// Claude session id / Codex thread id from the previous turn.
    pub conversation_id: Option<String>,
    pub model: String,
    pub work_dir: PathBuf,
    pub screenshot_path: Option<PathBuf>,
    pub action_id_start: u64,
}

pub fn spawn_cli_turn(
    turn: CliTurn,
    on_event: impl Fn(AssistantEvent) + Send + Sync + 'static,
) -> Arc<ActiveAgyRun> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
    let handle = Arc::new(ActiveAgyRun { cancelled: cancelled.clone(), child: child_slot.clone() });
    let on_event = Arc::new(on_event);
    let CliTurn { provider, turn_id, prompt, conversation_id, model, work_dir, screenshot_path, action_id_start } = turn;

    thread::spawn(move || {
        struct CleanupFile(Option<PathBuf>);
        impl Drop for CleanupFile {
            fn drop(&mut self) {
                if let Some(p) = self.0.take() {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        let _cleanup = CleanupFile(screenshot_path.clone());
        let fail = |message: String| on_event(AssistantEvent::Error { turn_id, message });

        let (bin_name, parse): (&str, fn(&str) -> StreamLine) = match provider {
            Provider::Claude => ("claude", parse_claude_stream_line),
            _ => ("codex", parse_codex_stream_line),
        };
        let Some(bin) = resolve_cli(bin_name) else {
            fail(format!("`{bin_name}` is not installed (looked on PATH, ~/.local/bin and Homebrew)."));
            return;
        };
        let _ = std::fs::create_dir_all(&work_dir);
        let mut cmd = cli_command(&bin);
        cmd.current_dir(&work_dir).stdin(Stdio::piped());
        let model = model.trim().to_string();
        let stdin_payload = match provider {
            Provider::Claude => {
                strip_api_keys(&mut cmd);
                cmd.args([
                    "-p",
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--include-partial-messages",
                    // Answer-only with zero filesystem/shell tools: screenshots are attached inline.
                    "--tools",
                    "",
                    "--permission-mode",
                    "dontAsk",
                    "--setting-sources",
                    "",
                    "--strict-mcp-config",
                ]);
                if !model.is_empty() {
                    cmd.arg("--model").arg(&model);
                }
                if let Some(sid) = conversation_id.as_deref().filter(|s| !s.is_empty()) {
                    cmd.arg("--resume").arg(sid);
                }
                let content = if let Some(png) = screenshot_path
                    .as_ref()
                    .and_then(|p| std::fs::read(p).ok())
                {
                    serde_json::json!([
                        {
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": "image/png",
                                "data": encode_base64(&png),
                            }
                        },
                        { "type": "text", "text": prompt }
                    ])
                } else {
                    serde_json::Value::String(prompt)
                };
                format!(
                    "{}\n",
                    serde_json::json!({"type": "user", "message": {"role": "user", "content": content}})
                )
            }
            _ => {
                cmd.arg("exec");
                if let Some(tid) = conversation_id.as_deref().filter(|s| !s.is_empty()) {
                    cmd.arg("resume").arg(tid);
                }
                cmd.args([
                    "--json",
                    "--skip-git-repo-check",
                    // Rowser's own settings, not the terminal's (model, hooks, MCP servers).
                    "--ignore-user-config",
                    "-c",
                    "sandbox_mode=\"read-only\"",
                    "-c",
                    "approval_policy=\"never\"",
                ]);
                if !model.is_empty() {
                    cmd.arg("-m").arg(&model);
                }
                if let Some(shot) = screenshot_path.as_ref() {
                    cmd.arg("-i").arg(shot);
                }
                cmd.arg("-");
                prompt
            }
        };

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                fail(format!("Could not launch `{bin_name}`: {err}"));
                return;
            }
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(stdin_payload.as_bytes());
        }
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stderr_text = Arc::new(Mutex::new(String::new()));
        let stderr_reader = stderr.map(|s| {
            let buf = stderr_text.clone();
            thread::spawn(move || {
                let mut text = String::new();
                let _ = BufReader::new(s).take(64 * 1024).read_to_string(&mut text);
                if let Ok(mut b) = buf.lock() {
                    *b = text;
                }
            })
        });
        if let Ok(mut g) = child_slot.lock() {
            *g = Some(child);
        }

        let mut full_text = String::new();
        let mut final_status = "SUCCESS".to_string();
        let mut final_error: Option<String> = None;
        if let Some(out) = stdout {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if cancelled.load(Ordering::Relaxed) {
                    break;
                }
                match parse(&line) {
                    StreamLine::ConversationId(cid) => {
                        on_event(AssistantEvent::ConversationId { conversation_id: cid })
                    }
                    StreamLine::TextDelta(mut delta) => {
                        // Codex sends whole messages; keep them apart.
                        if provider == Provider::Codex && !full_text.is_empty() {
                            delta.insert_str(0, "\n\n");
                        }
                        full_text.push_str(&delta);
                        on_event(AssistantEvent::TextDelta { turn_id, delta });
                    }
                    StreamLine::ThoughtDelta(delta) => on_event(AssistantEvent::ThoughtDelta { turn_id, delta }),
                    StreamLine::ToolEvent { name, state } => {
                        on_event(AssistantEvent::ToolEvent { turn_id, name, state })
                    }
                    StreamLine::Result { status, response, error } => {
                        final_status = status;
                        if error.is_some() {
                            final_error = error;
                        }
                        if full_text.is_empty() && !response.is_empty() {
                            full_text = response.clone();
                            on_event(AssistantEvent::TextDelta { turn_id, delta: response });
                        }
                    }
                    StreamLine::Ignore => {}
                }
            }
        }
        let exit_ok = child_slot
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .and_then(|mut c| c.wait().ok())
            .is_some_and(|s| s.success());
        if let Some(r) = stderr_reader {
            let _ = r.join();
        }

        if cancelled.load(Ordering::Relaxed) {
            on_event(AssistantEvent::TurnDone { turn_id, status: "CANCELLED".into(), full_text, actions: Vec::new() });
            return;
        }
        if let Some(err) = final_error
            && full_text.is_empty()
        {
            fail(err);
            return;
        }
        if !exit_ok && full_text.is_empty() {
            let err = stderr_text.lock().map(|s| s.trim().to_string()).unwrap_or_default();
            let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").to_string();
            fail(if last.is_empty() {
                format!("`{bin_name}` exited without a response. Check that you are signed in.")
            } else {
                strip_ansi(&last)
            });
            return;
        }
        let actions = extract_rowser_actions(&full_text, action_id_start);
        on_event(AssistantEvent::TurnDone { turn_id, status: final_status, full_text, actions });
    });
    handle
}

// ---------------------------------------------------------------------------
// API-key turns (Anthropic Messages / OpenAI-compatible Chat Completions)
// ---------------------------------------------------------------------------

/// A previous message in an API-key conversation (text only; screenshots aren't kept).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: &'static str,
    pub text: String,
}

pub struct ApiTurn {
    pub provider: Provider,
    pub turn_id: u64,
    pub keys: KeyStore,
    pub model: String,
    pub system: String,
    pub history: Vec<ChatMessage>,
    /// Page context + user request.
    pub user_text: String,
    pub screenshot_path: Option<PathBuf>,
    pub action_id_start: u64,
}

pub fn encode_base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// Request body for one turn.
pub fn api_request_body(provider: Provider, model: &str, system: &str, history: &[ChatMessage], user_text: &str, png: Option<&[u8]>) -> serde_json::Value {
    use serde_json::json;
    match provider {
        Provider::Anthropic => {
            let mut messages: Vec<serde_json::Value> =
                history.iter().map(|m| json!({"role": m.role, "content": m.text})).collect();
            let mut content = Vec::new();
            if let Some(png) = png {
                content.push(json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": encode_base64(png)}}));
            }
            content.push(json!({"type": "text", "text": user_text}));
            messages.push(json!({"role": "user", "content": content}));
            json!({"model": model, "max_tokens": 8192, "stream": true, "system": system, "messages": messages})
        }
        _ => {
            let mut messages = vec![json!({"role": "system", "content": system})];
            messages.extend(history.iter().map(|m| json!({"role": m.role, "content": m.text})));
            let mut content = vec![json!({"type": "text", "text": user_text})];
            if let Some(png) = png {
                content.push(json!({"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{}", encode_base64(png))}}));
            }
            messages.push(json!({"role": "user", "content": content}));
            json!({"model": model, "stream": true, "messages": messages})
        }
    }
}

/// One server-sent event `data:` payload → text/thought delta, error, or nothing.
pub fn parse_api_sse_data(provider: Provider, data: &str) -> StreamLine {
    if data == "[DONE]" {
        return StreamLine::Ignore;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(data) else {
        return StreamLine::Ignore;
    };
    if let Some(msg) = v["error"]["message"].as_str() {
        return StreamLine::Result { status: "ERROR".into(), response: String::new(), error: Some(msg.to_string()) };
    }
    match provider {
        Provider::Anthropic => {
            if v["type"] == "content_block_delta" {
                let d = &v["delta"];
                if let Some(t) = d["text"].as_str().filter(|t| !t.is_empty()) {
                    return StreamLine::TextDelta(t.to_string());
                }
                if let Some(t) = d["thinking"].as_str().filter(|t| !t.is_empty()) {
                    return StreamLine::ThoughtDelta(t.to_string());
                }
            }
            StreamLine::Ignore
        }
        _ => {
            let delta = &v["choices"][0]["delta"];
            if let Some(t) = delta["content"].as_str().filter(|t| !t.is_empty()) {
                return StreamLine::TextDelta(t.to_string());
            }
            if let Some(t) = delta["reasoning"].as_str().filter(|t| !t.is_empty()) {
                return StreamLine::ThoughtDelta(t.to_string());
            }
            StreamLine::Ignore
        }
    }
}

/// OpenAI data-residency projects must use a regional host (e.g. `us.api.openai.com`);
/// the API says which one in its error message.
pub fn regional_openai_host(error_message: &str) -> Option<String> {
    let marker = "make your request to ";
    let start = error_message.find(marker)? + marker.len();
    let host: String = error_message[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
        .collect();
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let region = host.strip_suffix(".api.openai.com")?;
    ((2..=4).contains(&region.len()) && region.bytes().all(|b| b.is_ascii_lowercase()))
        .then_some(host)
}

static OPENAI_HOST: Mutex<Option<String>> = Mutex::new(None);

fn api_endpoint(provider: Provider) -> String {
    match provider {
        Provider::Anthropic => "https://api.anthropic.com/v1/messages".into(),
        Provider::OpenRouter => "https://openrouter.ai/api/v1/chat/completions".into(),
        _ => {
            let host = OPENAI_HOST.lock().ok().and_then(|h| h.clone()).unwrap_or_else(|| "api.openai.com".into());
            format!("https://{host}/v1/chat/completions")
        }
    }
}

fn api_error_text(status: u16, body: &str) -> String {
    let detail = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().or(v["message"].as_str()).map(str::to_string))
        .unwrap_or_else(|| body.trim().chars().take(300).collect());
    match status {
        401 | 403 => format!("The API key was rejected ({status}): {detail}"),
        _ => format!("API error {status}: {detail}"),
    }
}

pub fn spawn_api_turn(
    turn: ApiTurn,
    on_event: impl Fn(AssistantEvent) + Send + Sync + 'static,
) -> Arc<ActiveAgyRun> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let handle = Arc::new(ActiveAgyRun { cancelled: cancelled.clone(), child: Arc::new(Mutex::new(None)) });
    thread::spawn(move || {
        let ApiTurn { provider, turn_id, keys, model, system, history, user_text, screenshot_path, action_id_start } = turn;
        let png = screenshot_path.as_ref().and_then(|p| std::fs::read(p).ok());
        if let Some(p) = screenshot_path {
            let _ = std::fs::remove_file(p);
        }
        let fail = |message: String| on_event(AssistantEvent::Error { turn_id, message });
        let Some(key) = keys.get(provider) else {
            fail(format!("No {} API key saved. Add one with the KEY button above.", provider.engine()));
            return;
        };
        let model = if model.trim().is_empty() { provider.default_model().to_string() } else { model.trim().to_string() };
        let body = api_request_body(provider, &model, &system, &history, &user_text, png.as_deref()).to_string();

        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(Duration::from_secs(180)))
            .build()
            .into();
        let mut regional_retry_done = false;
        let response = loop {
            let mut req = agent.post(&api_endpoint(provider)).header("content-type", "application/json");
            req = match provider {
                Provider::Anthropic => req.header("x-api-key", &key).header("anthropic-version", "2023-06-01"),
                _ => req.header("authorization", &format!("Bearer {key}")),
            };
            if provider == Provider::OpenRouter {
                req = req.header("http-referer", "https://github.com/abbottLane/rowser").header("x-title", "Rowser");
            }
            let resp = match req.send(body.as_str()) {
                Ok(r) => r,
                Err(err) => {
                    fail(format!("Could not reach {}: {err}", provider.engine()));
                    return;
                }
            };
            let status = resp.status().as_u16();
            if status < 400 {
                break resp;
            }
            let text = resp.into_body().read_to_string().unwrap_or_default();
            if provider == Provider::OpenAi && !regional_retry_done {
                let msg = serde_json::from_str::<serde_json::Value>(&text)
                    .ok()
                    .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
                    .unwrap_or_default();
                if let Some(host) = regional_openai_host(&msg) {
                    if let Ok(mut h) = OPENAI_HOST.lock() {
                        *h = Some(host);
                    }
                    regional_retry_done = true;
                    continue;
                }
            }
            fail(api_error_text(status, &text));
            return;
        };

        let mut full_text = String::new();
        let mut error = None;
        let reader = BufReader::new(response.into_body().into_reader());
        for line in reader.lines() {
            if cancelled.load(Ordering::Relaxed) {
                break;
            }
            let line = match line {
                Ok(l) => l,
                Err(err) => {
                    error = Some(format!("Connection lost: {err}"));
                    break;
                }
            };
            let Some(data) = line.strip_prefix("data:") else { continue };
            match parse_api_sse_data(provider, data.trim()) {
                StreamLine::TextDelta(delta) => {
                    full_text.push_str(&delta);
                    on_event(AssistantEvent::TextDelta { turn_id, delta });
                }
                StreamLine::ThoughtDelta(delta) => on_event(AssistantEvent::ThoughtDelta { turn_id, delta }),
                StreamLine::Result { error: Some(e), .. } => {
                    error = Some(e);
                    break;
                }
                _ => {}
            }
        }
        if cancelled.load(Ordering::Relaxed) {
            on_event(AssistantEvent::TurnDone { turn_id, status: "CANCELLED".into(), full_text, actions: Vec::new() });
            return;
        }
        if let Some(e) = error
            && full_text.is_empty()
        {
            fail(e);
            return;
        }
        let actions = extract_rowser_actions(&full_text, action_id_start);
        on_event(AssistantEvent::TurnDone { turn_id, status: "SUCCESS".into(), full_text, actions });
    });
    handle
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_ids_round_trip() {
        for p in Provider::ALL {
            assert_eq!(Provider::from_id(p.id()), Some(p));
        }
        assert_eq!(Provider::from_id("nope"), None);
    }

    #[test]
    fn parses_claude_stream() {
        assert_eq!(
            parse_claude_stream_line(r#"{"type":"system","subtype":"init","session_id":"abc"}"#),
            StreamLine::ConversationId("abc".into())
        );
        assert_eq!(
            parse_claude_stream_line(r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}}"#),
            StreamLine::TextDelta("hi".into())
        );
        assert_eq!(
            parse_claude_stream_line(r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read"}]}}"#),
            StreamLine::ToolEvent { name: "Read".into(), state: "ACTIVE".into() }
        );
        assert_eq!(
            parse_claude_stream_line(r#"{"type":"result","subtype":"success","is_error":false,"result":"done"}"#),
            StreamLine::Result { status: "SUCCESS".into(), response: "done".into(), error: None }
        );
        assert_eq!(
            parse_claude_stream_line(r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in"}"#),
            StreamLine::Result { status: "ERROR".into(), response: String::new(), error: Some("Not logged in".into()) }
        );
    }

    #[test]
    fn parses_codex_stream() {
        assert_eq!(
            parse_codex_stream_line(r#"{"type":"thread.started","thread_id":"t1"}"#),
            StreamLine::ConversationId("t1".into())
        );
        assert_eq!(
            parse_codex_stream_line(r#"{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"one"}}"#),
            StreamLine::TextDelta("one".into())
        );
        assert_eq!(
            parse_codex_stream_line(r#"{"type":"item.started","item":{"type":"command_execution"}}"#),
            StreamLine::ToolEvent { name: "command execution".into(), state: "ACTIVE".into() }
        );
        assert_eq!(
            parse_codex_stream_line(r#"{"type":"item.completed","item":{"type":"error","message":"Model metadata not found"}}"#),
            StreamLine::Ignore
        );
        let failed = r#"{"type":"turn.failed","error":{"message":"{\"type\":\"error\",\"status\":400,\"error\":{\"type\":\"invalid_request_error\",\"message\":\"Upgrade Codex\"}}"}}"#;
        assert_eq!(
            parse_codex_stream_line(failed),
            StreamLine::Result { status: "ERROR".into(), response: String::new(), error: Some("Upgrade Codex".into()) }
        );
    }

    #[test]
    fn parses_api_sse() {
        assert_eq!(
            parse_api_sse_data(Provider::Anthropic, r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}"#),
            StreamLine::TextDelta("Hi".into())
        );
        assert_eq!(
            parse_api_sse_data(Provider::OpenAi, r#"{"choices":[{"index":0,"delta":{"content":"Yo"}}]}"#),
            StreamLine::TextDelta("Yo".into())
        );
        assert_eq!(parse_api_sse_data(Provider::OpenRouter, "[DONE]"), StreamLine::Ignore);
        assert_eq!(
            parse_api_sse_data(Provider::OpenRouter, r#"{"error":{"message":"Rate limited"}}"#),
            StreamLine::Result { status: "ERROR".into(), response: String::new(), error: Some("Rate limited".into()) }
        );
    }

    #[test]
    fn finds_regional_openai_host() {
        let msg = "Attempted to access resource with incorrect regional hostname. Please make your request to us.api.openai.com";
        assert_eq!(regional_openai_host(msg).as_deref(), Some("us.api.openai.com"));
        assert_eq!(regional_openai_host("make your request to eu.api.openai.com").as_deref(), Some("eu.api.openai.com"));
        assert_eq!(regional_openai_host("make your request to evil.example.com"), None);
        assert_eq!(regional_openai_host("make your request to phishing.openai.com"), None);
        assert_eq!(regional_openai_host("other error"), None);
    }

    #[test]
    fn base64_round_trips() {
        for s in ["", "f", "fo", "foo", "foob", "fooba", "foobar"] {
            let enc = encode_base64(s.as_bytes());
            assert_eq!(super::super::assistant::decode_base64(&enc).unwrap(), s.as_bytes());
        }
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn request_bodies_attach_screenshots() {
        let history = vec![ChatMessage { role: "user", text: "a".into() }, ChatMessage { role: "assistant", text: "b".into() }];
        let a = api_request_body(Provider::Anthropic, "m", "sys", &history, "q", Some(b"png"));
        assert_eq!(a["system"], "sys");
        assert_eq!(a["messages"].as_array().unwrap().len(), 3);
        assert_eq!(a["messages"][2]["content"][0]["type"], "image");
        let o = api_request_body(Provider::OpenAi, "m", "sys", &history, "q", None);
        assert_eq!(o["messages"][0]["role"], "system");
        assert_eq!(o["messages"][3]["content"][0]["text"], "q");
    }

    #[test]
    fn login_output_helpers() {
        let out = "Opening browser…\nIf the browser didn't open, visit: \u{1b}]8;;https://claude.com/x?a=1\u{7}https://claude.com/x?a=1\u{1b}]8;;\u{7}\n";
        assert_eq!(printed_login_url(out).as_deref(), Some("https://claude.com/x?a=1"));
        assert_eq!(strip_ansi("\u{1b}[31mred\u{1b}[0m"), "red");
    }

    #[test]
    fn rejects_implausible_keys() {
        assert!(is_plausible_api_key("sk-ant-api03-abc_DEF-123"));
        assert!(!is_plausible_api_key("short"));
        assert!(!is_plausible_api_key("sk-has space-1234"));
        assert!(!is_plausible_api_key("sk-\"quote\"-1234"));
        assert!(!is_plausible_api_key("sk-semi;colon-1234"));
    }
}
