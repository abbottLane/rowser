mod terminals;

use cef::*;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use super::assistant::{
    self, ActionPayload, ActiveAgyRun, AssistantEvent, MSG_ASSISTANT_EXEC_JS,
    MSG_ASSISTANT_EXTRACT_CONTEXT,
};
use super::assistant_providers::{self, ChatMessage, KeyStore, Provider};
use super::handlers::{ChromeRole, ChromeUiClient, WebTabClient};
use super::permissions::{MediaKinds, MediaPermissions, PermissionReply};
use super::pip::{
    MSG_PIP_CSS_ENTER, MSG_PIP_CSS_EXIT, MSG_PIP_PAUSE, MSG_PIP_TOGGLE_PLAY, MSG_PROBE_VIDEO,
    PIP_BAR_URL, PipBarViewDelegate, clamp_pip_position, pip_clamped_size, pip_corner_position,
};
use super::window::{
    CHROME_BG_COLOR, EmptyPanelDelegate, PipPopoutWindowDelegate, TabBrowserViewDelegate,
    open_alloy_popup_url,
};
use crate::audio::AudioVisualizerEngine;
use crate::wake_lock::DisplayWakeLock;
use crate::github::GithubPoller;
use crate::model::persistence::{AsyncPersistenceWorker, WorkspacePersistence};
use crate::model::store::{WorkspaceStore, normalize_url_input};
use crate::model::{
    GITHUB_TAB_ID, GITHUB_URL, NEWTAB_URL, PipState, SETTINGS_URL, TabRuntimeInfo, UiCommand,
};

pub const SIDEBAR_URL: &str = "rowser://ui/sidebar.html";
pub const TOOLBAR_URL: &str = "rowser://ui/toolbar.html";

/// Subtle neon-slate frame border around the floating Window-in-Window Mini Deck.
const PIP_FRAME_COLOR: u32 = 0xFF00_B8CC;

/// Chromium's exponential zoom ratio (`zoom_factor = 1.2 ^ zoom_level`).
const ZOOM_BASE: f64 = 1.2;

/// Standard Chromium page zoom preset percentages (`Ctrl+` / `Ctrl-`).
const ZOOM_PRESETS_PERCENT: &[u32] = &[
    25, 33, 50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300, 400, 500,
];

pub(super) fn zoom_level_to_percent(level: f64) -> u32 {
    if !level.is_finite() {
        return 100;
    }
    let pct = (ZOOM_BASE.powf(level) * 100.0).round();
    (pct as u32).clamp(
        *ZOOM_PRESETS_PERCENT.first().unwrap(),
        *ZOOM_PRESETS_PERCENT.last().unwrap(),
    )
}

pub(super) fn zoom_percent_to_level(percent: u32) -> f64 {
    if percent == 100 {
        0.0
    } else {
        (percent as f64 / 100.0).ln() / ZOOM_BASE.ln()
    }
}

/// Computes the next Chromium preset zoom level when zooming in (`delta > 0`),
/// zooming out (`delta < 0`), or resetting (`delta == 0`).
pub(super) fn step_zoom_level(current_level: f64, delta: i32) -> f64 {
    if delta == 0 {
        return 0.0;
    }
    let current_pct = zoom_level_to_percent(current_level);
    let target_pct = if delta > 0 {
        ZOOM_PRESETS_PERCENT
            .iter()
            .copied()
            .find(|&p| p > current_pct)
            .unwrap_or(*ZOOM_PRESETS_PERCENT.last().unwrap())
    } else {
        ZOOM_PRESETS_PERCENT
            .iter()
            .rev()
            .copied()
            .find(|&p| p < current_pct)
            .unwrap_or(*ZOOM_PRESETS_PERCENT.first().unwrap())
    };
    zoom_percent_to_level(target_pct)
}

struct LiveTab {
    browser_view: BrowserView,
    browser: Option<Browser>,
    runtime: TabRuntimeInfo,
}

struct PipOverlay {
    tab_id: String,
    container_panel: Panel,
    content_panel: Panel,
    bar_browser: Option<Browser>,
    overlay: Option<OverlayController>,
    popout_window: Option<Window>,
    popout_allow_close: Option<Arc<AtomicBool>>,
    video_focus: bool,
    custom_pos: Option<Point>,
    drag_origin: Option<Point>,
}

struct PendingAssistantTurn {
    turn_id: u64,
    prompt: String,
    include_dom: bool,
    include_screenshot: bool,
    auto_act: bool,
    dom_json: Option<String>,
    dom_done: bool,
    screenshot_path: Option<std::path::PathBuf>,
    screenshot_done: bool,
    context_url: String,
}

struct AssistantRuntime {
    conversation_id: Option<String>,
    next_turn_id: u64,
    next_action_id: u64,
    pending_turn: Option<PendingAssistantTurn>,
    active_run: Option<Arc<ActiveAgyRun>>,
    auto_act_turns: HashSet<u64>,
    screenshot_regs: HashMap<u64, Registration>,
    /// Private 0o700 per-run directory for temporary screenshots (cleaned up on drop).
    _screenshot_tempdir: Option<tempfile::TempDir>,
    screenshot_dir: std::path::PathBuf,
    /// API keys for the API-key engines (Keychain on macOS).
    keys: KeyStore,
    /// Conversation so far for API-key engines (CLI engines keep their own sessions).
    history: Vec<ChatMessage>,
    /// User message of the in-flight API turn, added to `history` when it completes.
    history_pending_user: Option<(u64, String)>,
    /// Running `claude auth login` / `codex login`.
    login: Option<Arc<ActiveAgyRun>>,
}

/// API-key conversations keep at most this many messages.
const API_HISTORY_LIMIT: usize = 24;

fn create_private_assistant_dir() -> (Option<tempfile::TempDir>, std::path::PathBuf) {
    let mut builder = tempfile::Builder::new();
    builder.prefix("rowser-assistant-").rand_bytes(8);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    match builder.tempdir() {
        Ok(td) => {
            let path = td.path().to_path_buf();
            (Some(td), path)
        }
        Err(_) => {
            let fallback = std::env::temp_dir().join(format!("rowser-assistant-{}", uuid::Uuid::new_v4()));
            let _ = std::fs::create_dir_all(&fallback);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&fallback, std::fs::Permissions::from_mode(0o700));
            }
            (None, fallback)
        }
    }
}

fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(bytes)
}

fn is_safe_assistant_web_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.contains('\\') || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        && trimmed
            .split_once("://")
            .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
            .is_some_and(|authority| !authority.is_empty() && !authority.contains('@'))
}

fn is_safe_external_open_url(url: &str) -> bool {
    if is_safe_assistant_web_url(url) {
        return true;
    }
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("file://") {
        let path_part = lower.split(['?', '#']).next().unwrap_or(&lower);
        return [".html", ".htm", ".xhtml", ".pdf", ".svg", ".png", ".jpg", ".jpeg", ".webp"]
            .iter()
            .any(|ext| path_part.ends_with(ext));
    }
    false
}

impl Default for AssistantRuntime {
    fn default() -> Self {
        let (tempdir, dir) = create_private_assistant_dir();
        Self {
            keys: KeyStore::new(std::env::temp_dir()),
            history: Vec::new(),
            history_pending_user: None,
            login: None,
            conversation_id: None,
            next_turn_id: 1,
            next_action_id: 1,
            pending_turn: None,
            active_run: None,
            auto_act_turns: HashSet::new(),
            screenshot_regs: HashMap::new(),
            _screenshot_tempdir: tempdir,
            screenshot_dir: dir,
        }
    }
}

pub struct BrowserController {
    store: WorkspaceStore,
    persist_worker: AsyncPersistenceWorker,
    window: Option<Window>,
    sidebar_view: Option<BrowserView>,
    toolbar_view: Option<BrowserView>,
    assistant_view: Option<BrowserView>,
    content_panel: Option<Panel>,
    sidebar_browser: Option<Browser>,
    toolbar_browser: Option<Browser>,
    assistant_browser: Option<Browser>,
    live_tabs: HashMap<String, LiveTab>,
    closing_views: HashMap<i32, BrowserView>,
    closing_overlays: HashMap<i32, OverlayController>,
    visible_tab_id: Option<String>,
    pip: Option<PipOverlay>,
    last_custom_pip_pos: Option<Point>,
    open_browser_ids: HashSet<i32>,
    sidebar_width_shared: Arc<AtomicI32>,
    sidebar_collapsed_shared: Arc<AtomicBool>,
    assistant_width_shared: Arc<AtomicI32>,
    assistant_collapsed_shared: Arc<AtomicBool>,
    assistant_collapsed: bool,
    assistant: AssistantRuntime,
    sync_scheduled: Arc<AtomicBool>,
    last_synced_json: String,
    is_closing: bool,
    initial_cli_url: Option<String>,
    /// Links opened by other apps before the window existed.
    pending_external_urls: Vec<String>,
    devtools_port: u16,
    audio: Arc<AudioVisualizerEngine>,
    github: Option<Arc<GithubPoller>>,
    terminals: terminals::Terminals,
    last_audio_active: bool,
    last_audio_meta: (String, String),
    media_permissions: MediaPermissions,
    /// Held while a PiP video plays, like Chrome's PiP "Video Wake Lock" (see wake_lock.rs).
    pip_wake_lock: DisplayWakeLock,
    /// When the PiP tab was last asked whether its video is playing (`None` = probe now).
    last_pip_wake_probe: Option<std::time::Instant>,
}

impl BrowserController {
    pub fn new(
        persistence: WorkspacePersistence,
        initial_cli_url: Option<String>,
        devtools_port: u16,
    ) -> Arc<Mutex<Self>> {
        let mut store = persistence.load();
        store.ensure_permanent_github_tab();
        store.ensure_permanent_terminal_tab();
        let sidebar_width = store.state.sidebar_width;
        let sidebar_collapsed = store.state.sidebar_collapsed;
        let data_dir = persistence.data_dir().to_path_buf();
        let persist_worker = AsyncPersistenceWorker::spawn(persistence);
        let terminals = terminals::Terminals::new(data_dir.join("terminal-links"));
        let assistant = AssistantRuntime { keys: KeyStore::new(data_dir), ..Default::default() };

        Arc::new(Mutex::new(Self {
            store,
            persist_worker,
            window: None,
            sidebar_view: None,
            toolbar_view: None,
            assistant_view: None,
            content_panel: None,
            sidebar_browser: None,
            toolbar_browser: None,
            assistant_browser: None,
            live_tabs: HashMap::new(),
            closing_views: HashMap::new(),
            closing_overlays: HashMap::new(),
            visible_tab_id: None,
            pip: None,
            last_custom_pip_pos: None,
            open_browser_ids: HashSet::new(),
            sidebar_width_shared: Arc::new(AtomicI32::new(sidebar_width)),
            sidebar_collapsed_shared: Arc::new(AtomicBool::new(sidebar_collapsed)),
            assistant_width_shared: Arc::new(AtomicI32::new(380)),
            assistant_collapsed_shared: Arc::new(AtomicBool::new(true)),
            assistant_collapsed: true,
            assistant,
            sync_scheduled: Arc::new(AtomicBool::new(false)),
            last_synced_json: String::new(),
            is_closing: false,
            initial_cli_url,
            pending_external_urls: Vec::new(),
            devtools_port,
            audio: AudioVisualizerEngine::start(),
            github: None,
            terminals,
            last_audio_active: false,
            last_audio_meta: (String::new(), String::new()),
            media_permissions: MediaPermissions::default(),
            pip_wake_lock: DisplayWakeLock::default(),
            last_pip_wake_probe: None,
        }))
    }

    pub fn sidebar_width_shared(&self) -> Arc<AtomicI32> {
        self.sidebar_width_shared.clone()
    }

    pub fn sidebar_collapsed_shared(&self) -> Arc<AtomicBool> {
        self.sidebar_collapsed_shared.clone()
    }

    pub fn is_sidebar_collapsed(&self) -> bool {
        self.store.state.sidebar_collapsed
    }

    pub fn assistant_width_shared(&self) -> Arc<AtomicI32> {
        self.assistant_width_shared.clone()
    }

    pub fn assistant_collapsed_shared(&self) -> Arc<AtomicBool> {
        self.assistant_collapsed_shared.clone()
    }

    pub fn is_assistant_collapsed(&self) -> bool {
        self.assistant_collapsed
    }

    fn schedule_persist_locked(&self) {
        self.persist_worker.schedule(self.store.state.clone());
    }

    fn build_pip_state_locked(&self) -> PipState {
        let Some(pip) = &self.pip else {
            return PipState {
                tab_id: None,
                title: String::new(),
                host: String::new(),
                muted: false,
                video_focus: true,
                corner: self.store.state.pip_corner.clone(),
                size: self.store.state.pip_size.clone(),
                detached: false,
            };
        };
        let (title, url) = self
            .store
            .tab(&pip.tab_id)
            .map(|t| (t.title.clone(), t.url.clone()))
            .unwrap_or_default();
        let host = extract_host_display(&url);
        let muted = self
            .live_tabs
            .get(&pip.tab_id)
            .and_then(|lt| lt.browser.as_ref())
            .and_then(|b| b.host())
            .is_some_and(|h| h.is_audio_muted() != 0);

        PipState {
            tab_id: Some(pip.tab_id.clone()),
            title,
            host,
            muted,
            video_focus: pip.video_focus,
            corner: self.store.state.pip_corner.clone(),
            size: self.store.state.pip_size.clone(),
            detached: pip.popout_window.is_some(),
        }
    }

    fn build_snapshot_json_locked(&self) -> String {
        let mut runtime_map: HashMap<String, TabRuntimeInfo> =
            HashMap::with_capacity(self.store.state.tabs.len());
        for tab in &self.store.state.tabs {
            let info = self
                .live_tabs
                .get(&tab.id)
                .map(|lt| lt.runtime.clone())
                .unwrap_or(TabRuntimeInfo {
                    loaded: false,
                    is_loading: false,
                    can_go_back: false,
                    can_go_forward: false,
                });
            runtime_map.insert(tab.id.clone(), info);
        }
        let status = match self.persist_worker.status_str() {
            "error" => "error",
            _ => "saved",
        };
        let pip_state = self.build_pip_state_locked();
        let mut snap = self.store.snapshot(&runtime_map, status, pip_state);
        snap.permission_prompt = self
            .media_permissions
            .prompt_for_tab(self.store.state.active_tab_id.as_deref());
        snap.github = self
            .github
            .as_ref()
            .map(|g| g.summary())
            .unwrap_or_default();
        snap.active_zoom_percent = self
            .store
            .state
            .active_tab_id
            .as_deref()
            .and_then(|id| self.live_tabs.get(id))
            .and_then(|lt| lt.browser.as_ref())
            .and_then(|b| b.host())
            .map(|h| zoom_level_to_percent(h.zoom_level()))
            .unwrap_or(100);
        serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string())
    }

    fn collect_sync_targets_locked(&mut self, force: bool) -> Option<(String, Vec<Browser>)> {
        let json = self.build_snapshot_json_locked();
        if !force && json == self.last_synced_json {
            return None;
        }
        self.last_synced_json = json.clone();

        let mut targets = Vec::with_capacity(4);
        if !self.store.state.sidebar_collapsed
            && let Some(b) = &self.sidebar_browser
        {
            targets.push(b.clone());
        }
        if let Some(b) = &self.toolbar_browser {
            targets.push(b.clone());
        }
        if !self.assistant_collapsed
            && let Some(b) = &self.assistant_browser
        {
            targets.push(b.clone());
        }
        if let Some(pip) = &self.pip
            && let Some(b) = &pip.bar_browser
        {
            targets.push(b.clone());
        }
        if let Some(active_id) = &self.store.state.active_tab_id
            && self
                .store
                .tab(active_id)
                .is_some_and(|t| t.url.starts_with("rowser://"))
            && let Some(live) = self.live_tabs.get(active_id)
            && let Some(b) = &live.browser
        {
            targets.push(b.clone());
        }
        Some((json, targets))
    }

    /// Attaches the newly created top-level Views to the controller and opens the active tab.
    pub fn attach_window(
        this: &Arc<Mutex<Self>>,
        window: Window,
        sidebar_view: BrowserView,
        toolbar_view: BrowserView,
        content_panel: Panel,
        assistant_view: BrowserView,
    ) {
        let active_tab_id = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            ctrl.window = Some(window);
            ctrl.sidebar_view = Some(sidebar_view);
            ctrl.toolbar_view = Some(toolbar_view);
            ctrl.assistant_view = Some(assistant_view);
            ctrl.content_panel = Some(content_panel);

            if ctrl.github.is_none() {
                let weak_ctrl = Arc::downgrade(this);
                ctrl.github = Some(GithubPoller::start(Arc::new(move || {
                    if let Some(ctrl_arc) = weak_ctrl.upgrade() {
                        let mut task = GithubSyncTask::new(ctrl_arc);
                        post_task(ThreadId::UI, Some(&mut task));
                    }
                })));
            }

            if let Some(cli_url) = ctrl.initial_cli_url.take() {
                let normalized =
                    normalize_url_input(&cli_url, &ctrl.store.state.search_engine_template);
                let tab = ctrl.store.create_tab(Some(normalized), None, true);
                ctrl.schedule_persist_locked();
                Some(tab.id)
            } else {
                ctrl.schedule_persist_locked();
                ctrl.store.state.active_tab_id.clone()
            }
        };

        if let Some(tab_id) = active_tab_id {
            Self::show_or_spawn_tab_on_ui(this, &tab_id, true);
        }
        Self::sync_ui_on_ui(this, true);
        Self::schedule_audio_tick(this, 120);

        let early_links = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            std::mem::take(&mut ctrl.pending_external_urls)
        };
        for url in early_links {
            Self::open_external_url(this, url);
        }
    }

    /// Opens a link handed to Rowser by another app (Rowser as the default browser) in a
    /// new active tab. Safe from any thread; links that arrive before the window exists
    /// are opened once it does.
    pub fn open_external_url(this: &Arc<Mutex<Self>>, url: String) {
        if !is_safe_external_open_url(&url) {
            return;
        }
        {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            if ctrl.window.is_none() {
                ctrl.pending_external_urls.push(url);
                return;
            }
        }
        Self::post_command(
            this,
            UiCommand::CreateTab {
                url: Some(url),
                folder_id: None,
                activate: Some(true),
            },
        );
    }

    pub fn on_window_destroyed(this: &Arc<Mutex<Self>>) {
        let (audio, github) = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            let latest = ctrl.store.state.clone();
            ctrl.persist_worker.flush_blocking(&latest);
            ctrl.pip = None;
            ctrl.pip_wake_lock.release();
            ctrl.window = None;
            ctrl.sidebar_view = None;
            ctrl.toolbar_view = None;
            ctrl.assistant_view = None;
            ctrl.content_panel = None;
            ctrl.terminals.sessions.clear();
            ctrl.live_tabs.clear();
            ctrl.closing_views.clear();
            ctrl.closing_overlays.clear();
            ctrl.visible_tab_id = None;
            ctrl.sidebar_browser = None;
            ctrl.toolbar_browser = None;
            ctrl.assistant_browser = None;
            if let Some(run) = ctrl.assistant.active_run.take() {
                run.cancel();
            }
            if let Some(login) = ctrl.assistant.login.take() {
                login.cancel();
            }
            ctrl.assistant.screenshot_regs.clear();
            ctrl.assistant._screenshot_tempdir.take();
            let _ = std::fs::remove_dir_all(&ctrl.assistant.screenshot_dir);
            (ctrl.audio.clone(), ctrl.github.take())
        };
        audio.stop();
        if let Some(gh) = github {
            gh.shutdown();
        }
    }

    pub fn on_window_bounds_changed(this: &Arc<Mutex<Self>>) {
        Self::refresh_pip_insets_on_ui(this);
    }

    pub fn handle_window_close_request(this: &Arc<Mutex<Self>>) -> i32 {
        let (browsers_to_close, overlay_to_destroy, popout_to_close, popout_allow_close) = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            let latest = ctrl.store.state.clone();
            ctrl.persist_worker.flush_blocking(&latest);

            if ctrl.open_browser_ids.is_empty() {
                return 1;
            }
            if ctrl.is_closing {
                // We already force-closed every browser below. For browsers hosted in a CEF
                // Views window, CEF completes that close by asking the window to close
                // (LifeSpanHandler::DoClose defaults to false); refusing here cancelled the
                // teardown, so the window's close button never closed Rowser. Let it close:
                // destroying the window destroys the remaining browsers, and the last
                // on_browser_before_close quits the message loop.
                return 1;
            }
            ctrl.is_closing = true;
            let mut list = Vec::with_capacity(ctrl.live_tabs.len() + 3);
            for lt in ctrl.live_tabs.values() {
                if let Some(b) = &lt.browser {
                    list.push(b.clone());
                }
            }
            let mut popout = None;
            let mut popout_allow_close = None;
            let overlay = if let Some(pip) = ctrl.pip.take() {
                popout = pip.popout_window;
                popout_allow_close = pip.popout_allow_close;
                if let Some(b) = pip.bar_browser {
                    let bar_id = b.identifier();
                    list.push(b);
                    if let Some(ov) = pip.overlay {
                        ctrl.closing_overlays.insert(bar_id, ov);
                    }
                    None
                } else {
                    pip.overlay
                }
            } else {
                None
            };
            if let Some(b) = &ctrl.sidebar_browser {
                list.push(b.clone());
            }
            if let Some(b) = &ctrl.toolbar_browser {
                list.push(b.clone());
            }
            if let Some(b) = &ctrl.assistant_browser {
                list.push(b.clone());
            }
            (list, overlay, popout, popout_allow_close)
        };

        if let Some(allow) = popout_allow_close {
            allow.store(true, Ordering::Relaxed);
        }
        if let Some(pop) = popout_to_close {
            pop.close();
        }
        if let Some(overlay) = overlay_to_destroy {
            overlay.destroy();
        }
        for browser in browsers_to_close {
            if let Some(host) = browser.host() {
                // DevTools windows aren't tracked browsers; close them with their page.
                host.close_dev_tools();
                host.close_browser(1);
            }
        }
        0
    }

    pub fn on_chrome_browser_created(
        this: &Arc<Mutex<Self>>,
        role: ChromeRole,
        browser: Browser,
    ) {
        let hide_sidebar = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            ctrl.open_browser_ids.insert(browser.identifier());
            match role {
                ChromeRole::Sidebar => {
                    ctrl.sidebar_browser = Some(browser.clone());
                    ctrl.store.state.sidebar_collapsed
                }
                ChromeRole::Toolbar => {
                    ctrl.toolbar_browser = Some(browser.clone());
                    false
                }
                ChromeRole::PipBar => {
                    if let Some(pip) = &mut ctrl.pip {
                        pip.bar_browser = Some(browser.clone());
                    }
                    false
                }
                ChromeRole::Assistant => {
                    ctrl.assistant_browser = Some(browser.clone());
                    ctrl.assistant_collapsed
                }
            }
        };
        if hide_sidebar && let Some(host) = browser.host() {
            host.was_hidden(1);
        }
    }

    pub fn on_tab_browser_created(
        this: &Arc<Mutex<Self>>,
        tab_id: &str,
        browser: Browser,
    ) {
        let (should_hide, orphaned, bv_and_panel) = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            ctrl.open_browser_ids.insert(browser.identifier());
            if let Some(live) = ctrl.live_tabs.get_mut(tab_id) {
                live.browser = Some(browser.clone());
                live.runtime.loaded = true;
                let bv = live.browser_view.clone();
                let is_visible_main = ctrl.visible_tab_id.as_deref() == Some(tab_id);
                let is_pip = ctrl
                    .pip
                    .as_ref()
                    .is_some_and(|p| p.tab_id.as_str() == tab_id);
                let keep_awake = ctrl.terminals.is_bg_awake(tab_id);
                let panel = ctrl.content_panel.clone();
                (!is_visible_main && !is_pip, false, Some((bv, panel, keep_awake)))
            } else {
                (false, true, None)
            }
        };
        if orphaned {
            if let Some(host) = browser.host() {
                host.close_browser(1);
            }
        } else if should_hide {
            let mut keep_awake = false;
            if let Some((bv, panel, awake)) = bv_and_panel {
                keep_awake = awake;
                let ps = panel.as_ref().map(|p| p.size()).unwrap_or(Size {
                    width: 0,
                    height: 0,
                });
                let width = if ps.width > 0 { ps.width } else { 1280 };
                let height = if ps.height > 0 { ps.height } else { 800 };
                let bs = bv.size();
                if bs.width <= 0 || bs.height <= 0 {
                    bv.set_bounds(Some(&Rect {
                        x: 0,
                        y: 0,
                        width,
                        height,
                    }));
                }
            }
            if let Some(host) = browser.host() {
                host.was_resized();
                if keep_awake {
                    host.was_hidden(0);
                } else {
                    host.was_hidden(1);
                }
            }
        }
    }

    /// Called from `LifeSpanHandler::do_close`. Returns `true` when closing an individual
    /// tab or PiP bar (not shutting down Rowser) so CEF does not close the main OS window.
    pub fn handle_browser_do_close(this: &Arc<Mutex<Self>>, browser_id: i32) -> bool {
        let is_closing = {
            let ctrl = this.lock().expect("controller lock poisoned");
            ctrl.is_closing
        };
        if is_closing {
            return false;
        }
        let mut task = FinishClosingBrowserTask::new(this.clone(), browser_id);
        post_task(ThreadId::UI, Some(&mut task));
        true
    }

    fn finish_closing_browser_on_ui(this: &Arc<Mutex<Self>>, browser_id: i32) {
        let (closing_view, content_panel, closing_overlay) = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            let view = ctrl.closing_views.remove(&browser_id);
            let panel = if view.is_some() {
                ctrl.content_panel.clone()
            } else {
                None
            };
            let overlay = ctrl.closing_overlays.remove(&browser_id);
            (view, panel, overlay)
        };
        if let (Some(bv), Some(panel)) = (closing_view, content_panel) {
            let mut view = View::from(&bv);
            panel.remove_child_view(Some(&mut view));
        }
        if let Some(overlay) = closing_overlay {
            overlay.destroy();
        }
    }

    pub fn on_browser_before_close(this: &Arc<Mutex<Self>>, browser_id: i32) {
        let abandoned = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            ctrl.media_permissions.browser_closed(browser_id)
        };
        for (reply, allow) in abandoned {
            reply.answer(allow);
        }
        let (closing_view, content_panel, closing_overlay, should_quit) = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            ctrl.open_browser_ids.remove(&browser_id);
            if ctrl
                .sidebar_browser
                .as_ref()
                .is_some_and(|b| b.identifier() == browser_id)
            {
                ctrl.sidebar_browser = None;
            }
            if ctrl
                .toolbar_browser
                .as_ref()
                .is_some_and(|b| b.identifier() == browser_id)
            {
                ctrl.toolbar_browser = None;
            }
            if ctrl
                .assistant_browser
                .as_ref()
                .is_some_and(|b| b.identifier() == browser_id)
            {
                ctrl.assistant_browser = None;
            }
            if let Some(pip) = &mut ctrl.pip
                && pip
                    .bar_browser
                    .as_ref()
                    .is_some_and(|b| b.identifier() == browser_id)
            {
                pip.bar_browser = None;
            }
            for live in ctrl.live_tabs.values_mut() {
                if live
                    .browser
                    .as_ref()
                    .is_some_and(|b| b.identifier() == browser_id)
                {
                    live.browser = None;
                }
            }
            let view = ctrl.closing_views.remove(&browser_id);
            let panel = if view.is_some() {
                ctrl.content_panel.clone()
            } else {
                None
            };
            let overlay = ctrl.closing_overlays.remove(&browser_id);
            let quit = ctrl.is_closing && ctrl.open_browser_ids.is_empty();
            (view, panel, overlay, quit)
        };

        // Safe to detach BrowserView and destroy PiP overlay now that Chromium has
        // finished tearing down WebContents for this browser_id.
        if let (Some(bv), Some(panel)) = (closing_view, content_panel) {
            let mut view = View::from(&bv);
            panel.remove_child_view(Some(&mut view));
        }
        if let Some(overlay) = closing_overlay {
            overlay.destroy();
        }

        if should_quit {
            quit_message_loop();
        }
    }

    /// Camera/microphone request from a web tab (UI thread). Answers immediately when this
    /// site already has a decision this session; otherwise shows the toolbar prompt.
    pub fn handle_media_request(
        this: &Arc<Mutex<Self>>,
        tab_id: &str,
        browser_id: i32,
        origin: &str,
        kinds: MediaKinds,
        reply: PermissionReply,
    ) {
        let immediate = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            ctrl.media_permissions
                .request(tab_id, browser_id, origin, kinds, reply)
        };
        match immediate {
            Some((reply, allow)) => reply.answer(allow),
            None => Self::sync_ui_on_ui(this, false),
        }
    }

    /// A tab's main frame started loading a new document: deny its stale media requests.
    pub fn on_tab_document_changed(this: &Arc<Mutex<Self>>, browser_id: i32) {
        let stale = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            ctrl.media_permissions.browser_closed(browser_id)
        };
        if stale.is_empty() {
            return;
        }
        for (reply, allow) in stale {
            reply.answer(allow);
        }
        Self::sync_ui_on_ui(this, false);
    }

    /// A page called getDisplayMedia (macOS): list screens/windows and show the picker.
    pub fn handle_display_pick_request(
        this: &Arc<Mutex<Self>>,
        tab_id: &str,
        browser_id: i32,
        origin: &str,
        frame: Frame,
        request_id: i32,
    ) {
        #[cfg(target_os = "macos")]
        {
            let main_browser = {
                let ctrl = this.lock().expect("controller lock poisoned");
                ctrl.toolbar_browser.clone()
            };
            let rowser_window =
                main_browser.as_ref().and_then(super::display_share::window_number_for_browser);
            let sources = super::display_share::list_sources(rowser_window);
            {
                let mut ctrl = this.lock().expect("controller lock poisoned");
                ctrl.media_permissions
                    .request_display_pick(tab_id, browser_id, origin, frame, request_id, sources);
            }
            Self::sync_ui_on_ui(this, false);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (this, tab_id, browser_id, origin);
            super::display_share::reply_to_page(&frame, request_id, "");
        }
    }

    /// CEF dismissed a permission prompt on its own (navigation, closed tab, ...).
    pub fn handle_permission_prompt_dismissed(this: &Arc<Mutex<Self>>, prompt_id: u64) {
        let changed = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            ctrl.media_permissions.dismiss_prompt(prompt_id)
        };
        if changed {
            Self::sync_ui_on_ui(this, false);
        }
    }

    /// Opens Chromium DevTools for `browser` in its own window, hosted in-process, so it
    /// needs no remote-debugging port (which would let any local process drive the
    /// browser). `inspect_at` selects the element at that view point. UI thread only.
    #[cfg(target_os = "macos")]
    pub fn show_native_devtools(browser: &Browser, inspect_at: Option<&Point>) {
        let Some(host) = browser.host() else { return };
        let window_info = WindowInfo::default();
        let settings = BrowserSettings::default();
        host.show_dev_tools(Some(&window_info), None, Some(&settings), inspect_at);
    }

    /// `(window, "<display title> — Rowser")` when `tab_id` is the active tab.
    fn active_window_title_locked(&self, tab_id: &str) -> Option<(Window, String)> {
        if self.store.state.active_tab_id.as_deref() != Some(tab_id) {
            return None;
        }
        let title = self.store.tab(tab_id)?.display_title().to_string();
        let formatted = if title.ends_with("— Rowser") || title == "Rowser" {
            title
        } else {
            format!("{title} — Rowser")
        };
        self.window.clone().map(|w| (w, formatted))
    }

    pub fn on_tab_title_change(this: &Arc<Mutex<Self>>, tab_id: &str, title: String) {
        let (changed, window_title) = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            let changed = ctrl.store.update_tab_title(tab_id, title);
            if changed {
                ctrl.schedule_persist_locked();
            }
            (changed, ctrl.active_window_title_locked(tab_id))
        };

        if let Some((window, formatted)) = window_title {
            let t = CefString::from(formatted.as_str());
            window.set_title(Some(&t));
        }
        if changed {
            Self::post_sync_ui(this);
        }
    }

    pub fn on_tab_address_change(this: &Arc<Mutex<Self>>, tab_id: &str, url: String) {
        let changed = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            if ctrl.store.tab(tab_id).is_some_and(|t| t.terminal_cwd.is_some()) { return; }
            if ctrl.visible_tab_id.as_deref() == Some(tab_id) && terminals::is_web(&url) {
                ctrl.terminals.viewed(tab_id);
            }
            let changed = ctrl.store.update_tab_url(tab_id, url);
            if changed {
                ctrl.schedule_persist_locked();
            }
            changed
        };
        if changed {
            Self::post_sync_ui(this);
        }
    }

    pub fn on_tab_favicon_change(
        this: &Arc<Mutex<Self>>,
        tab_id: &str,
        favicon_url: Option<String>,
    ) {
        let changed = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            let changed = ctrl.store.update_tab_favicon(tab_id, favicon_url);
            if changed {
                ctrl.schedule_persist_locked();
            }
            changed
        };
        if changed {
            Self::post_sync_ui(this);
        }
    }

    pub fn on_tab_loading_state(
        this: &Arc<Mutex<Self>>,
        tab_id: &str,
        is_loading: bool,
        can_go_back: bool,
        can_go_forward: bool,
    ) {
        let changed = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            if let Some(live) = ctrl.live_tabs.get_mut(tab_id) {
                let prev = live.runtime.clone();
                live.runtime.loaded = true;
                live.runtime.is_loading = is_loading;
                live.runtime.can_go_back = can_go_back;
                live.runtime.can_go_forward = can_go_forward;
                live.runtime != prev
            } else {
                false
            }
        };
        if changed {
            Self::post_sync_ui(this);
        }
    }

    // ========================================================================
    // UI-Thread Task Posting Helpers (Coalesced)
    // ========================================================================

    pub fn post_command(this: &Arc<Mutex<Self>>, cmd: UiCommand) {
        if currently_on(ThreadId::UI) != 0 {
            Self::execute_command_on_ui(this, cmd);
        } else {
            let mut task =
                DispatchCommandTask::new(this.clone(), Arc::new(Mutex::new(Some(cmd))));
            post_task(ThreadId::UI, Some(&mut task));
        }
    }

    pub fn post_sync_ui(this: &Arc<Mutex<Self>>) {
        let flag = {
            let ctrl = this.lock().expect("controller lock poisoned");
            ctrl.sync_scheduled.clone()
        };
        if !flag.swap(true, Ordering::AcqRel) {
            let mut task = SyncUiTask::new(this.clone(), flag, false);
            post_task(ThreadId::UI, Some(&mut task));
        }
    }

    pub fn post_force_sync_ui(this: &Arc<Mutex<Self>>) {
        let flag = {
            let ctrl = this.lock().expect("controller lock poisoned");
            ctrl.sync_scheduled.clone()
        };
        let mut task = SyncUiTask::new(this.clone(), flag, true);
        post_task(ThreadId::UI, Some(&mut task));
    }

    pub fn post_video_probe_result(
        this: &Arc<Mutex<Self>>,
        tab_id: String,
        playing: bool,
    ) {
        if currently_on(ThreadId::UI) != 0 {
            Self::handle_video_probe_result_on_ui(this, &tab_id, playing);
        } else {
            let mut task = VideoProbeResultTask::new(this.clone(), tab_id, playing);
            post_task(ThreadId::UI, Some(&mut task));
        }
    }

    pub fn post_open_popup_as_tab(
        this: &Arc<Mutex<Self>>,
        source_tab_id: String,
        url: String,
    ) {
        let folder_id = {
            let ctrl = this.lock().expect("controller lock poisoned");
            ctrl.store
                .tab(&source_tab_id)
                .and_then(|t| t.folder_id.clone())
        };
        Self::post_command(
            this,
            UiCommand::CreateTab {
                url: Some(url),
                folder_id,
                activate: Some(true),
            },
        );
    }

    pub fn post_shortcut_new_tab(this: &Arc<Mutex<Self>>) {
        let folder_id = {
            let ctrl = this.lock().expect("controller lock poisoned");
            ctrl.store.active_tab().and_then(|t| t.folder_id.clone())
        };
        Self::post_command(
            this,
            UiCommand::CreateTab {
                url: None,
                folder_id,
                activate: Some(true),
            },
        );
    }

    pub fn post_shortcut_close_active_tab(this: &Arc<Mutex<Self>>) {
        let active = {
            let ctrl = this.lock().expect("controller lock poisoned");
            ctrl.store.state.active_tab_id.clone()
        };
        if let Some(tab_id) = active {
            Self::post_command(this, UiCommand::CloseTab { tab_id });
        }
    }

    pub fn post_shortcut_toggle_pip(this: &Arc<Mutex<Self>>) {
        let cmd = {
            let ctrl = this.lock().expect("controller lock poisoned");
            if ctrl.pip.is_some() {
                UiCommand::ExitPip { activate: true }
            } else {
                UiCommand::EnterPip { tab_id: None }
            }
        };
        Self::post_command(this, cmd);
    }

    pub fn post_cycle_tab(this: &Arc<Mutex<Self>>, forward: bool) {
        let next = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            ctrl.store.cycle_active_tab(forward)
        };
        if let Some(tab_id) = next {
            Self::post_command(this, UiCommand::ActivateTab { tab_id });
        }
    }

    pub fn post_focus_new_folder(this: &Arc<Mutex<Self>>) {
        if currently_on(ThreadId::UI) != 0 {
            Self::focus_new_folder_on_ui(this);
        } else {
            let mut task = FocusNewFolderTask::new(this.clone());
            post_task(ThreadId::UI, Some(&mut task));
        }
    }

    fn focus_new_folder_on_ui(this: &Arc<Mutex<Self>>) {
        let was_collapsed = {
            let ctrl = this.lock().expect("controller lock poisoned");
            ctrl.store.state.sidebar_collapsed
        };
        if was_collapsed {
            Self::execute_command_on_ui(this, UiCommand::ToggleSidebar);
        }
        let (sidebar_view, sidebar_browser) = {
            let ctrl = this.lock().expect("controller lock poisoned");
            (ctrl.sidebar_view.clone(), ctrl.sidebar_browser.clone())
        };
        if let Some(sv) = sidebar_view {
            sv.request_focus();
        }
        if let Some(sb) = sidebar_browser
            && let Some(frame) = sb.main_frame()
        {
            let js = CefString::from("window.__rowserNewFolder && window.__rowserNewFolder();");
            let src = CefString::from("rowser://internal");
            frame.execute_java_script(Some(&js), Some(&src), 0);
        }
    }

    // ========================================================================
    // Core Command Execution (always on ThreadId::UI)
    // ========================================================================

    pub fn execute_command_on_ui(this: &Arc<Mutex<Self>>, cmd: UiCommand) {
        debug_assert_ne!(currently_on(ThreadId::UI), 0);

        match cmd {
            UiCommand::RequestState => {
                Self::sync_ui_on_ui(this, true);
                Self::sync_github_on_ui(this);
            }

            UiCommand::CreateTerminal { folder_id, pi } => {
                let id = {
                    let mut ctrl = this.lock().unwrap();
                    let cwd = ctrl.store.active_tab().and_then(|t| t.terminal_cwd.clone())
                        .or_else(|| std::env::var("HOME").ok()).unwrap_or_else(|| "/".into());
                    let id = ctrl.store.create_terminal(folder_id, cwd);
                    if pi {
                        ctrl.terminals.launch_pi.insert(id.clone());
                        ctrl.store.rename_tab(&id, "Pi");
                    }
                    ctrl.schedule_persist_locked();
                    id
                };
                Self::show_or_spawn_tab_on_ui(this, &id, true);
                Self::sync_ui_on_ui(this, true);
            }

            UiCommand::CreateTab {
                url,
                folder_id,
                activate,
            } => {
                let should_activate = activate.unwrap_or(true);
                let created = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let resolved_url = url.map(|u| {
                        normalize_url_input(&u, &ctrl.store.state.search_engine_template)
                    });
                    let tab = ctrl
                        .store
                        .create_tab(resolved_url, folder_id, should_activate);
                    ctrl.schedule_persist_locked();
                    tab
                };

                if should_activate {
                    Self::show_or_spawn_tab_on_ui(this, &created.id, true);
                } else {
                    Self::spawn_background_tab_on_ui(this, &created.id);
                }
                Self::sync_ui_on_ui(this, false);
            }

            UiCommand::ActivateTab { tab_id } => {
                let (valid, is_github, poller) = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let ok = ctrl.store.activate_tab(&tab_id);
                    let is_gh = ok
                        && ctrl.store.tab(&tab_id).is_some_and(|t| {
                            t.id == GITHUB_TAB_ID || t.url.starts_with(GITHUB_URL)
                        });
                    if ok {
                        ctrl.schedule_persist_locked();
                    }
                    (ok, is_gh, ctrl.github.clone())
                };
                if valid {
                    Self::show_or_spawn_tab_on_ui(this, &tab_id, true);
                    Self::sync_ui_on_ui(this, true);
                    if is_github {
                        Self::sync_github_on_ui(this);
                        if let Some(gh) = poller {
                            gh.request_refresh_if_stale(15);
                        }
                    }
                }
            }

            UiCommand::CloseTab { tab_id } => {
                let is_pip_tab = {
                    let ctrl = this.lock().expect("controller lock poisoned");
                    ctrl.pip
                        .as_ref()
                        .is_some_and(|p| p.tab_id.as_str() == tab_id.as_str())
                };
                if is_pip_tab {
                    Self::exit_pip_on_ui(this, false);
                }

                let (new_active, closed_ids) = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let res = ctrl.store.close_tab(&tab_id);
                    ctrl.schedule_persist_locked();
                    let ids = if res.closed_tab.is_some() {
                        vec![tab_id]
                    } else {
                        Vec::new()
                    };
                    (res.new_active_tab_id, ids)
                };

                Self::destroy_live_tabs_on_ui(this, &closed_ids);
                if let Some(active_id) = new_active {
                    Self::show_or_spawn_tab_on_ui(this, &active_id, true);
                }
                Self::sync_ui_on_ui(this, false);
            }

            UiCommand::DuplicateTab { tab_id } => {
                let dup = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let tab = ctrl.store.duplicate_tab(&tab_id);
                    if tab.is_some() {
                        ctrl.schedule_persist_locked();
                    }
                    tab
                };
                if let Some(tab) = dup {
                    Self::show_or_spawn_tab_on_ui(this, &tab.id, true);
                    Self::sync_ui_on_ui(this, false);
                }
            }

            UiCommand::ReopenClosedTab => {
                let reopened = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let tab = ctrl.store.reopen_closed_tab();
                    if tab.is_some() {
                        ctrl.schedule_persist_locked();
                    }
                    tab
                };
                if let Some(tab) = reopened {
                    Self::show_or_spawn_tab_on_ui(this, &tab.id, true);
                    Self::sync_ui_on_ui(this, false);
                }
            }

            UiCommand::PinTab { tab_id, pinned } => {
                {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    if ctrl.store.pin_tab(&tab_id, pinned) {
                        ctrl.schedule_persist_locked();
                    }
                }
                Self::sync_ui_on_ui(this, false);
            }

            UiCommand::MoveTab {
                tab_id,
                folder_id,
                target_index,
            } => {
                {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    if ctrl.store.move_tab(&tab_id, folder_id, target_index) {
                        ctrl.schedule_persist_locked();
                    }
                }
                Self::sync_ui_on_ui(this, false);
            }

            UiCommand::Navigate { tab_id, input } => {
                let (resolved_tab_id, target_url, existing_browser) = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let tid = tab_id.or_else(|| ctrl.store.state.active_tab_id.clone());
                    let Some(tid) = tid else {
                        return;
                    };
                    let url = normalize_url_input(&input, &ctrl.store.state.search_engine_template);
                    // Never navigate a permanent built-in tab away from its internal deck:
                    // open a new tab for the requested URL instead.
                    if ctrl.store.tab(&tid).is_some_and(|t| t.terminal_cwd.is_some()
                        || (t.is_permanent() && !url.eq_ignore_ascii_case(GITHUB_URL)))
                    {
                        let fresh = ctrl.store.create_tab(Some(url.clone()), None, true);
                        ctrl.schedule_persist_locked();
                        (fresh.id, url, None)
                    } else {
                        ctrl.store.update_tab_url(&tid, url.clone());
                        ctrl.store.activate_tab(&tid);
                        ctrl.schedule_persist_locked();
                        let browser = ctrl.live_tabs.get(&tid).and_then(|lt| lt.browser.clone());
                        (tid, url, browser)
                    }
                };

                if let Some(browser) = existing_browser {
                    Self::show_or_spawn_tab_on_ui(this, &resolved_tab_id, true);
                    if let Some(frame) = browser.main_frame() {
                        let u = CefString::from(target_url.as_str());
                        frame.load_url(Some(&u));
                    }
                } else {
                    Self::show_or_spawn_tab_on_ui(this, &resolved_tab_id, true);
                }
                Self::sync_ui_on_ui(this, false);
            }

            UiCommand::GoBack => {
                if let Some(b) = Self::active_live_browser(this) {
                    b.go_back();
                }
            }

            UiCommand::GoForward => {
                if let Some(b) = Self::active_live_browser(this) {
                    b.go_forward();
                }
            }

            UiCommand::Reload => {
                let gh_poller = {
                    let ctrl = this.lock().expect("controller lock poisoned");
                    let is_gh = ctrl.store.active_tab().is_some_and(|t| {
                        t.id == GITHUB_TAB_ID || t.url.starts_with(GITHUB_URL)
                    });
                    if ctrl.store.active_tab().is_some_and(|t| t.terminal_cwd.is_some()) { return; }
                    if is_gh { ctrl.github.clone() } else { None }
                };
                if let Some(gh) = gh_poller {
                    gh.request_refresh();
                } else if let Some(b) = Self::active_live_browser(this) {
                    b.reload();
                }
            }

            UiCommand::StopLoading => {
                if let Some(b) = Self::active_live_browser(this) {
                    b.stop_load();
                }
            }

            UiCommand::CreateFolder {
                name,
                color,
                parent_id,
            } => {
                {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    ctrl.store.create_folder(name, color, parent_id);
                    ctrl.schedule_persist_locked();
                }
                Self::sync_ui_on_ui(this, false);
            }

            UiCommand::RenameTab { tab_id, name } => {
                let window_title = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    if ctrl.store.rename_tab(&tab_id, &name) {
                        ctrl.schedule_persist_locked();
                    }
                    ctrl.active_window_title_locked(&tab_id)
                };
                if let Some((window, formatted)) = window_title {
                    let t = CefString::from(formatted.as_str());
                    window.set_title(Some(&t));
                }
                Self::sync_ui_on_ui(this, false);
            }

            UiCommand::RenameFolder { folder_id, name } => {
                {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    if ctrl.store.rename_folder(&folder_id, name) {
                        ctrl.schedule_persist_locked();
                    }
                }
                Self::sync_ui_on_ui(this, false);
            }

            UiCommand::SetFolderColor { folder_id, color } => {
                {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    if ctrl.store.set_folder_color(&folder_id, color) {
                        ctrl.schedule_persist_locked();
                    }
                }
                Self::sync_ui_on_ui(this, false);
            }

            UiCommand::ToggleFolderCollapsed { folder_id } => {
                {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    if ctrl.store.toggle_folder_collapsed(&folder_id) {
                        ctrl.schedule_persist_locked();
                    }
                }
                Self::sync_ui_on_ui(this, false);
            }

            UiCommand::MoveFolder {
                folder_id,
                parent_id,
                target_index,
            } => {
                {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    if ctrl.store.move_folder(&folder_id, parent_id, target_index) {
                        ctrl.schedule_persist_locked();
                    }
                }
                Self::sync_ui_on_ui(this, false);
            }

            UiCommand::DeleteFolder {
                folder_id,
                close_tabs,
            } => {
                let (closed_ids, new_active, pip_in_closed) = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let closed = ctrl.store.delete_folder(&folder_id, close_tabs);
                    ctrl.schedule_persist_locked();
                    let pip_hit = ctrl
                        .pip
                        .as_ref()
                        .is_some_and(|p| closed.iter().any(|id| id == &p.tab_id));
                    (closed, ctrl.store.state.active_tab_id.clone(), pip_hit)
                };
                if pip_in_closed {
                    Self::exit_pip_on_ui(this, false);
                }
                if !closed_ids.is_empty() {
                    Self::destroy_live_tabs_on_ui(this, &closed_ids);
                    if let Some(active_id) = new_active {
                        Self::show_or_spawn_tab_on_ui(this, &active_id, true);
                    }
                }
                Self::sync_ui_on_ui(this, false);
            }

            UiCommand::ToggleSidebar => {
                let (collapsed, sidebar_view, sidebar_browser, window) = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let collapsed = ctrl.store.toggle_sidebar();
                    ctrl.sidebar_collapsed_shared
                        .store(collapsed, Ordering::Relaxed);
                    ctrl.schedule_persist_locked();
                    (
                        collapsed,
                        ctrl.sidebar_view.clone(),
                        ctrl.sidebar_browser.clone(),
                        ctrl.window.clone(),
                    )
                };
                if let Some(sv) = sidebar_view {
                    sv.set_visible(if collapsed { 0 } else { 1 });
                    sv.invalidate_layout();
                }
                if let Some(sb) = sidebar_browser
                    && let Some(host) = sb.host()
                {
                    host.was_hidden(if collapsed { 1 } else { 0 });
                }
                if let Some(win) = window {
                    win.layout();
                }
                Self::refresh_pip_insets_on_ui(this);
                Self::sync_ui_on_ui(this, !collapsed);
            }

            UiCommand::SetSidebarWidth { width } => {
                let (sidebar_view, window) = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let clamped = ctrl.store.set_sidebar_width(width);
                    ctrl.sidebar_width_shared.store(clamped, Ordering::Relaxed);
                    ctrl.schedule_persist_locked();
                    (ctrl.sidebar_view.clone(), ctrl.window.clone())
                };
                if let Some(sv) = sidebar_view {
                    sv.invalidate_layout();
                }
                if let Some(win) = window {
                    win.layout();
                }
                Self::refresh_pip_insets_on_ui(this);
                Self::sync_ui_on_ui(this, false);
            }

            UiCommand::ResolvePermission { id, allow, source_id } => {
                let answers = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    #[cfg(target_os = "macos")]
                    if allow && ctrl.media_permissions.is_screen_request(id) {
                        // Prompt for macOS Screen Recording permission if Rowser lacks it.
                        super::permissions::ensure_screen_capture_access();
                    }
                    ctrl.media_permissions.resolve(id, allow, source_id.as_deref())
                };
                for (reply, allow) in answers {
                    reply.answer(allow);
                }
                Self::sync_ui_on_ui(this, false);
            }

            UiCommand::OpenDevtools { tab_id } => {
                // macOS: Chromium's DevTools in-process, so no debugging port is needed.
                #[cfg(target_os = "macos")]
                {
                    let browser = {
                        let ctrl = this.lock().expect("controller lock poisoned");
                        tab_id
                            .clone()
                            .or_else(|| ctrl.store.state.active_tab_id.clone())
                            .and_then(|id| ctrl.live_tabs.get(&id))
                            .and_then(|lt| lt.browser.clone())
                    };
                    if let Some(browser) = browser {
                        Self::show_native_devtools(&browser, None);
                        return;
                    }
                }
                let (port, active_url, page_title, active_title) = {
                    let ctrl = this.lock().expect("controller lock poisoned");
                    let tab = tab_id
                        .as_deref()
                        .and_then(|id| ctrl.store.tab(id))
                        .or_else(|| ctrl.store.active_tab());
                    (
                        ctrl.devtools_port,
                        tab.map(|t| t.url.clone()).unwrap_or_default(),
                        tab.map(|t| t.title.clone()).unwrap_or_default(),
                        tab.map(|t| t.display_title().to_string()).unwrap_or_default(),
                    )
                };
                if port == 0 {
                    eprintln!(
                        "[rowser] DevTools remote debugging is disabled by default for security. Relaunch with `rowser --devtools` to enable F12 Inspector."
                    );
                    return;
                }
                // Resolve exact inspector target URL off the UI thread so the browser never
                // stalls or triggers CEF's Wayland Alloy ChromeBrowserWidget::Init crash.
                let this_clone = this.clone();
                std::thread::spawn(move || {
                    let inspector_url =
                        resolve_devtools_inspector_url(port, &active_url, &page_title)
                            .unwrap_or_else(|| format!("http://127.0.0.1:{port}"));
                    let title = if active_title.is_empty() {
                        "Rowser DevTools".to_string()
                    } else {
                        format!("DevTools — {active_title}")
                    };
                    let mut task = OpenPopupUrlTask::new(inspector_url, title, 1120, 740);
                    post_task(ThreadId::UI, Some(&mut task));
                    let _ = this_clone;
                });
            }

            UiCommand::FocusOmnibox => {
                let (toolbar_view, toolbar_browser) = {
                    let ctrl = this.lock().expect("controller lock poisoned");
                    (ctrl.toolbar_view.clone(), ctrl.toolbar_browser.clone())
                };
                if let Some(tv) = toolbar_view {
                    tv.request_focus();
                }
                if let Some(tb) = toolbar_browser
                    && let Some(frame) = tb.main_frame()
                {
                    let js = CefString::from(
                        "window.__rowserFocusOmnibox && window.__rowserFocusOmnibox();",
                    );
                    let src = CefString::from("rowser://internal");
                    frame.execute_java_script(Some(&js), Some(&src), 0);
                }
            }

            UiCommand::SetSkin { skin } => {
                let changed = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let ok = ctrl.store.set_skin(skin);
                    if ok {
                        ctrl.schedule_persist_locked();
                    }
                    ok
                };
                if changed {
                    Self::sync_ui_on_ui(this, true);
                }
            }

            UiCommand::SuspendTab { tab_id } => {
                let can_suspend = {
                    let ctrl = this.lock().expect("controller lock poisoned");
                    let is_active =
                        ctrl.store.state.active_tab_id.as_deref() == Some(tab_id.as_str());
                    let is_pip = ctrl
                        .pip
                        .as_ref()
                        .is_some_and(|p| p.tab_id.as_str() == tab_id.as_str());
                    !is_active && !is_pip && ctrl.live_tabs.contains_key(&tab_id)
                        && ctrl.store.tab(&tab_id).is_some_and(|t| t.terminal_cwd.is_none())
                };
                if can_suspend {
                    Self::destroy_live_tabs_on_ui(this, &[tab_id]);
                    Self::sync_ui_on_ui(this, true);
                }
            }

            UiCommand::SuspendInactiveTabs => {
                let inactive_ids: Vec<String> = {
                    let ctrl = this.lock().expect("controller lock poisoned");
                    let active = ctrl.store.state.active_tab_id.as_deref();
                    let pip_id = ctrl.pip.as_ref().map(|p| p.tab_id.as_str());
                    ctrl.live_tabs
                        .keys()
                        .filter(|id| {
                            Some(id.as_str()) != active && Some(id.as_str()) != pip_id
                                && ctrl.store.tab(id).is_some_and(|t| t.terminal_cwd.is_none())
                        })
                        .cloned()
                        .collect()
                };
                if !inactive_ids.is_empty() {
                    Self::destroy_live_tabs_on_ui(this, &inactive_ids);
                    Self::sync_ui_on_ui(this, true);
                }
            }

            // ================================================================
            // Window-in-Window (PiP Mini Deck) Commands
            // ================================================================
            UiCommand::ToggleAutoPip => {
                {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    ctrl.store.toggle_auto_pip();
                    ctrl.schedule_persist_locked();
                }
                Self::sync_ui_on_ui(this, true);
            }

            UiCommand::ToggleAgentAutoApprove => {
                {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let enabled = ctrl.store.toggle_agent_auto_approve();
                    ctrl.terminals.sync_auto_approve(enabled);
                    ctrl.schedule_persist_locked();
                }
                Self::sync_ui_on_ui(this, true);
            }

            UiCommand::EnterPip { tab_id } => {
                let target_id = {
                    let ctrl = this.lock().expect("controller lock poisoned");
                    tab_id.or_else(|| ctrl.store.state.active_tab_id.clone())
                };
                if let Some(tid) = target_id {
                    Self::enter_pip_on_ui(this, &tid, true);
                }
            }

            UiCommand::ExitPip { activate } => {
                Self::exit_pip_on_ui(this, activate);
                Self::sync_ui_on_ui(this, true);
            }

            UiCommand::TogglePipMute => {
                let browser = {
                    let ctrl = this.lock().expect("controller lock poisoned");
                    ctrl.pip
                        .as_ref()
                        .and_then(|p| ctrl.live_tabs.get(&p.tab_id))
                        .and_then(|lt| lt.browser.clone())
                };
                if let Some(b) = browser
                    && let Some(host) = b.host()
                {
                    let muted = host.is_audio_muted() != 0;
                    host.set_audio_muted(if muted { 0 } else { 1 });
                }
                Self::sync_ui_on_ui(this, true);
            }

            UiCommand::TogglePipPlayPause => {
                let browser = {
                    let ctrl = this.lock().expect("controller lock poisoned");
                    ctrl.pip
                        .as_ref()
                        .and_then(|p| ctrl.live_tabs.get(&p.tab_id))
                        .and_then(|lt| lt.browser.clone())
                };
                if let Some(b) = browser {
                    send_renderer_signal(&b, MSG_PIP_TOGGLE_PLAY, None);
                }
            }

            UiCommand::TogglePipVideoFocus => {
                let (browser, new_focus) = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let (pip_tab_id, focus) = {
                        let Some(pip) = &mut ctrl.pip else {
                            return;
                        };
                        pip.video_focus = !pip.video_focus;
                        (pip.tab_id.clone(), pip.video_focus)
                    };
                    let b = ctrl
                        .live_tabs
                        .get(&pip_tab_id)
                        .and_then(|lt| lt.browser.clone());
                    (b, focus)
                };
                if let Some(b) = browser {
                    send_renderer_signal(
                        &b,
                        if new_focus {
                            MSG_PIP_CSS_ENTER
                        } else {
                            MSG_PIP_CSS_EXIT
                        },
                        None,
                    );
                }
                Self::sync_ui_on_ui(this, true);
            }

            UiCommand::SetPipCorner { corner } => {
                let changed = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let ok = ctrl.store.set_pip_corner(corner);
                    if ok {
                        ctrl.schedule_persist_locked();
                    }
                    ok
                };
                if changed {
                    Self::reanchor_pip_corner_on_ui(this);
                    Self::sync_ui_on_ui(this, true);
                }
            }

            UiCommand::SetPipSize { size } => {
                let changed = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let ok = ctrl.store.set_pip_size(size);
                    if ok {
                        ctrl.schedule_persist_locked();
                    }
                    ok
                };
                if changed {
                    Self::resize_pip_on_ui(this);
                    Self::sync_ui_on_ui(this, true);
                }
            }

            UiCommand::PipDragStart => {
                let (overlay, popout) = {
                    let ctrl = this.lock().expect("controller lock poisoned");
                    (
                        ctrl.pip.as_ref().and_then(|p| p.overlay.clone()),
                        ctrl.pip.as_ref().and_then(|p| p.popout_window.clone()),
                    )
                };
                if let Some(ov) = overlay {
                    let origin = ov.position();
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    if let Some(pip) = &mut ctrl.pip {
                        pip.drag_origin = Some(origin);
                    }
                } else if let Some(pop) = popout {
                    let b = pop.bounds();
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    if let Some(pip) = &mut ctrl.pip {
                        pip.drag_origin = Some(Point { x: b.x, y: b.y });
                    }
                }
            }

            UiCommand::PipDragMove { dx, dy } => {
                let info = {
                    let ctrl = this.lock().expect("controller lock poisoned");
                    let Some(pip) = &ctrl.pip else { return };
                    let Some(win) = ctrl.window.clone() else {
                        return;
                    };
                    (
                        win,
                        pip.overlay.clone(),
                        pip.popout_window.clone(),
                        pip.bar_browser.clone(),
                    )
                };
                let (win, overlay, popout, bar_browser) = info;
                if let Some(overlay) = overlay {
                    let cur = overlay.position();
                    let win_size = win.size();
                    let pip_size = overlay.size();
                    let target = clamp_pip_position(
                        &Point {
                            x: cur.x + dx,
                            y: cur.y + dy,
                        },
                        &win_size,
                        &pip_size,
                    );
                    overlay.set_position(Some(&target));
                    {
                        let mut ctrl = this.lock().expect("controller lock poisoned");
                        ctrl.last_custom_pip_pos = Some(target.clone());
                        if let Some(pip) = &mut ctrl.pip {
                            pip.custom_pos = Some(target);
                        }
                    }
                } else if let Some(pop) = popout {
                    let b = pop.bounds();
                    pop.set_bounds(Some(&Rect {
                        x: b.x + dx,
                        y: b.y + dy,
                        width: b.width,
                        height: b.height,
                    }));
                }
                if let Some(bar_b) = bar_browser
                    && let Some(frame) = bar_b.main_frame()
                {
                    let js = CefString::from(
                        "window.__rowserPipMoved&&window.__rowserPipMoved();",
                    );
                    let src = CefString::from("rowser://pip");
                    frame.execute_java_script(Some(&js), Some(&src), 0);
                }
            }

            UiCommand::PopoutPip => {
                Self::popout_pip_on_ui(this);
            }

            UiCommand::OpenSettings => {
                let target_tab_id = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    if let Some(existing_id) = ctrl.store.find_tab_by_url_prefix(SETTINGS_URL) {
                        ctrl.store.activate_tab(&existing_id);
                        ctrl.schedule_persist_locked();
                        existing_id
                    } else {
                        let tab =
                            ctrl.store
                                .create_tab(Some(SETTINGS_URL.to_string()), None, true);
                        ctrl.schedule_persist_locked();
                        tab.id
                    }
                };
                Self::show_or_spawn_tab_on_ui(this, &target_tab_id, true);
                Self::sync_ui_on_ui(this, true);
            }

            UiCommand::OpenGithub => {
                let (target_tab_id, poller) = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let gh_id = ctrl.store.ensure_permanent_github_tab();
                    ctrl.store.activate_tab(&gh_id);
                    ctrl.schedule_persist_locked();
                    (gh_id, ctrl.github.clone())
                };
                Self::show_or_spawn_tab_on_ui(this, &target_tab_id, true);
                Self::sync_ui_on_ui(this, true);
                Self::sync_github_on_ui(this);
                if let Some(gh) = poller {
                    gh.request_refresh_if_stale(15);
                }
            }

            UiCommand::OpenTerminal => {
                let target_tab_id = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let term_id = ctrl.store.ensure_permanent_terminal_tab();
                    ctrl.store.activate_tab(&term_id);
                    ctrl.schedule_persist_locked();
                    term_id
                };
                Self::show_or_spawn_tab_on_ui(this, &target_tab_id, true);
                Self::sync_ui_on_ui(this, true);
            }

            UiCommand::ZoomIn => {
                Self::adjust_active_zoom_on_ui(this, 1);
            }

            UiCommand::ZoomOut => {
                Self::adjust_active_zoom_on_ui(this, -1);
            }

            UiCommand::ZoomReset => {
                Self::adjust_active_zoom_on_ui(this, 0);
            }

            UiCommand::GithubRefresh => {
                let poller = {
                    let ctrl = this.lock().expect("controller lock poisoned");
                    ctrl.github.clone()
                };
                if let Some(gh) = poller {
                    gh.request_refresh();
                }
            }

            UiCommand::ToggleAssistant => {
                let (collapsed, assistant_view, assistant_browser, window) = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    ctrl.assistant_collapsed = !ctrl.assistant_collapsed;
                    ctrl.assistant_collapsed_shared
                        .store(ctrl.assistant_collapsed, Ordering::Relaxed);
                    (
                        ctrl.assistant_collapsed,
                        ctrl.assistant_view.clone(),
                        ctrl.assistant_browser.clone(),
                        ctrl.window.clone(),
                    )
                };
                if let Some(av) = assistant_view {
                    av.set_visible(if collapsed { 0 } else { 1 });
                    av.invalidate_layout();
                }
                if let Some(ab) = assistant_browser
                    && let Some(host) = ab.host()
                {
                    host.was_hidden(if collapsed { 1 } else { 0 });
                }
                if let Some(win) = window {
                    win.layout();
                }
                Self::sync_ui_on_ui(this, !collapsed);
                if !collapsed {
                    Self::check_assistant_auth_status_on_ui(this);
                }
            }

            UiCommand::AssistantReady => {
                Self::sync_ui_on_ui(this, true);
                Self::check_assistant_auth_status_on_ui(this);
            }

            UiCommand::AssistantOpenGoogleLogin => {
                let tab_id = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let tab = ctrl.store.create_tab(
                        Some("https://accounts.google.com/".to_string()),
                        None,
                        true,
                    );
                    ctrl.schedule_persist_locked();
                    tab.id
                };
                Self::show_or_spawn_tab_on_ui(this, &tab_id, true);
                Self::sync_ui_on_ui(this, true);
            }

            UiCommand::AssistantSetProvider { provider } => {
                let Some(p) = Provider::from_id(&provider) else { return };
                let (changed, run) = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let changed = ctrl.store.set_assistant_provider(p.id());
                    if changed {
                        ctrl.schedule_persist_locked();
                        ctrl.assistant.conversation_id = None;
                        ctrl.assistant.history.clear();
                        ctrl.assistant.history_pending_user = None;
                        ctrl.assistant.pending_turn = None;
                        ctrl.assistant.auto_act_turns.clear();
                    }
                    (changed, if changed { ctrl.assistant.active_run.take() } else { None })
                };
                if let Some(r) = run {
                    r.cancel();
                }
                if changed {
                    Self::emit_assistant_event_on_ui(this, &AssistantEvent::Reset);
                }
                Self::check_assistant_auth_status_on_ui(this);
            }

            UiCommand::AssistantSetModel { provider, model } => {
                if Provider::from_id(&provider).is_none() {
                    return;
                }
                let mut ctrl = this.lock().expect("controller lock poisoned");
                if ctrl.store.set_assistant_model(&provider, &model) {
                    ctrl.schedule_persist_locked();
                }
            }

            UiCommand::AssistantSaveKey { provider, key } => {
                let Some(p) = Provider::from_id(&provider).filter(|p| p.uses_api_key()) else {
                    return;
                };
                let keys = this.lock().expect("controller lock poisoned").assistant.keys.clone();
                let this_evt = this.clone();
                std::thread::spawn(move || {
                    let key = key.trim().to_string();
                    let (state, message) = match keys.set(p, &key) {
                        Ok(()) if key.is_empty() => ("key_saved", "API key removed.".to_string()),
                        Ok(()) => ("key_saved", "API key saved in the Keychain.".to_string()),
                        Err(e) => ("key_error", e),
                    };
                    let event = AssistantEvent::SignIn {
                        provider: p.id().into(),
                        state: state.into(),
                        message,
                        url: None,
                    };
                    let mut task = AssistantEventTask::new(this_evt, event);
                    post_task(ThreadId::UI, Some(&mut task));
                });
            }

            UiCommand::AssistantSignIn { provider } => {
                let Some(p) = Provider::from_id(&provider) else { return };
                if p == Provider::Gemini {
                    Self::execute_command_on_ui(this, UiCommand::AssistantOpenGoogleLogin);
                    return;
                }
                if !matches!(p, Provider::Claude | Provider::Codex) {
                    return;
                }
                let (prev, work_dir) = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    (ctrl.assistant.login.take(), ctrl.assistant.screenshot_dir.clone())
                };
                if let Some(prev) = prev {
                    prev.cancel();
                }
                let this_evt = this.clone();
                let run = assistant_providers::spawn_login(p, &work_dir, move |evt| {
                    let mut task = AssistantEventTask::new(this_evt.clone(), evt);
                    post_task(ThreadId::UI, Some(&mut task));
                });
                this.lock().expect("controller lock poisoned").assistant.login = Some(run);
            }

            UiCommand::AssistantStop => {
                let run = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    ctrl.assistant.pending_turn = None;
                    ctrl.assistant.active_run.take()
                };
                if let Some(r) = run {
                    r.cancel();
                }
            }

            UiCommand::AssistantReset => {
                let run = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    ctrl.assistant.conversation_id = None;
                    ctrl.assistant.history.clear();
                    ctrl.assistant.history_pending_user = None;
                    ctrl.assistant.pending_turn = None;
                    ctrl.assistant.auto_act_turns.clear();
                    ctrl.assistant.active_run.take()
                };
                if let Some(r) = run {
                    r.cancel();
                }
                Self::emit_assistant_event_on_ui(this, &AssistantEvent::Reset);
            }

            UiCommand::AssistantSend {
                prompt,
                include_dom,
                include_screenshot,
                auto_act,
            } => {
                Self::start_assistant_turn_on_ui(
                    this,
                    prompt,
                    include_dom,
                    include_screenshot,
                    auto_act,
                );
            }

            UiCommand::AssistantRunAction {
                action_id,
                action_json,
            } => {
                Self::execute_assistant_action_on_ui(this, action_id, &action_json);
            }

            UiCommand::SetSearchEngine { template } => {
                let changed = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    let ok = ctrl.store.set_search_engine(template);
                    if ok {
                        ctrl.schedule_persist_locked();
                    }
                    ok
                };
                if changed {
                    Self::sync_ui_on_ui(this, true);
                }
            }
        }
    }

    // ========================================================================
    // Window-in-Window (PiP Mini Deck) Engine
    // ========================================================================

    fn handle_video_probe_result_on_ui(
        this: &Arc<Mutex<Self>>,
        tab_id: &str,
        playing: bool,
    ) {
        {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            if ctrl.pip.as_ref().is_some_and(|p| p.tab_id == tab_id) {
                if playing {
                    ctrl.pip_wake_lock.acquire("Rowser: video playing in Picture-in-Picture");
                } else {
                    ctrl.pip_wake_lock.release();
                }
            }
        }
        let (should_auto_pip, hide_target) = {
            let ctrl = this.lock().expect("controller lock poisoned");
            let is_still_inactive = ctrl.visible_tab_id.as_deref() != Some(tab_id);
            let pip_active = ctrl.pip.is_some();
            let already_pip = ctrl
                .pip
                .as_ref()
                .is_some_and(|p| p.tab_id.as_str() == tab_id);
            // Never let Auto-PiP hijack/pause a video that is already playing in PiP.
            if playing && ctrl.store.state.auto_pip && is_still_inactive && !pip_active {
                (true, None)
            } else if is_still_inactive && !already_pip {
                let target = ctrl
                    .live_tabs
                    .get(tab_id)
                    .map(|lt| (lt.browser_view.clone(), lt.browser.clone()));
                (false, target)
            } else {
                (false, None)
            }
        };

        if should_auto_pip {
            Self::enter_pip_on_ui(this, tab_id, false);
        } else if let Some((bv, b_opt)) = hide_target {
            // Non-video background tab: hide view & suspend compositor.
            bv.set_visible(0);
            if let Some(b) = b_opt.or_else(|| bv.browser())
                && let Some(host) = b.host()
            {
                host.was_hidden(1);
            }
        }
    }

    /// Pops `tab_id` into a floating Window-in-Window Overlay inside the main Rowser window
    /// by reparenting its live Chromium `BrowserView` (zero reload, zero dropped frames).
    fn enter_pip_on_ui(this: &Arc<Mutex<Self>>, tab_id: &str, switch_away_if_active: bool) {
        this.lock().expect("controller lock poisoned").last_pip_wake_probe = None;
        let (existing_pip_tab, is_currently_active, fallback_active_id) = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            if ctrl.store.tab(tab_id).is_none_or(|t| t.terminal_cwd.is_some()) {
                return;
            }
            if ctrl
                .pip
                .as_ref()
                .is_some_and(|p| p.tab_id.as_str() == tab_id)
            {
                return;
            }
            let old_pip = ctrl.pip.as_ref().map(|p| p.tab_id.clone());
            let is_active = ctrl.store.state.active_tab_id.as_deref() == Some(tab_id);

            let fallback = if is_active && switch_away_if_active {
                if let Some(other) = ctrl
                    .store
                    .state
                    .tabs
                    .iter()
                    .find(|t| t.id != tab_id)
                    .map(|t| t.id.clone())
                {
                    ctrl.store.activate_tab(&other);
                    ctrl.schedule_persist_locked();
                    Some(other)
                } else {
                    let fresh = ctrl.store.create_tab(Some(NEWTAB_URL.to_string()), None, true);
                    ctrl.schedule_persist_locked();
                    Some(fresh.id)
                }
            } else {
                None
            };
            (old_pip, is_active, fallback)
        };

        // If another tab was already in PiP, silently dock it back first.
        if existing_pip_tab.is_some() {
            Self::exit_pip_on_ui(this, false);
        }

        // Ensure the target tab has a live BrowserView.
        let need_spawn = {
            let ctrl = this.lock().expect("controller lock poisoned");
            !ctrl.live_tabs.contains_key(tab_id)
        };
        if need_spawn {
            Self::spawn_background_tab_on_ui(this, tab_id);
        }

        // Remove the tab's BrowserView from main content_panel so we can reparent it cleanly.
        let (window, content_panel, tab_bv, tab_browser, corner, size_preset, collapsed, width) = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            if ctrl.visible_tab_id.as_deref() == Some(tab_id) {
                ctrl.visible_tab_id = None;
            }
            let Some(lt) = ctrl.live_tabs.get(tab_id) else {
                return;
            };
            let Some(win) = ctrl.window.clone() else {
                return;
            };
            let Some(panel) = ctrl.content_panel.clone() else {
                return;
            };
            (
                win,
                panel,
                lt.browser_view.clone(),
                lt.browser.clone(),
                ctrl.store.state.pip_corner.clone(),
                ctrl.store.state.pip_size.clone(),
                ctrl.store.state.sidebar_collapsed,
                ctrl.store.state.sidebar_width,
            )
        };

        let mut tab_as_view = View::from(&tab_bv);
        content_panel.remove_child_view(Some(&mut tab_as_view));
        content_panel.layout();

        // If the user popped out the active tab manually, reveal the fallback browsing tab behind it.
        if is_currently_active && let Some(next_id) = fallback_active_id {
            Self::show_or_spawn_tab_on_ui(this, &next_id, true);
        }

        // Build the floating Cyberpunk Winamp Mini Deck overlay container:
        // [ 30px PipBar BrowserView / Live Video BrowserView ]
        let mut container_delegate = EmptyPanelDelegate::new();
        let Some(container_panel) = panel_create(Some(&mut container_delegate)) else {
            // Rollback cleanly if panel creation ever fails
            content_panel.add_child_view(Some(&mut tab_as_view));
            return;
        };
        container_panel.set_background_color(PIP_FRAME_COLOR);

        let box_settings = BoxLayoutSettings {
            horizontal: 0,
            inside_border_insets: Insets {
                top: 2,
                left: 2,
                bottom: 2,
                right: 2,
            },
            between_child_spacing: 0,
            main_axis_alignment: AxisAlignment::START,
            cross_axis_alignment: AxisAlignment::STRETCH,
            ..Default::default()
        };
        let Some(box_layout) = container_panel.set_to_box_layout(Some(&box_settings)) else {
            content_panel.add_child_view(Some(&mut tab_as_view));
            return;
        };

        let mut bar_client = ChromeUiClient::new(this.clone(), ChromeRole::PipBar);
        let mut bar_delegate = PipBarViewDelegate::new();
        let bar_settings = BrowserSettings {
            background_color: CHROME_BG_COLOR,
            ..Default::default()
        };
        let bar_url = CefString::from(PIP_BAR_URL);
        let Some(bar_view) = browser_view_create(
            Some(&mut bar_client),
            Some(&bar_url),
            Some(&bar_settings),
            None,
            None,
            Some(&mut bar_delegate),
        ) else {
            content_panel.add_child_view(Some(&mut tab_as_view));
            return;
        };
        bar_view.set_background_color(CHROME_BG_COLOR);

        let mut pip_content_delegate = EmptyPanelDelegate::new();
        let Some(pip_content_panel) = panel_create(Some(&mut pip_content_delegate)) else {
            content_panel.add_child_view(Some(&mut tab_as_view));
            return;
        };
        pip_content_panel.set_background_color(0xFF00_0000);
        let _fill = pip_content_panel.set_to_fill_layout();

        // Mount reparented live video BrowserView into pip_content_panel
        let mut reparent_view = View::from(&tab_bv);
        pip_content_panel.add_child_view(Some(&mut reparent_view));
        tab_bv.set_visible(1);

        let mut bar_as_view = View::from(&bar_view);
        container_panel.add_child_view(Some(&mut bar_as_view));
        box_layout.set_flex_for_view(Some(&mut bar_as_view), 0);

        let mut pip_content_as_view = View::from(&pip_content_panel);
        container_panel.add_child_view(Some(&mut pip_content_as_view));
        box_layout.set_flex_for_view(Some(&mut pip_content_as_view), 1);

        // Attach free-moving floating overlay to main Window using DockingMode::CUSTOM!
        let mut container_as_view = View::from(&container_panel);
        let Some(overlay) =
            window.add_overlay_view(Some(&mut container_as_view), DockingMode::CUSTOM, 1)
        else {
            pip_content_panel.remove_child_view(Some(&mut reparent_view));
            content_panel.add_child_view(Some(&mut reparent_view));
            return;
        };

        let saved_custom_pos = {
            let ctrl = this.lock().expect("controller lock poisoned");
            ctrl.last_custom_pip_pos.clone()
        };
        let win_size = window.size();
        let dim = pip_clamped_size(&size_preset, &win_size);
        let pos = match &saved_custom_pos {
            Some(p) => clamp_pip_position(p, &win_size, &dim),
            None => pip_corner_position(&corner, &win_size, &dim, collapsed, width),
        };
        let bounds = Rect {
            x: pos.x,
            y: pos.y,
            width: dim.width,
            height: dim.height,
        };
        overlay.set_bounds(Some(&bounds));
        overlay.set_visible(1);
        container_panel.layout();

        // Keep video compositor awake and apply clean full-bleed video focus CSS
        if let Some(b) = tab_browser.or_else(|| tab_bv.browser()) {
            if let Some(host) = b.host() {
                host.was_hidden(0);
            }
            send_renderer_signal(&b, MSG_PIP_CSS_ENTER, None);
        }

        {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            ctrl.pip = Some(PipOverlay {
                tab_id: tab_id.to_string(),
                container_panel,
                content_panel: pip_content_panel,
                bar_browser: bar_view.browser(),
                overlay: Some(overlay),
                popout_window: None,
                popout_allow_close: None,
                video_focus: true,
                custom_pos: saved_custom_pos.map(|_| pos),
                drag_origin: None,
            });
        }

        Self::sync_ui_on_ui(this, true);
    }

    /// Docks the Window-in-Window tab cleanly back into `content_panel` and destroys the overlay.
    fn exit_pip_on_ui(this: &Arc<Mutex<Self>>, activate_tab: bool) {
        let Some((pip, tab_bv, tab_browser, main_content_panel)) = ({
            let mut ctrl = this.lock().expect("controller lock poisoned");
            let Some(pip) = ctrl.pip.take() else {
                return;
            };
            ctrl.pip_wake_lock.release();
            let lt = ctrl.live_tabs.get(&pip.tab_id);
            let bv = lt.map(|l| l.browser_view.clone());
            let b = lt.and_then(|l| l.browser.clone());
            let panel = ctrl.content_panel.clone();
            if activate_tab {
                ctrl.store.activate_tab(&pip.tab_id);
                ctrl.schedule_persist_locked();
            }
            Some((pip, bv, b, panel))
        }) else {
            return;
        };

        // Restore full page layout (and pause if user dismissed with X rather than docking back)
        if let Some(b) = tab_browser.as_ref() {
            send_renderer_signal(b, MSG_PIP_CSS_EXIT, None);
            if !activate_tab {
                send_renderer_signal(b, MSG_PIP_PAUSE, None);
            }
        }

        // Remove live video BrowserView from the overlay BEFORE destroying the overlay!
        if let Some(bv) = &tab_bv {
            let mut view = View::from(bv);
            pip.content_panel.remove_child_view(Some(&mut view));
        }

        // Hide overlay immediately, and defer overlay.destroy() until bar_browser's
        // on_browser_before_close fires so Chromium never sees a detached BrowserView
        // while bar_browser is still closing asynchronously.
        if let Some(ov) = pip.overlay {
            ov.set_visible(0);
            if let Some(bar_b) = pip.bar_browser {
                let bar_id = bar_b.identifier();
                {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    ctrl.closing_overlays.insert(bar_id, ov);
                }
                if let Some(host) = bar_b.host() {
                    host.close_browser(1);
                }
            } else {
                ov.destroy();
            }
        } else {
            if let Some(allow) = pip.popout_allow_close {
                allow.store(true, Ordering::Relaxed);
            }
            if let Some(pop) = pip.popout_window {
                let mut cv = View::from(&pip.container_panel);
                pop.remove_child_view(Some(&mut cv));
                pop.close();
            }
            if let Some(bar_b) = pip.bar_browser
                && let Some(host) = bar_b.host()
            {
                host.close_browser(1);
            }
        }

        // Re-mount live video BrowserView straight back into main content_panel
        if let (Some(panel), Some(bv)) = (main_content_panel, tab_bv) {
            let mut view = View::from(&bv);
            panel.add_child_view(Some(&mut view));
            let ps = panel.size();
            if ps.width > 0 && ps.height > 0 {
                bv.set_bounds(Some(&Rect {
                    x: 0,
                    y: 0,
                    width: ps.width,
                    height: ps.height,
                }));
            }
            panel.invalidate_layout();
            panel.layout();
            if activate_tab {
                Self::show_or_spawn_tab_on_ui(this, &pip.tab_id, true);
            } else {
                bv.set_visible(0);
                if let Some(b) = tab_browser.or_else(|| bv.browser())
                    && let Some(host) = b.host()
                {
                    host.was_hidden(1);
                }
            }
        }
    }

    pub fn attach_pip_popout_window(
        this: &Arc<Mutex<Self>>,
        window: Window,
        allow_close: Arc<AtomicBool>,
    ) {
        let mut ctrl = this.lock().expect("controller lock poisoned");
        if let Some(pip) = &mut ctrl.pip {
            pip.popout_window = Some(window);
            pip.popout_allow_close = Some(allow_close);
        } else {
            // PiP exited while window was opening; close it immediately.
            allow_close.store(true, Ordering::Relaxed);
            drop(ctrl);
            window.close();
        }
    }

    /// Detaches the active PiP Mini Deck into a separate always-on-top OS window
    /// (allowing it to move outside the browser window bounds and across monitors),
    /// or re-attaches it as an in-window overlay if already detached.
    fn popout_pip_on_ui(this: &Arc<Mutex<Self>>) {
        enum Action {
            None,
            Reattach {
                main_win: Window,
                pop: Window,
                allow_close: Option<Arc<AtomicBool>>,
                container: Panel,
            },
            Detach {
                overlay: OverlayController,
                container: Panel,
                initial_bounds: Rect,
            },
        }

        // Release controller lock before ANY CEF window/overlay calls to prevent
        // same-thread Mutex deadlock with WindowDelegate::on_window_created.
        let action = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            let Some(main_win) = ctrl.window.clone() else {
                return;
            };
            let Some(pip) = ctrl.pip.as_mut() else {
                return;
            };
            if let Some(pop) = pip.popout_window.take() {
                Action::Reattach {
                    main_win,
                    pop,
                    allow_close: pip.popout_allow_close.take(),
                    container: pip.container_panel.clone(),
                }
            } else if let Some(ov) = pip.overlay.take() {
                let win_bounds = main_win.bounds();
                let ov_bounds = ov.bounds();
                let initial_bounds = Rect {
                    x: win_bounds.x + ov_bounds.x,
                    y: win_bounds.y + ov_bounds.y,
                    width: ov_bounds.width.max(220),
                    height: ov_bounds.height.max(150),
                };
                Action::Detach {
                    overlay: ov,
                    container: pip.container_panel.clone(),
                    initial_bounds,
                }
            } else {
                Action::None
            }
        };

        match action {
            Action::None => return,
            Action::Reattach {
                main_win,
                pop,
                allow_close,
                container,
            } => {
                if let Some(allow) = allow_close {
                    allow.store(true, Ordering::Relaxed);
                }
                let mut cv = View::from(&container);
                pop.remove_child_view(Some(&mut cv));
                pop.close();
                if let Some(ov) =
                    main_win.add_overlay_view(Some(&mut cv), DockingMode::CUSTOM, 1)
                {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    if let Some(pip) = ctrl.pip.as_mut() {
                        pip.overlay = Some(ov);
                    }
                    drop(ctrl);
                    Self::refresh_pip_insets_on_ui(this);
                }
            }
            Action::Detach {
                overlay,
                container,
                initial_bounds,
            } => {
                overlay.set_visible(0);
                overlay.destroy();
                let allow_close = Arc::new(AtomicBool::new(false));
                let mut delegate = PipPopoutWindowDelegate::new(
                    this.clone(),
                    container,
                    initial_bounds,
                    allow_close,
                );
                window_create_top_level(Some(&mut delegate));
            }
        }
        Self::sync_ui_on_ui(this, true);
    }

    fn refresh_pip_insets_on_ui(this: &Arc<Mutex<Self>>) {
        let info = {
            let ctrl = this.lock().expect("controller lock poisoned");
            let Some(pip) = ctrl.pip.as_ref() else {
                return;
            };
            let Some(overlay) = pip.overlay.clone() else {
                return;
            };
            let Some(win) = ctrl.window.clone() else {
                return;
            };
            (
                win,
                overlay,
                pip.container_panel.clone(),
                pip.custom_pos.clone(),
                ctrl.store.state.pip_corner.clone(),
                ctrl.store.state.pip_size.clone(),
                ctrl.store.state.sidebar_collapsed,
                ctrl.store.state.sidebar_width,
            )
        };
        let (window, overlay, container, custom_pos, corner, size_preset, collapsed, width) = info;
        let win_size = window.size();
        let dim = pip_clamped_size(&size_preset, &win_size);
        let pos = match &custom_pos {
            Some(p) => clamp_pip_position(p, &win_size, &dim),
            None => pip_corner_position(&corner, &win_size, &dim, collapsed, width),
        };
        overlay.set_bounds(Some(&Rect {
            x: pos.x,
            y: pos.y,
            width: dim.width,
            height: dim.height,
        }));
        container.layout();
    }

    fn resize_pip_on_ui(this: &Arc<Mutex<Self>>) {
        Self::refresh_pip_insets_on_ui(this);
    }

    fn reanchor_pip_corner_on_ui(this: &Arc<Mutex<Self>>) {
        {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            ctrl.last_custom_pip_pos = None;
            if let Some(pip) = &mut ctrl.pip {
                pip.custom_pos = None;
                pip.drag_origin = None;
            }
        }
        Self::refresh_pip_insets_on_ui(this);
    }

    // ========================================================================
    // Live Tab Management
    // ========================================================================

    fn active_live_browser(this: &Arc<Mutex<Self>>) -> Option<Browser> {
        let ctrl = this.lock().expect("controller lock poisoned");
        let active_id = ctrl.store.state.active_tab_id.as_ref()?;
        ctrl.live_tabs.get(active_id)?.browser.clone()
    }

    fn adjust_active_zoom_on_ui(this: &Arc<Mutex<Self>>, delta: i32) {
        if let Some(browser) = Self::active_live_browser(this)
            && let Some(host) = browser.host()
        {
            let next = if delta == 0 {
                0.0
            } else {
                step_zoom_level(host.zoom_level(), delta)
            };
            host.set_zoom_level(next);
            Self::sync_ui_on_ui(this, false);
        }
    }

    fn spawn_background_tab_on_ui(this: &Arc<Mutex<Self>>, tab_id: &str) {
        let (url, content_panel, active_bv) = {
            let ctrl = this.lock().expect("controller lock poisoned");
            if ctrl.live_tabs.contains_key(tab_id) {
                return;
            }
            let Some(tab) = ctrl.store.tab(tab_id) else {
                return;
            };
            let Some(panel) = ctrl.content_panel.clone() else {
                return;
            };
            let active_bv = ctrl
                .visible_tab_id
                .as_ref()
                .and_then(|id| ctrl.live_tabs.get(id))
                .map(|lt| lt.browser_view.clone());
            (tab.url.clone(), panel, active_bv)
        };

        let ps = content_panel.size();
        let width = if ps.width > 0 { ps.width } else { 1280 };
        let height = if ps.height > 0 { ps.height } else { 800 };

        let bv = Self::create_tab_browser_view(this, tab_id, &url);
        // Attach only after registering: CEF may synchronously call on_after_created.
        let mut view = View::from(&bv);
        let mut ctrl = this.lock().expect("controller lock poisoned");
        ctrl.live_tabs.entry(tab_id.to_string()).or_insert(LiveTab {
            browser: bv.browser(),
            browser_view: bv.clone(),
            runtime: TabRuntimeInfo {
                loaded: true,
                is_loading: true,
                can_go_back: false,
                can_go_forward: false,
            },
        });
        drop(ctrl);
        content_panel.add_child_view(Some(&mut view));
        content_panel.reorder_child_view(Some(&mut view), 0);
        if let Some(active) = active_bv {
            let mut active_view = View::from(&active);
            content_panel.reorder_child_view(Some(&mut active_view), -1);
        }
        // Keep the freshly spawned background tab sized and compositing underneath
        // the active tab briefly so SPAs (like Google Docs) finish requestAnimationFrame
        // initialization instead of stalling at 0x0 with rAF paused; terminal_tick
        // re-hides it automatically once the keep-awake window expires.
        let keep_awake = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            ctrl.terminals
                .keep_bg_awake(tab_id, std::time::Duration::from_secs(6))
        };
        bv.set_bounds(Some(&Rect {
            x: 0,
            y: 0,
            width,
            height,
        }));
        if keep_awake {
            bv.set_visible(1);
            if let Some(b) = bv.browser()
                && let Some(host) = b.host()
            {
                host.was_hidden(0);
                host.was_resized();
            }
        } else {
            if let Some(b) = bv.browser()
                && let Some(host) = b.host()
            {
                host.was_resized();
                host.was_hidden(1);
            }
            bv.set_visible(0);
        }
    }

    /// Temporarily sizes and unhides a background tab underneath the active tab so
    /// compositor-backed operations (DevTools `Page.captureScreenshot`, layout-dependent
    /// snapshots, and native input on background tabs) succeed on Linux without flickering
    /// or stealing focus. Returns `(was_background, (viewport_width, viewport_height))`.
    pub(super) fn prepare_background_tab_on_ui(
        this: &Arc<Mutex<Self>>,
        tab_id: &str,
        hold: std::time::Duration,
    ) -> (bool, (i32, i32)) {
        let (is_background, target_bv, target_browser, content_panel, active_bv) = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            let Some((target_bv, target_browser)) = ctrl
                .live_tabs
                .get(tab_id)
                .map(|live| (live.browser_view.clone(), live.browser.clone()))
            else {
                return (false, (0, 0));
            };
            let is_visible_main = ctrl.visible_tab_id.as_deref() == Some(tab_id);
            let is_pip = ctrl
                .pip
                .as_ref()
                .is_some_and(|p| p.tab_id.as_str() == tab_id);
            let is_bg = !is_visible_main && !is_pip;
            if is_bg && !hold.is_zero() {
                ctrl.terminals.keep_bg_awake(tab_id, hold);
            }
            let active_bv = ctrl
                .visible_tab_id
                .as_ref()
                .filter(|id| id.as_str() != tab_id)
                .and_then(|id| ctrl.live_tabs.get(id))
                .map(|lt| lt.browser_view.clone());
            (
                is_bg,
                target_bv,
                target_browser,
                ctrl.content_panel.clone(),
                active_bv,
            )
        };

        let ps = content_panel
            .as_ref()
            .map(|p| p.size())
            .unwrap_or(Size { width: 0, height: 0 });
        let bs = target_bv.size();
        let width = if ps.width > 0 {
            ps.width
        } else if bs.width > 0 {
            bs.width
        } else {
            1280
        };
        let height = if ps.height > 0 {
            ps.height
        } else if bs.height > 0 {
            bs.height
        } else {
            800
        };

        if !is_background {
            return (false, (width, height));
        }

        if let Some(panel) = &content_panel {
            let mut view = View::from(&target_bv);
            panel.reorder_child_view(Some(&mut view), 0);
            if let Some(active) = active_bv {
                let mut active_view = View::from(&active);
                panel.reorder_child_view(Some(&mut active_view), -1);
            }
        }
        if bs.width != width || bs.height != height {
            target_bv.set_bounds(Some(&Rect {
                x: 0,
                y: 0,
                width,
                height,
            }));
        }
        target_bv.set_visible(1);
        if let Some(b) = target_browser.or_else(|| target_bv.browser())
            && let Some(host) = b.host()
        {
            host.was_hidden(0);
            host.was_resized();
        }
        (true, (width, height))
    }

    /// Re-hides a background tab previously woken by `prepare_background_tab_on_ui`
    /// unless the user has since switched to it or floated it in PiP.
    pub(super) fn restore_background_tab_on_ui(this: &Arc<Mutex<Self>>, tab_id: &str) {
        let hide = {
            let ctrl = this.lock().expect("controller lock poisoned");
            let is_visible_main = ctrl.visible_tab_id.as_deref() == Some(tab_id);
            let is_pip = ctrl
                .pip
                .as_ref()
                .is_some_and(|p| p.tab_id.as_str() == tab_id);
            if is_visible_main || is_pip {
                None
            } else {
                ctrl.live_tabs
                    .get(tab_id)
                    .map(|lt| (lt.browser_view.clone(), lt.browser.clone()))
            }
        };
        if let Some((bv, b_opt)) = hide {
            bv.set_visible(0);
            if let Some(b) = b_opt.or_else(|| bv.browser())
                && let Some(host) = b.host()
            {
                host.was_hidden(1);
            }
        }
    }

    /// O(1) tab switch with automatic Window-in-Window probing for playing video tabs!
    fn show_or_spawn_tab_on_ui(this: &Arc<Mutex<Self>>, tab_id: &str, focus: bool) {
        // If user clicked the tab that is currently floating in Window-in-Window, dock it back!
        let is_currently_in_pip = {
            let ctrl = this.lock().expect("controller lock poisoned");
            ctrl.pip
                .as_ref()
                .is_some_and(|p| p.tab_id.as_str() == tab_id)
        };
        if is_currently_in_pip {
            Self::exit_pip_on_ui(this, true);
            return;
        }

        let (
            prev_visible,
            prev_should_probe,
            existing_bv,
            existing_browser,
            tab_url,
            tab_title,
            content_panel,
            window,
        ) = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            let Some(tab) = ctrl.store.tab(tab_id) else {
                return;
            };
            let tab_url = tab.url.clone();
            let tab_title = tab.display_title().to_string();

            let pip_tab_id = ctrl.pip.as_ref().map(|p| p.tab_id.as_str());
            let prev_id_opt = ctrl
                .visible_tab_id
                .as_ref()
                .filter(|prev_id| {
                    prev_id.as_str() != tab_id && Some(prev_id.as_str()) != pip_tab_id
                })
                .cloned();

            let prev = prev_id_opt.as_ref().and_then(|prev_id| {
                ctrl.live_tabs
                    .get(prev_id)
                    .map(|lt| (prev_id.clone(), lt.browser_view.clone(), lt.browser.clone()))
            });

            // Only Auto-PiP when no PiP Mini Deck is already active; never hijack an existing PiP.
            let probe = ctrl.pip.is_none()
                && prev_id_opt.as_ref().is_some_and(|prev_id| {
                    ctrl.store.state.auto_pip
                        && ctrl
                            .store
                            .tab(prev_id)
                            .is_some_and(|t| !t.url.starts_with("rowser://"))
                });

            let existing = ctrl
                .live_tabs
                .get(tab_id)
                .map(|lt| (lt.browser_view.clone(), lt.browser.clone()));
            if terminals::is_web(&tab_url) { ctrl.terminals.viewed(tab_id); }
            ctrl.visible_tab_id = Some(tab_id.to_string());

            (
                prev,
                probe,
                existing.as_ref().map(|(bv, _)| bv.clone()),
                existing.and_then(|(_, b)| b),
                tab_url,
                tab_title,
                ctrl.content_panel.clone(),
                ctrl.window.clone(),
            )
        };

        if let Some((prev_id, prev_bv, prev_browser)) = prev_visible {
            let b_opt = prev_browser.or_else(|| prev_bv.browser());
            if prev_should_probe && let Some(b) = b_opt.as_ref() {
                // Keep prev_bv visible underneath target_bv for the ~1ms probe so Chromium
                // does not auto-pause muted <video> elements before MSG_PROBE_VIDEO runs;
                // handle_video_probe_result_on_ui hides it if no video is playing.
                send_renderer_signal(b, MSG_PROBE_VIDEO, Some(&prev_id));
            } else {
                prev_bv.set_visible(0);
                if let Some(b) = b_opt
                    && let Some(host) = b.host()
                {
                    host.was_hidden(1);
                }
            }
        }

        let (target_bv, need_layout) = if let Some(bv) = existing_bv {
            let mut needs = false;
            if let Some(panel) = &content_panel {
                let mut view = View::from(&bv);
                panel.reorder_child_view(Some(&mut view), -1);
                let ps = panel.size();
                let bs = bv.size();
                if ps.width > 0 && ps.height > 0 && (bs.width != ps.width || bs.height != ps.height)
                {
                    bv.set_bounds(Some(&Rect {
                        x: 0,
                        y: 0,
                        width: ps.width,
                        height: ps.height,
                    }));
                    needs = true;
                }
            }
            bv.set_visible(1);
            if let Some(b) = existing_browser.or_else(|| bv.browser())
                && let Some(host) = b.host()
            {
                host.was_hidden(0);
            }
            (bv, needs)
        } else {
            let Some(panel) = content_panel.clone() else {
                return;
            };
            let bv = Self::create_tab_browser_view(this, tab_id, &tab_url);
            {
                let mut ctrl = this.lock().expect("controller lock poisoned");
                let existing_b = bv.browser();
                ctrl.live_tabs.insert(
                    tab_id.to_string(),
                    LiveTab {
                        browser_view: bv.clone(),
                        browser: existing_b,
                        runtime: TabRuntimeInfo {
                            loaded: true,
                            is_loading: true,
                            can_go_back: false,
                            can_go_forward: false,
                        },
                    },
                );
            }
            let mut view = View::from(&bv);
            panel.add_child_view(Some(&mut view));
            bv.set_visible(1);
            (bv, true)
        };

        if need_layout && let Some(panel) = content_panel {
            panel.layout();
        }
        if focus {
            target_bv.request_focus();
        }
        if let Some(win) = window {
            let title = if tab_title.is_empty() || tab_url == NEWTAB_URL {
                "Rowser".to_string()
            } else if tab_title.ends_with("— Rowser") || tab_title == "Rowser" {
                tab_title
            } else {
                format!("{tab_title} — Rowser")
            };
            let t = CefString::from(title.as_str());
            win.set_title(Some(&t));
        }
    }

    fn create_tab_browser_view(
        this: &Arc<Mutex<Self>>,
        tab_id: &str,
        url: &str,
    ) -> BrowserView {
        let terminal = this.lock().unwrap().store.tab(tab_id).is_some_and(|t| t.terminal_cwd.is_some());
        let mut client = WebTabClient::new(this.clone(), tab_id.to_string(), terminal);
        let mut delegate = TabBrowserViewDelegate::new();
        let settings = BrowserSettings {
            background_color: CHROME_BG_COLOR,
            ..Default::default()
        };
        let cef_url = CefString::from(url);
        let bv = browser_view_create(
            Some(&mut client),
            Some(&cef_url),
            Some(&settings),
            None,
            None,
            Some(&mut delegate),
        )
        .expect("failed to create tab BrowserView");
        bv.set_background_color(CHROME_BG_COLOR);
        bv
    }

    fn destroy_live_tabs_on_ui(this: &Arc<Mutex<Self>>, tab_ids: &[String]) {
        if tab_ids.is_empty() {
            return;
        }
        let (content_panel, removed): (Option<Panel>, Vec<LiveTab>) = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            let mut out = Vec::with_capacity(tab_ids.len());
            for id in tab_ids {
                ctrl.terminals.sessions.remove(id);
                ctrl.terminals.launch_pi.remove(id);
                if ctrl.visible_tab_id.as_deref() == Some(id.as_str()) {
                    ctrl.visible_tab_id = None;
                }
                if let Some(lt) = ctrl.live_tabs.remove(id) {
                    out.push(lt);
                }
            }
            (ctrl.content_panel.clone(), out)
        };

        let mut deferred_views: Vec<(i32, BrowserView)> = Vec::new();
        let mut browsers_to_close: Vec<Browser> = Vec::new();

        for lt in removed {
            lt.browser_view.set_visible(0);
            if let Some(browser) = lt.browser.or_else(|| lt.browser_view.browser()) {
                if let Some(host) = browser.host() {
                    host.was_hidden(1);
                }
                // Keep BrowserView attached to content_panel until on_browser_before_close
                // fires; detaching or dropping it earlier invalidates CEF's internal
                // BrowserView WeakPtr while WebContents is still shutting down (SIGTRAP).
                deferred_views.push((browser.identifier(), lt.browser_view));
                browsers_to_close.push(browser);
            } else if let Some(panel) = &content_panel {
                let mut view = View::from(&lt.browser_view);
                panel.remove_child_view(Some(&mut view));
            }
        }
        if !deferred_views.is_empty() {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            for (bid, bv) in deferred_views {
                ctrl.closing_views.insert(bid, bv);
            }
        }
        for browser in browsers_to_close {
            if let Some(host) = browser.host() {
                host.close_browser(1);
            }
        }
        if let Some(panel) = content_panel {
            panel.layout();
        }
    }

    pub fn sync_ui_on_ui(this: &Arc<Mutex<Self>>, force: bool) {
        let Some((json, targets)) = ({
            let mut ctrl = this.lock().expect("controller lock poisoned");
            ctrl.collect_sync_targets_locked(force)
        }) else {
            return;
        };

        if targets.is_empty() {
            return;
        }

        let safe_json = json
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
        let script = format!("window.__rowserSync && window.__rowserSync({safe_json});");
        let js = CefString::from(script.as_str());
        let src = CefString::from("rowser://sync");

        for browser in targets {
            if let Some(frame) = browser.main_frame() {
                frame.execute_java_script(Some(&js), Some(&src), 0);
            }
        }
        if force {
            Self::sync_github_on_ui(this);
        }
    }

    pub fn sync_github_on_ui(this: &Arc<Mutex<Self>>) {
        let (snapshot_opt, targets) = {
            let ctrl = this.lock().expect("controller lock poisoned");
            if ctrl.is_closing {
                return;
            }
            let Some(poller) = ctrl.github.as_ref() else {
                return;
            };
            let snap = poller.snapshot();
            let mut browsers = Vec::new();
            for (tid, live) in &ctrl.live_tabs {
                let is_gh = tid == GITHUB_TAB_ID
                    || ctrl
                        .store
                        .tab(tid)
                        .is_some_and(|t| t.url.starts_with(GITHUB_URL));
                if is_gh && let Some(b) = &live.browser {
                    browsers.push(b.clone());
                }
            }
            (Some(snap), browsers)
        };

        let Some(snap) = snapshot_opt else {
            return;
        };
        if targets.is_empty() {
            return;
        }
        let Ok(json) = serde_json::to_string(&snap) else {
            return;
        };
        let safe_json = json
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
        let script = format!(
            "window.__rowserGithubSync && window.__rowserGithubSync({safe_json});"
        );
        let js = CefString::from(script.as_str());
        let src = CefString::from("rowser://github");

        for browser in targets {
            if let Some(frame) = browser.main_frame() {
                frame.execute_java_script(Some(&js), Some(&src), 0);
            }
        }
    }

    pub fn post_assistant_context_result(
        this: &Arc<Mutex<Self>>,
        turn_id_str: String,
        json: String,
    ) {
        let Ok(turn_id) = turn_id_str.parse::<u64>() else {
            return;
        };
        let mut task = AssistantContextResultTask::new(this.clone(), turn_id, json);
        post_task(ThreadId::UI, Some(&mut task));
    }

    pub fn post_assistant_exec_js_result(
        this: &Arc<Mutex<Self>>,
        action_id_str: String,
        json: String,
    ) {
        let Ok(action_id) = action_id_str.parse::<u64>() else {
            return;
        };
        let evt = match serde_json::from_str::<serde_json::Value>(&json) {
            Ok(v) => {
                let ok = v.get("ok").and_then(|b| b.as_bool()).unwrap_or(false);
                let output = if ok {
                    v.get("result")
                        .map(|r| {
                            r.as_str()
                                .map(str::to_string)
                                .unwrap_or_else(|| r.to_string())
                        })
                        .unwrap_or_else(|| "OK".to_string())
                } else {
                    v.get("error")
                        .and_then(|e| e.as_str())
                        .unwrap_or("Action failed")
                        .to_string()
                };
                AssistantEvent::ActionResult {
                    action_id,
                    ok,
                    output,
                }
            }
            Err(_) => AssistantEvent::ActionResult {
                action_id,
                ok: true,
                output: json,
            },
        };
        let mut task = AssistantEventTask::new(this.clone(), evt);
        post_task(ThreadId::UI, Some(&mut task));
    }

    fn emit_assistant_event_on_ui(this: &Arc<Mutex<Self>>, event: &AssistantEvent) {
        let browser = {
            let ctrl = this.lock().expect("controller lock poisoned");
            ctrl.assistant_browser.clone()
        };
        let Some(browser) = browser else { return };
        let Some(frame) = browser.main_frame() else {
            return;
        };
        let Ok(json) = serde_json::to_string(event) else {
            return;
        };
        let safe_json = json
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
        let script =
            format!("window.__rowserAssistantEvent && window.__rowserAssistantEvent({safe_json});");
        let js = CefString::from(script.as_str());
        let src = CefString::from("rowser://assistant");
        frame.execute_java_script(Some(&js), Some(&src), 0);
    }

    fn start_assistant_turn_on_ui(
        this: &Arc<Mutex<Self>>,
        prompt: String,
        include_dom: bool,
        include_screenshot: bool,
        auto_act: bool,
    ) {
        let (turn_id, active_browser, need_dom, need_shot, prev_run, shot_path) = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            let turn_id = ctrl.assistant.next_turn_id;
            ctrl.assistant.next_turn_id += 1;
            let active_id = ctrl.store.state.active_tab_id.clone();
            let active_url = active_id
                .as_deref()
                .and_then(|id| ctrl.store.tab(id))
                .map(|t| t.url.clone())
                .unwrap_or_default();
            let active_browser = active_id
                .as_deref()
                .and_then(|id| ctrl.live_tabs.get(id))
                .and_then(|live| live.browser.clone());

            let is_web_page =
                active_url.starts_with("http://") || active_url.starts_with("https://");
            let need_dom = include_dom && active_browser.is_some() && is_web_page;
            let need_shot = include_screenshot && active_browser.is_some() && is_web_page;
            let shot_path = ctrl
                .assistant
                .screenshot_dir
                .join(format!("turn-{turn_id}-{}.png", uuid::Uuid::new_v4().simple()));

            let prev = ctrl.assistant.active_run.take();
            if auto_act {
                ctrl.assistant.auto_act_turns.insert(turn_id);
            }
            ctrl.assistant.pending_turn = Some(PendingAssistantTurn {
                turn_id,
                prompt,
                include_dom: need_dom,
                include_screenshot: need_shot,
                auto_act,
                dom_json: None,
                dom_done: !need_dom,
                screenshot_path: None,
                screenshot_done: !need_shot,
                context_url: active_url.clone(),
            });
            (turn_id, active_browser, need_dom, need_shot, prev, shot_path)
        };

        if let Some(prev) = prev_run {
            prev.cancel();
        }

        if let Some(browser) = active_browser {
            if need_dom
                && let Some(frame) = browser.main_frame()
            {
                let msg_name = CefString::from(MSG_ASSISTANT_EXTRACT_CONTEXT);
                if let Some(mut msg) = process_message_create(Some(&msg_name)) {
                    if let Some(args) = msg.argument_list() {
                        let tid = CefString::from(turn_id.to_string().as_str());
                        args.set_string(0, Some(&tid));
                    }
                    frame.send_process_message(ProcessId::RENDERER, Some(&mut msg));
                }
            }
            if need_shot {
                let this_cb = this.clone();
                let cb = Box::new(move |data: Option<String>| {
                    let path = data
                        .and_then(|s| assistant::decode_base64(&s))
                        .and_then(|png| write_private_file(&shot_path, &png).ok().map(|_| shot_path));
                    let mut task = AssistantScreenshotResultTask::new(this_cb, turn_id, path);
                    post_task(ThreadId::UI, Some(&mut task));
                });
                if let Some(reg) = assistant::capture_viewport(&browser, cb) {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    ctrl.assistant.screenshot_regs.insert(turn_id, reg);
                } else {
                    Self::on_assistant_screenshot_ready_on_ui(this, turn_id, None);
                }
            }
            if need_dom || need_shot {
                // Safety timeout so a stalled renderer/DevTools call never wedges chat.
                let mut timeout_task = AssistantCaptureTimeoutTask::new(this.clone(), turn_id);
                post_delayed_task(ThreadId::UI, Some(&mut timeout_task), 2000);
            }
        }

        Self::maybe_launch_pending_assistant_turn_on_ui(this, turn_id);
    }

    fn on_assistant_capture_timeout_on_ui(this: &Arc<Mutex<Self>>, turn_id: u64) {
        let timed_out = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            if let Some(p) = ctrl.assistant.pending_turn.as_mut()
                && p.turn_id == turn_id
            {
                let changed = !p.dom_done || !p.screenshot_done;
                p.dom_done = true;
                p.screenshot_done = true;
                ctrl.assistant.screenshot_regs.remove(&turn_id);
                changed
            } else {
                false
            }
        };
        if timed_out {
            Self::maybe_launch_pending_assistant_turn_on_ui(this, turn_id);
        }
    }

    fn check_assistant_auth_status_on_ui(this: &Arc<Mutex<Self>>) {
        Self::refresh_assistant_providers_on_ui(this);
        let agy_ready = assistant::is_agy_available();
        let found = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let Some(mgr) = cookie_manager_get_global_manager(None) else {
            Self::emit_assistant_event_on_ui(
                this,
                &AssistantEvent::AuthStatus {
                    agy_ready,
                    google_signed_in: false,
                },
            );
            return;
        };
        let mut visitor = GoogleCookieVisitor::new(
            this.clone(),
            agy_ready,
            found.clone(),
            finished.clone(),
        );
        let url = CefString::from("https://accounts.google.com/");
        let ok = mgr.visit_url_cookies(Some(&url), 1, Some(&mut visitor));
        if ok == 0 {
            Self::emit_assistant_event_on_ui(
                this,
                &AssistantEvent::AuthStatus {
                    agy_ready,
                    google_signed_in: false,
                },
            );
            return;
        }
        // Fallback emit in case the URL has zero cookies (visit() is never called).
        let mut task = AssistantAuthFallbackTask::new(this.clone(), agy_ready, found, finished);
        post_delayed_task(ThreadId::UI, Some(&mut task), 600);
    }

    /// Checks every assistant engine off the UI thread and sends the list to the panel.
    fn refresh_assistant_providers_on_ui(this: &Arc<Mutex<Self>>) {
        let (active, models, keys) = {
            let ctrl = this.lock().expect("controller lock poisoned");
            (
                ctrl.store.state.assistant_provider.clone(),
                ctrl.store.state.assistant_models.clone(),
                ctrl.assistant.keys.clone(),
            )
        };
        let this_evt = this.clone();
        std::thread::spawn(move || {
            let model_for = |p: Provider| models.get(p.id()).cloned().unwrap_or_default();
            let providers = assistant_providers::provider_statuses(&model_for, &keys);
            let active = Provider::from_id(&active).unwrap_or(Provider::Gemini).id().to_string();
            let mut task =
                AssistantEventTask::new(this_evt, AssistantEvent::Providers { active, providers });
            post_task(ThreadId::UI, Some(&mut task));
        });
    }

    fn on_assistant_context_ready_on_ui(this: &Arc<Mutex<Self>>, turn_id: u64, json: String) {
        {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            if let Some(p) = ctrl.assistant.pending_turn.as_mut()
                && p.turn_id == turn_id
            {
                p.dom_json = Some(json);
                p.dom_done = true;
            }
        }
        Self::maybe_launch_pending_assistant_turn_on_ui(this, turn_id);
    }

    fn on_assistant_screenshot_ready_on_ui(
        this: &Arc<Mutex<Self>>,
        turn_id: u64,
        path: Option<std::path::PathBuf>,
    ) {
        {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            ctrl.assistant.screenshot_regs.remove(&turn_id);
            if let Some(p) = ctrl.assistant.pending_turn.as_mut()
                && p.turn_id == turn_id
            {
                p.screenshot_path = path;
                p.screenshot_done = true;
            }
        }
        Self::maybe_launch_pending_assistant_turn_on_ui(this, turn_id);
    }

    fn maybe_launch_pending_assistant_turn_on_ui(this: &Arc<Mutex<Self>>, turn_id: u64) {
        let ready = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            let is_ready = ctrl
                .assistant
                .pending_turn
                .as_ref()
                .is_some_and(|p| p.turn_id == turn_id && p.dom_done && p.screenshot_done);
            if !is_ready {
                return;
            }
            let pending = ctrl.assistant.pending_turn.take().unwrap();
            let conv_id = ctrl.assistant.conversation_id.clone();
            let action_id_start = ctrl.assistant.next_action_id;
            ctrl.assistant.next_action_id += 32;
            let provider =
                Provider::from_id(&ctrl.store.state.assistant_provider).unwrap_or(Provider::Gemini);
            let model = ctrl
                .store
                .state
                .assistant_models
                .get(provider.id())
                .cloned()
                .unwrap_or_else(|| provider.default_model().to_string());
            (pending, conv_id, action_id_start, provider, model)
        };

        let (pending, conv_id, action_id_start, provider, model) = ready;
        let has_shot = pending.screenshot_path.is_some();
        let _ = pending.auto_act;
        let _ = pending.include_dom;
        let _ = pending.include_screenshot;

        Self::emit_assistant_event_on_ui(
            this,
            &AssistantEvent::TurnStarted {
                turn_id: pending.turn_id,
                context_url: pending.context_url,
                has_screenshot: has_shot,
                screenshot_preview: None,
            },
        );

        let this_evt = this.clone();
        let on_event = move |evt| {
            let mut task = AssistantEventTask::new(this_evt.clone(), evt);
            post_task(ThreadId::UI, Some(&mut task));
        };
        let run = match provider {
            Provider::Gemini => {
                let full_prompt = assistant::build_prompt(
                    &pending.prompt,
                    pending.dom_json.as_deref(),
                    pending.screenshot_path.as_ref(),
                );
                let work_dir = {
                    let ctrl = this.lock().expect("controller lock poisoned");
                    ctrl.assistant.screenshot_dir.clone()
                };
                assistant::spawn_agy_turn(
                    pending.turn_id,
                    full_prompt,
                    conv_id,
                    action_id_start,
                    work_dir,
                    pending.screenshot_path,
                    on_event,
                )
            }
            Provider::Claude | Provider::Codex => {
                let shot = if pending.screenshot_path.is_some() {
                    assistant::ScreenshotRef::Attached
                } else {
                    assistant::ScreenshotRef::None
                };
                let mut prompt = assistant::system_instructions(provider.assistant_name());
                prompt.push_str(&assistant::build_user_message(
                    &pending.prompt,
                    pending.dom_json.as_deref(),
                    shot,
                ));
                let work_dir = {
                    let ctrl = this.lock().expect("controller lock poisoned");
                    ctrl.assistant.screenshot_dir.clone()
                };
                assistant_providers::spawn_cli_turn(
                    assistant_providers::CliTurn {
                        provider,
                        turn_id: pending.turn_id,
                        prompt,
                        conversation_id: conv_id,
                        model,
                        work_dir,
                        screenshot_path: pending.screenshot_path,
                        action_id_start,
                    },
                    on_event,
                )
            }
            Provider::Anthropic | Provider::OpenAi | Provider::OpenRouter => {
                let shot = if pending.screenshot_path.is_some() {
                    assistant::ScreenshotRef::Attached
                } else {
                    assistant::ScreenshotRef::None
                };
                let user_text =
                    assistant::build_user_message(&pending.prompt, pending.dom_json.as_deref(), shot);
                let (keys, history) = {
                    let mut ctrl = this.lock().expect("controller lock poisoned");
                    ctrl.assistant.history_pending_user = Some((pending.turn_id, user_text.clone()));
                    (ctrl.assistant.keys.clone(), ctrl.assistant.history.clone())
                };
                assistant_providers::spawn_api_turn(
                    assistant_providers::ApiTurn {
                        provider,
                        turn_id: pending.turn_id,
                        keys,
                        model,
                        system: assistant::system_instructions(provider.assistant_name()),
                        history,
                        user_text,
                        screenshot_path: pending.screenshot_path,
                        action_id_start,
                    },
                    on_event,
                )
            }
        };
        let mut ctrl = this.lock().expect("controller lock poisoned");
        ctrl.assistant.active_run = Some(run);
    }

    fn handle_assistant_event_on_ui(this: &Arc<Mutex<Self>>, event: AssistantEvent) {
        let mut actions_to_auto_run = Vec::new();
        match &event {
            AssistantEvent::ConversationId { conversation_id } => {
                let mut ctrl = this.lock().expect("controller lock poisoned");
                ctrl.assistant.conversation_id = Some(conversation_id.clone());
                return;
            }
            AssistantEvent::TurnDone {
                turn_id,
                actions,
                status,
                full_text,
            } => {
                let mut ctrl = this.lock().expect("controller lock poisoned");
                ctrl.assistant.active_run = None;
                if ctrl.assistant.auto_act_turns.remove(turn_id) {
                    // Never auto-execute arbitrary eval_js; keep it explicit click-to-run.
                    actions_to_auto_run = actions
                        .iter()
                        .filter(|a| a.kind != "eval_js")
                        .cloned()
                        .collect();
                }
                // API-key engines: remember the exchange for the next turn.
                if let Some((pending_turn, user_text)) = ctrl.assistant.history_pending_user.take()
                    && pending_turn == *turn_id
                    && status != "CANCELLED"
                    && !full_text.is_empty()
                {
                    let history = &mut ctrl.assistant.history;
                    history.push(ChatMessage { role: "user", text: user_text });
                    history.push(ChatMessage { role: "assistant", text: full_text.clone() });
                    let excess = history.len().saturating_sub(API_HISTORY_LIMIT);
                    history.drain(..excess);
                }
            }
            AssistantEvent::SignIn { state, url, .. } => {
                match state.as_str() {
                    // The CLI asked to open its sign-in page: show it in a Rowser tab.
                    "open_url" => {
                        if let Some(url) = url.as_ref().filter(|u| u.starts_with("https://")) {
                            Self::execute_command_on_ui(
                                this,
                                UiCommand::CreateTab {
                                    url: Some(url.clone()),
                                    folder_id: None,
                                    activate: Some(true),
                                },
                            );
                        }
                    }
                    "done" | "failed" => {
                        this.lock().expect("controller lock poisoned").assistant.login = None;
                        Self::refresh_assistant_providers_on_ui(this);
                    }
                    "key_saved" => Self::refresh_assistant_providers_on_ui(this),
                    _ => {}
                }
            }
            AssistantEvent::Error { .. } => {
                let mut ctrl = this.lock().expect("controller lock poisoned");
                ctrl.assistant.active_run = None;
                ctrl.assistant.history_pending_user = None;
            }
            _ => {}
        }

        Self::emit_assistant_event_on_ui(this, &event);
        for act in actions_to_auto_run {
            Self::execute_assistant_action_on_ui(this, act.action_id, &act.raw_json);
        }
    }

    fn execute_assistant_action_on_ui(
        this: &Arc<Mutex<Self>>,
        action_id: u64,
        action_json: &str,
    ) {
        let payload: ActionPayload = match serde_json::from_str(action_json) {
            Ok(p) => p,
            Err(err) => {
                Self::emit_assistant_event_on_ui(
                    this,
                    &AssistantEvent::ActionResult {
                        action_id,
                        ok: false,
                        output: format!("Invalid action JSON: {err}"),
                    },
                );
                return;
            }
        };

        match payload.action.as_str() {
            "navigate" => {
                let url = payload.url.unwrap_or_default();
                if !is_safe_assistant_web_url(&url) {
                    Self::emit_assistant_event_on_ui(
                        this,
                        &AssistantEvent::ActionResult {
                            action_id,
                            ok: false,
                            output: "Blocked: assistant navigation only allows http(s) URLs".to_string(),
                        },
                    );
                    return;
                }
                Self::execute_command_on_ui(
                    this,
                    UiCommand::Navigate {
                        tab_id: None,
                        input: url.clone(),
                    },
                );
                Self::emit_assistant_event_on_ui(
                    this,
                    &AssistantEvent::ActionResult {
                        action_id,
                        ok: true,
                        output: format!("Navigated to {url}"),
                    },
                );
            }
            "new_tab" => {
                let url = payload.url.unwrap_or_default();
                if !is_safe_assistant_web_url(&url) {
                    Self::emit_assistant_event_on_ui(
                        this,
                        &AssistantEvent::ActionResult {
                            action_id,
                            ok: false,
                            output: "Blocked: assistant new_tab only allows http(s) URLs".to_string(),
                        },
                    );
                    return;
                }
                Self::execute_command_on_ui(
                    this,
                    UiCommand::CreateTab {
                        url: Some(url.clone()),
                        folder_id: None,
                        activate: Some(true),
                    },
                );
                Self::emit_assistant_event_on_ui(
                    this,
                    &AssistantEvent::ActionResult {
                        action_id,
                        ok: true,
                        output: format!("Opened {url}"),
                    },
                );
            }
            "back" => {
                Self::execute_command_on_ui(this, UiCommand::GoBack);
                Self::emit_assistant_event_on_ui(
                    this,
                    &AssistantEvent::ActionResult {
                        action_id,
                        ok: true,
                        output: "Went back".to_string(),
                    },
                );
            }
            "forward" => {
                Self::execute_command_on_ui(this, UiCommand::GoForward);
                Self::emit_assistant_event_on_ui(
                    this,
                    &AssistantEvent::ActionResult {
                        action_id,
                        ok: true,
                        output: "Went forward".to_string(),
                    },
                );
            }
            "reload" => {
                Self::execute_command_on_ui(this, UiCommand::Reload);
                Self::emit_assistant_event_on_ui(
                    this,
                    &AssistantEvent::ActionResult {
                        action_id,
                        ok: true,
                        output: "Reloaded".to_string(),
                    },
                );
            }
            _ => {
                let Some(js_code) = assistant::build_action_js(&payload) else {
                    Self::emit_assistant_event_on_ui(
                        this,
                        &AssistantEvent::ActionResult {
                            action_id,
                            ok: false,
                            output: format!("Unsupported action: {}", payload.action),
                        },
                    );
                    return;
                };
                let active_browser = {
                    let ctrl = this.lock().expect("controller lock poisoned");
                    ctrl.store
                        .active_tab()
                        .filter(|t| {
                            t.terminal_cwd.is_none()
                                && (t.url.starts_with("http://") || t.url.starts_with("https://"))
                        })
                        .and_then(|t| ctrl.live_tabs.get(&t.id))
                        .and_then(|live| live.browser.clone())
                };
                let Some(frame) = active_browser.and_then(|b| b.main_frame()) else {
                    Self::emit_assistant_event_on_ui(
                        this,
                        &AssistantEvent::ActionResult {
                            action_id,
                            ok: false,
                            output: "Blocked: DOM/JS actions only run on http(s) web tabs".to_string(),
                        },
                    );
                    return;
                };
                let msg_name = CefString::from(MSG_ASSISTANT_EXEC_JS);
                if let Some(mut msg) = process_message_create(Some(&msg_name)) {
                    if let Some(args) = msg.argument_list() {
                        let aid = CefString::from(action_id.to_string().as_str());
                        let code = CefString::from(js_code.as_str());
                        args.set_string(0, Some(&aid));
                        args.set_string(1, Some(&code));
                    }
                    frame.send_process_message(ProcessId::RENDERER, Some(&mut msg));
                }
            }
        }
    }

    fn schedule_audio_tick(this: &Arc<Mutex<Self>>, delay_ms: i64) {
        let mut task = AudioTickTask::new(this.clone());
        post_delayed_task(ThreadId::UI, Some(&mut task), delay_ms);
    }

    /// Every few seconds, asks the PiP tab whether its video is playing; the answer
    /// (handle_video_probe_result_on_ui) takes or releases the display wake lock.
    fn tick_pip_wake_lock_on_ui(this: &Arc<Mutex<Self>>) {
        const PROBE_EVERY: std::time::Duration = std::time::Duration::from_secs(5);
        let probe = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            let Some(pip_tab) = ctrl.pip.as_ref().map(|p| p.tab_id.clone()) else {
                ctrl.pip_wake_lock.release();
                return;
            };
            if ctrl.last_pip_wake_probe.is_some_and(|t| t.elapsed() < PROBE_EVERY) {
                return;
            }
            ctrl.last_pip_wake_probe = Some(std::time::Instant::now());
            ctrl.live_tabs
                .get(&pip_tab)
                .and_then(|lt| lt.browser.clone())
                .map(|b| (b, pip_tab))
        };
        if let Some((browser, tab_id)) = probe {
            send_renderer_signal(&browser, MSG_PROBE_VIDEO, Some(&tab_id));
        }
    }

    fn tick_audio_visualizer_on_ui(this: &Arc<Mutex<Self>>) {
        Self::tick_pip_wake_lock_on_ui(this);
        let (audio, targets) = {
            let ctrl = this.lock().expect("controller lock poisoned");
            if ctrl.window.is_none() || ctrl.is_closing {
                return;
            }
            let mut list = Vec::with_capacity(2);
            if !ctrl.store.state.sidebar_collapsed
                && let Some(b) = &ctrl.sidebar_browser
            {
                list.push(b.clone());
            }
            if let Some(active_id) = &ctrl.store.state.active_tab_id
                && ctrl
                    .store
                    .tab(active_id)
                    .is_some_and(|t| t.url.starts_with(NEWTAB_URL))
                && let Some(live) = ctrl.live_tabs.get(active_id)
                && let Some(b) = &live.browser
            {
                list.push(b.clone());
            }
            (ctrl.audio.clone(), list)
        };

        let snap = audio.snapshot();
        let should_push = {
            let mut ctrl = this.lock().expect("controller lock poisoned");
            let meta_changed =
                ctrl.last_audio_meta.0 != snap.source || ctrl.last_audio_meta.1 != snap.track;
            let active_changed = ctrl.last_audio_active != snap.active;
            ctrl.last_audio_active = snap.active;
            if meta_changed {
                ctrl.last_audio_meta = (snap.source.clone(), snap.track.clone());
            }
            snap.active || active_changed || meta_changed
        };

        if should_push && !targets.is_empty() {
            let mut script = String::with_capacity(256);
            script.push_str("window.__rowserAudio&&window.__rowserAudio([");
            for (i, &b) in snap.bands.iter().enumerate() {
                if i > 0 {
                    script.push(',');
                }
                use std::fmt::Write;
                let _ = write!(&mut script, "{b}");
            }
            script.push_str("],[");
            for (i, &w) in snap.wave.iter().enumerate() {
                if i > 0 {
                    script.push(',');
                }
                use std::fmt::Write;
                let _ = write!(&mut script, "{w}");
            }
            script.push_str("],");
            script.push(if snap.active { '1' } else { '0' });
            script.push(',');
            let src_json = serde_json::to_string(&snap.source).unwrap_or_else(|_| "\"\"".to_string());
            let trk_json = serde_json::to_string(&snap.track).unwrap_or_else(|_| "\"\"".to_string());
            script.push_str(&src_json);
            script.push(',');
            script.push_str(&trk_json);
            script.push_str(");");

            let js = CefString::from(script.as_str());
            let origin = CefString::from("rowser://audio");
            for browser in targets {
                if let Some(frame) = browser.main_frame() {
                    frame.execute_java_script(Some(&js), Some(&origin), 0);
                }
            }
        }

        // 30 Hz smooth feed when audio is active; 150 ms zero-overhead idle check when silent.
        let next_ms = if snap.active { 33 } else { 150 };
        Self::schedule_audio_tick(this, next_ms);
    }
}

fn send_renderer_signal(browser: &Browser, msg_name: &str, arg0: Option<&str>) {
    send_renderer_request(browser, msg_name, arg0, None);
}

fn send_renderer_request(browser: &Browser, msg_name: &str, arg0: Option<&str>, payload: Option<&str>) {
    let Some(frame) = browser.main_frame() else {
        return;
    };
    let name = CefString::from(msg_name);
    let Some(mut msg) = process_message_create(Some(&name)) else {
        return;
    };
    if let Some(val) = arg0
        && let Some(args) = msg.argument_list()
    {
        let s = CefString::from(val);
        args.set_string(0, Some(&s));
        if let Some(data) = payload {
            args.set_string(1, Some(&CefString::from(data)));
        }
    }
    frame.send_process_message(ProcessId::RENDERER, Some(&mut msg));
}

fn extract_host_display(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.starts_with("rowser://") {
        return "DECK".to_string();
    }
    let after_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let host = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .strip_prefix("www.")
        .unwrap_or_else(|| after_scheme.split(['/', '?', '#']).next().unwrap_or(""));
    if host.is_empty() {
        "VIDEO".to_string()
    } else {
        host.to_uppercase()
    }
}

wrap_task! {
    struct DispatchCommandTask {
        controller: Arc<Mutex<BrowserController>>,
        cmd: Arc<Mutex<Option<UiCommand>>>,
    }

    impl Task {
        fn execute(&self) {
            let cmd = self.cmd.lock().expect("cmd lock poisoned").take();
            if let Some(cmd) = cmd {
                BrowserController::execute_command_on_ui(&self.controller, cmd);
            }
        }
    }
}

wrap_task! {
    struct SyncUiTask {
        controller: Arc<Mutex<BrowserController>>,
        scheduled: Arc<AtomicBool>,
        force: bool,
    }

    impl Task {
        fn execute(&self) {
            if !self.force {
                self.scheduled.store(false, Ordering::Release);
            }
            BrowserController::sync_ui_on_ui(&self.controller, self.force);
        }
    }
}

wrap_task! {
    struct AudioTickTask {
        controller: Arc<Mutex<BrowserController>>,
    }

    impl Task {
        fn execute(&self) {
            BrowserController::tick_audio_visualizer_on_ui(&self.controller);
        }
    }
}

wrap_task! {
    struct GithubSyncTask {
        controller: Arc<Mutex<BrowserController>>,
    }

    impl Task {
        fn execute(&self) {
            BrowserController::sync_github_on_ui(&self.controller);
            BrowserController::sync_ui_on_ui(&self.controller, false);
        }
    }
}

wrap_task! {
    struct FocusNewFolderTask {
        controller: Arc<Mutex<BrowserController>>,
    }

    impl Task {
        fn execute(&self) {
            BrowserController::focus_new_folder_on_ui(&self.controller);
        }
    }
}

wrap_task! {
    struct VideoProbeResultTask {
        controller: Arc<Mutex<BrowserController>>,
        tab_id: String,
        playing: bool,
    }

    impl Task {
        fn execute(&self) {
            BrowserController::handle_video_probe_result_on_ui(
                &self.controller,
                &self.tab_id,
                self.playing,
            );
        }
    }
}

wrap_task! {
    struct FinishClosingBrowserTask {
        controller: Arc<Mutex<BrowserController>>,
        browser_id: i32,
    }

    impl Task {
        fn execute(&self) {
            BrowserController::finish_closing_browser_on_ui(&self.controller, self.browser_id);
        }
    }
}

wrap_task! {
    struct AssistantContextResultTask {
        controller: Arc<Mutex<BrowserController>>,
        turn_id: u64,
        json: String,
    }

    impl Task {
        fn execute(&self) {
            BrowserController::on_assistant_context_ready_on_ui(
                &self.controller,
                self.turn_id,
                self.json.clone(),
            );
        }
    }
}

wrap_task! {
    struct AssistantScreenshotResultTask {
        controller: Arc<Mutex<BrowserController>>,
        turn_id: u64,
        path: Option<std::path::PathBuf>,
    }

    impl Task {
        fn execute(&self) {
            BrowserController::on_assistant_screenshot_ready_on_ui(
                &self.controller,
                self.turn_id,
                self.path.clone(),
            );
        }
    }
}

wrap_task! {
    struct AssistantEventTask {
        controller: Arc<Mutex<BrowserController>>,
        event: AssistantEvent,
    }

    impl Task {
        fn execute(&self) {
            BrowserController::handle_assistant_event_on_ui(&self.controller, self.event.clone());
        }
    }
}

wrap_task! {
    struct AssistantCaptureTimeoutTask {
        controller: Arc<Mutex<BrowserController>>,
        turn_id: u64,
    }

    impl Task {
        fn execute(&self) {
            BrowserController::on_assistant_capture_timeout_on_ui(&self.controller, self.turn_id);
        }
    }
}

wrap_task! {
    struct AssistantAuthFallbackTask {
        controller: Arc<Mutex<BrowserController>>,
        agy_ready: bool,
        found: Arc<AtomicBool>,
        finished: Arc<AtomicBool>,
    }

    impl Task {
        fn execute(&self) {
            if !self.finished.swap(true, Ordering::Relaxed) {
                BrowserController::emit_assistant_event_on_ui(
                    &self.controller,
                    &AssistantEvent::AuthStatus {
                        agy_ready: self.agy_ready,
                        google_signed_in: self.found.load(Ordering::Relaxed),
                    },
                );
            }
        }
    }
}

wrap_cookie_visitor! {
    struct GoogleCookieVisitor {
        controller: Arc<Mutex<BrowserController>>,
        agy_ready: bool,
        found: Arc<AtomicBool>,
        finished: Arc<AtomicBool>,
    }

    impl CookieVisitor {
        fn visit(
            &self,
            cookie: Option<&Cookie>,
            count: ::std::os::raw::c_int,
            total: ::std::os::raw::c_int,
            _delete_cookie: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            if let Some(c) = cookie {
                let name = c.name.to_string();
                if matches!(
                    name.as_str(),
                    "SID" | "SAPISID" | "__Secure-1PSID" | "__Secure-3PSID" | "LSID"
                ) {
                    self.found.store(true, Ordering::Relaxed);
                }
            }
            if count + 1 >= total && !self.finished.swap(true, Ordering::Relaxed) {
                let mut task = AssistantEventTask::new(
                    self.controller.clone(),
                    AssistantEvent::AuthStatus {
                        agy_ready: self.agy_ready,
                        google_signed_in: self.found.load(Ordering::Relaxed),
                    },
                );
                post_task(ThreadId::UI, Some(&mut task));
            }
            1
        }
    }
}

wrap_task! {
    struct OpenPopupUrlTask {
        url: String,
        title: String,
        width: i32,
        height: i32,
    }

    impl Task {
        fn execute(&self) {
            open_alloy_popup_url(&self.url, &self.title, self.width, self.height);
        }
    }
}

/// Queries CEF's localhost DevTools JSON endpoint for the tab's page target and returns a
/// URL for Chromium's bundled DevTools frontend attached to it.
fn resolve_devtools_inspector_url(port: u16, page_url: &str, page_title: &str) -> Option<String> {
    let body = fetch_devtools_target_list(port)?;
    let targets: Vec<serde_json::Value> = serde_json::from_str(&body).ok()?;
    devtools_frontend_url_for(port, &targets, page_url, page_title)
}

/// `GET /json/list` over HTTP/1.1. Chromium's DevTools server drops HTTP/1.0 requests
/// with an empty response, and it keeps HTTP/1.1 connections open despite
/// `Connection: close`, so read exactly `Content-Length` bytes instead of waiting for EOF.
fn fetch_devtools_target_list(port: u16) -> Option<String> {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let req = format!(
        "GET /json/list HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;

    let mut raw = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        if let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&raw[..header_end]).to_ascii_lowercase();
            let content_length = headers
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok());
            let body = &raw[header_end + 4..];
            if content_length.is_some_and(|len| body.len() >= len) {
                let len = content_length.unwrap_or(body.len());
                return Some(String::from_utf8_lossy(&body[..len]).into_owned());
            }
        }
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
        }
    }
    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    Some(String::from_utf8_lossy(&raw[header_end + 4..]).into_owned())
}

/// Picks the page target for `page_url` (preferring one whose title also matches, for
/// duplicate tabs) and builds a URL for the bundled frontend served by the same DevTools
/// server. The advertised `devtoolsFrontendUrl` points at a remote appspot frontend, which
/// needs network access and is rejected by Chromium's WebSocket origin check.
fn devtools_frontend_url_for(
    port: u16,
    targets: &[serde_json::Value],
    page_url: &str,
    page_title: &str,
) -> Option<String> {
    let field = |t: &serde_json::Value, key: &str| -> String {
        t.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string()
    };
    let pages: Vec<&serde_json::Value> = targets
        .iter()
        .filter(|t| field(t, "type") == "page" && !field(t, "url").starts_with("rowser://ui/"))
        .filter(|t| !field(t, "url").contains("/devtools/inspector.html"))
        .collect();
    let target = pages
        .iter()
        .find(|t| field(t, "url") == page_url && field(t, "title") == page_title)
        .or_else(|| pages.iter().find(|t| field(t, "url") == page_url))
        .or_else(|| pages.first())?;
    let id = field(target, "id");
    if id.is_empty() {
        return None;
    }
    Some(format!(
        "http://127.0.0.1:{port}/devtools/inspector.html?ws=127.0.0.1:{port}/devtools/page/{id}"
    ))
}

#[cfg(test)]
mod devtools_tests {
    use super::devtools_frontend_url_for;

    #[test]
    fn picks_matching_page_target_and_uses_bundled_frontend() {
        let targets: Vec<serde_json::Value> = serde_json::from_str(
            r#"[
              {"id": "UI", "type": "page", "url": "rowser://ui/sidebar.html", "title": "Rowser Sidebar"},
              {"id": "DT", "type": "page", "url": "http://127.0.0.1:9/devtools/inspector.html?ws=x", "title": "DevTools"},
              {"id": "A", "type": "page", "url": "https://example.com/", "title": "Example A",
               "devtoolsFrontendUrl": "https://chrome-devtools-frontend.appspot.com/serve_rev/@x/inspector.html?ws=127.0.0.1:9/devtools/page/A"},
              {"id": "B", "type": "page", "url": "https://example.com/", "title": "Example B"},
              {"id": "W", "type": "service_worker", "url": "https://example.com/sw.js", "title": ""}
            ]"#,
        )
        .unwrap();
        let url = |u: &str, t: &str| devtools_frontend_url_for(9, &targets, u, t);
        assert_eq!(
            url("https://example.com/", "Example B").as_deref(),
            Some("http://127.0.0.1:9/devtools/inspector.html?ws=127.0.0.1:9/devtools/page/B")
        );
        assert!(url("https://example.com/", "Other").unwrap().ends_with("/devtools/page/A"));
        // Unknown URL falls back to the first web page, never Rowser UI or DevTools itself.
        assert!(url("https://nowhere.test/", "").unwrap().ends_with("/devtools/page/A"));
        assert_eq!(devtools_frontend_url_for(9, &targets[..2], "x", ""), None);
    }
}

#[cfg(test)]
mod zoom_tests {
    use super::{ZOOM_PRESETS_PERCENT, step_zoom_level, zoom_level_to_percent, zoom_percent_to_level};

    #[test]
    fn zoom_presets_round_trip_cleanly() {
        for &pct in ZOOM_PRESETS_PERCENT {
            let level = zoom_percent_to_level(pct);
            assert_eq!(zoom_level_to_percent(level), pct);
        }
        assert_eq!(zoom_percent_to_level(100), 0.0);
        assert_eq!(zoom_level_to_percent(0.0), 100);
        assert_eq!(zoom_level_to_percent(f64::NAN), 100);
    }

    #[test]
    fn zoom_steps_follow_chromium_presets_and_clamp() {
        let mut level = 0.0;
        let mut seen_up = vec![zoom_level_to_percent(level)];
        for _ in 0..12 {
            level = step_zoom_level(level, 1);
            seen_up.push(zoom_level_to_percent(level));
        }
        assert_eq!(
            seen_up,
            vec![100, 110, 125, 150, 175, 200, 250, 300, 400, 500, 500, 500, 500]
        );

        assert_eq!(step_zoom_level(level, 0), 0.0);

        level = 0.0;
        let mut seen_down = vec![zoom_level_to_percent(level)];
        for _ in 0..10 {
            level = step_zoom_level(level, -1);
            seen_down.push(zoom_level_to_percent(level));
        }
        assert_eq!(
            seen_down,
            vec![100, 90, 80, 75, 67, 50, 33, 25, 25, 25, 25]
        );
    }

    #[test]
    fn assistant_and_external_url_guards_block_internal_and_unsafe_schemes() {
        use super::{is_safe_assistant_web_url, is_safe_external_open_url};

        assert!(is_safe_assistant_web_url("https://example.com/path"));
        assert!(is_safe_assistant_web_url("http://localhost:8080/"));
        assert!(!is_safe_assistant_web_url("rowser://settings"));
        assert!(!is_safe_assistant_web_url("rowser://github"));
        assert!(!is_safe_assistant_web_url("file:///etc/passwd"));
        assert!(!is_safe_assistant_web_url("chrome://settings"));
        assert!(!is_safe_assistant_web_url("javascript:alert(1)"));
        assert!(!is_safe_assistant_web_url("data:text/html,hi"));
        assert!(!is_safe_assistant_web_url("https://user@evil.example/"));

        assert!(is_safe_external_open_url("https://example.com"));
        assert!(is_safe_external_open_url("file:///Users/alice/report.html"));
        assert!(is_safe_external_open_url("file:///Users/alice/doc.pdf"));
        assert!(!is_safe_external_open_url("file:///Users/alice/.ssh/id_ed25519"));
        assert!(!is_safe_external_open_url("rowser://settings"));
        assert!(!is_safe_external_open_url("javascript:alert(1)"));
    }
}
