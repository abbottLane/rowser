//! Data model, state management, and persistence for Rowser's workspace.

pub mod persistence;
pub mod store;

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[allow(unused_imports)]
pub use persistence::WorkspacePersistence;
#[allow(unused_imports)]
pub use store::{CloseTabResult, WorkspaceStore, normalize_url_input};

/// Internal URL for a fresh Rowser new-tab page.
pub const NEWTAB_URL: &str = "rowser://newtab";
pub const TERMINAL_URL: &str = "rowser://terminal/";
/// Internal URL for the Rowser Settings deck.
pub const SETTINGS_URL: &str = "rowser://settings";
/// Internal URL for the Rowser Downloads manager.
pub const DOWNLOADS_URL: &str = "rowser://downloads";
/// Internal URL for the permanent GitHub Pull Requests deck.
pub const GITHUB_URL: &str = "rowser://github";
/// Stable tab ID for the permanent built-in GitHub PRs tab.
pub const GITHUB_TAB_ID: &str = "tab-github-permanent";
/// Default width of the left tab/folder sidebar in logical pixels.
pub const DEFAULT_SIDEBAR_WIDTH: i32 = 286;
/// Minimum allowed width of the left sidebar in logical pixels.
pub const MIN_SIDEBAR_WIDTH: i32 = 220;
/// Maximum allowed width of the left sidebar in logical pixels.
pub const MAX_SIDEBAR_WIDTH: i32 = 480;
/// Current persisted workspace JSON schema version.
pub const SCHEMA_VERSION: u32 = 1;
/// Default accent color assigned to new folders.
pub const DEFAULT_FOLDER_COLOR: &str = "#00f0ff";
/// Default search engine URL template (with `{}` placeholder for percent-encoded query).
pub const DEFAULT_SEARCH_ENGINE_TEMPLATE: &str = "https://duckduckgo.com/?q={}";
/// Default Cyberpunk Winamp skin cartridge ID.
pub const DEFAULT_SKIN: &str = "neon-deck";
/// Supported built-in skin cartridge IDs.
pub const SUPPORTED_SKINS: &[&str] = &[
    "neon-deck",
    "winamp-2099",
    "arasaka-gold",
    "ghost-shell",
    "frosted-glass",
];
/// Default Window-in-Window docking corner.
pub const DEFAULT_PIP_CORNER: &str = "bottom-right";
/// Supported Window-in-Window corners.
pub const SUPPORTED_PIP_CORNERS: &[&str] =
    &["bottom-right", "bottom-left", "top-left", "top-right"];
/// Default Window-in-Window size preset.
pub const DEFAULT_PIP_SIZE: &str = "md";
/// Supported Window-in-Window size presets.
pub const SUPPORTED_PIP_SIZES: &[&str] = &["sm", "md", "lg"];

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

fn default_sidebar_width() -> i32 {
    DEFAULT_SIDEBAR_WIDTH
}

fn default_folder_color() -> String {
    DEFAULT_FOLDER_COLOR.to_string()
}

fn default_search_engine_template() -> String {
    DEFAULT_SEARCH_ENGINE_TEMPLATE.to_string()
}

fn default_skin() -> String {
    DEFAULT_SKIN.to_string()
}

fn default_auto_pip() -> bool {
    true
}

fn default_agent_auto_connect() -> bool {
    true
}

fn default_pip_corner() -> String {
    DEFAULT_PIP_CORNER.to_string()
}

fn default_pip_size() -> String {
    DEFAULT_PIP_SIZE.to_string()
}

fn default_zoom_percent() -> u32 {
    100
}

/// A persistent folder in the left sidebar capable of holding tabs and nested subfolders.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Folder {
    pub id: String,
    pub name: String,
    #[serde(default = "default_folder_color")]
    pub color: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub collapsed: bool,
    #[serde(default)]
    pub order: usize,
}

/// A browser tab persisted as part of the workspace.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Tab {
    pub id: String,
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub favicon_url: Option<String>,
    #[serde(default)]
    pub folder_id: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub order: usize,
    /// User-chosen sidebar display name; `None` shows the live page title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_title: Option<String>,
    /// Permanent built-in app tab (cannot be closed, unpinned, or moved into folders).
    #[serde(default, skip_serializing_if = "is_false")]
    pub permanent: bool,
    /// Only built-in or explicitly created terminals have this marker. A URL cannot create a shell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_cwd: Option<String>,
    /// Optional user/agent annotation attached to the tab. Persists with the workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl Tab {
    /// The name shown in Rowser's UI: the user's custom name if set, else the page title.
    pub fn display_title(&self) -> &str {
        self.custom_title.as_deref().unwrap_or(&self.title)
    }

    /// Returns `true` for built-in permanent tabs (such as the GitHub PRs deck).
    pub fn is_permanent(&self) -> bool {
        self.permanent
            || self.id == GITHUB_TAB_ID
            || self.url.trim().to_ascii_lowercase().starts_with(GITHUB_URL)
    }
}

/// A named, restorable copy of the folder + web-tab layout. Terminal and
/// permanent tabs are never captured; restoring re-opens the saved web tabs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceLayout {
    pub name: String,
    pub created_at: u64,
    pub folders: Vec<Folder>,
    pub tabs: Vec<Tab>,
}

/// Persisted workspace state written to `workspace.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceState {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub folders: Vec<Folder>,
    pub tabs: Vec<Tab>,
    #[serde(default)]
    pub active_tab_id: Option<String>,
    #[serde(default)]
    pub sidebar_collapsed: bool,
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: i32,
    #[serde(default = "default_search_engine_template")]
    pub search_engine_template: String,
    #[serde(default = "default_skin")]
    pub skin: String,
    #[serde(default = "default_auto_pip")]
    pub auto_pip: bool,
    #[serde(default = "default_pip_corner")]
    pub pip_corner: String,
    #[serde(default = "default_pip_size")]
    pub pip_size: String,
    /// Automatically enable browser sharing and link local Herdr workspaces when a terminal or agent opens.
    #[serde(default = "default_agent_auto_connect")]
    pub agent_auto_connect: bool,
    /// Skip per-action "Allow once" confirmation banners for embedded terminal/Herdr agents.
    #[serde(default)]
    pub agent_auto_approve: bool,
    /// Named, restorable folder + web-tab layouts saved by the user or an agent.
    #[serde(default)]
    pub layouts: Vec<WorkspaceLayout>,
    /// Optional custom download directory override (`None` = OS default Downloads folder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_dir: Option<String>,
    /// Show the native Save As dialog before downloading instead of saving straight to Downloads.
    #[serde(default)]
    pub ask_before_download: bool,
}

impl Default for WorkspaceState {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            folders: Vec::new(),
            tabs: Vec::new(),
            active_tab_id: None,
            sidebar_collapsed: false,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            search_engine_template: DEFAULT_SEARCH_ENGINE_TEMPLATE.to_string(),
            skin: DEFAULT_SKIN.to_string(),
            auto_pip: true,
            pip_corner: DEFAULT_PIP_CORNER.to_string(),
            pip_size: DEFAULT_PIP_SIZE.to_string(),
            agent_auto_connect: true,
            agent_auto_approve: false,
            layouts: Vec::new(),
            download_dir: None,
            ask_before_download: false,
        }
    }
}

/// Ephemeral Window-in-Window (PiP Mini Deck) state synced to the UI chrome.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PipState {
    pub tab_id: Option<String>,
    pub title: String,
    pub host: String,
    pub muted: bool,
    pub video_focus: bool,
    pub corner: String,
    pub size: String,
    #[serde(default)]
    pub detached: bool,
}

/// Ephemeral per-tab browser runtime state (never persisted to disk).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TabRuntimeInfo {
    pub loaded: bool,
    pub is_loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub agent_connected: bool,
}

/// A screen or window offered in the screen-share picker.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShareSource {
    /// Chromium desktop media id, e.g. `screen:1:0` or `window:4242:0`.
    pub id: String,
    pub label: String,
    /// `screen`, `browser` (Rowser's own window) or `window`.
    pub kind: String,
}

/// A camera/microphone request waiting for the user's answer in the toolbar.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PermissionPrompt {
    pub id: u64,
    pub tab_id: String,
    /// Requesting origin, e.g. `https://meet.google.com`.
    pub origin: String,
    pub camera: bool,
    pub microphone: bool,
    /// Screen sharing (getDisplayMedia); shares the entire main screen if allowed.
    #[serde(default)]
    pub screen: bool,
    /// Screens/windows to choose from (screen-share picker); empty for other prompts.
    #[serde(default)]
    pub sources: Vec<ShareSource>,
}

/// Complete state payload synced to the UI shell via `window.__rowserSync`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceSnapshot {
    pub folders: Vec<Folder>,
    pub tabs: Vec<Tab>,
    pub runtime: HashMap<String, TabRuntimeInfo>,
    pub active_tab_id: Option<String>,
    pub sidebar_collapsed: bool,
    pub sidebar_width: i32,
    pub can_reopen_closed: bool,
    pub save_status: String,
    pub skin: String,
    pub search_engine_template: String,
    pub auto_pip: bool,
    #[serde(default = "default_agent_auto_connect")]
    pub agent_auto_connect: bool,
    #[serde(default)]
    pub agent_auto_approve: bool,
    pub pip: PipState,
    /// Pending camera/microphone request for the active tab, if any.
    #[serde(default)]
    pub permission_prompt: Option<PermissionPrompt>,
    /// Compact live GitHub PR counts for the permanent sidebar tab badge.
    #[serde(default)]
    pub github: crate::github::GithubSummary,
    /// Current zoom percentage of the active tab (`100` = default zoom).
    #[serde(default = "default_zoom_percent")]
    pub active_zoom_percent: u32,
    /// Live & recent file downloads summary for toolbar progress, flyout, and `rowser://downloads`.
    #[serde(default)]
    pub downloads: crate::downloads::DownloadsSummary,
}

/// Commands dispatched from the chrome UI webview to the Rust browser controller.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiCommand {
    RequestState,
    CreateTerminal {
        folder_id: Option<String>,
        #[serde(default)]
        agent: Option<crate::terminal::Agent>,
    },
    CreateTab {
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        folder_id: Option<String>,
        #[serde(default)]
        activate: Option<bool>,
    },
    ActivateTab {
        tab_id: String,
    },
    CloseTab {
        tab_id: String,
    },
    DuplicateTab {
        tab_id: String,
    },
    /// Sets a tab's display name; a blank `name` restores the page title.
    RenameTab {
        tab_id: String,
        #[serde(default)]
        name: String,
    },
    ReopenClosedTab,
    PinTab {
        tab_id: String,
        pinned: bool,
    },
    MoveTab {
        tab_id: String,
        #[serde(default)]
        folder_id: Option<String>,
        #[serde(default)]
        target_index: Option<usize>,
    },
    Navigate {
        #[serde(default)]
        tab_id: Option<String>,
        input: String,
    },
    GoBack,
    GoForward,
    Reload,
    StopLoading,
    CreateFolder {
        name: String,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        parent_id: Option<String>,
    },
    RenameFolder {
        folder_id: String,
        name: String,
    },
    SetFolderColor {
        folder_id: String,
        color: String,
    },
    ToggleFolderCollapsed {
        folder_id: String,
    },
    MoveFolder {
        folder_id: String,
        #[serde(default)]
        parent_id: Option<String>,
        #[serde(default)]
        target_index: Option<usize>,
    },
    DeleteFolder {
        folder_id: String,
        #[serde(default)]
        close_tabs: bool,
    },
    ToggleSidebar,
    SetSidebarWidth {
        width: i32,
    },
    /// Answers the toolbar's camera/microphone prompt `id`.
    ResolvePermission {
        id: u64,
        allow: bool,
        /// Screen-share picker choice (a `ShareSource::id`).
        #[serde(default)]
        source_id: Option<String>,
    },
    /// Opens DevTools for `tab_id`, or the active tab when omitted.
    OpenDevtools {
        #[serde(default)]
        tab_id: Option<String>,
    },
    FocusOmnibox,
    SetSkin {
        skin: String,
    },
    SuspendTab {
        tab_id: String,
    },
    SuspendInactiveTabs,
    ToggleAutoPip,
    ToggleAgentAutoConnect,
    ToggleAgentAutoApprove,
    EnterPip {
        #[serde(default)]
        tab_id: Option<String>,
    },
    ExitPip {
        #[serde(default)]
        activate: bool,
    },
    TogglePipMute,
    TogglePipPlayPause,
    TogglePipVideoFocus,
    SetPipCorner {
        corner: String,
    },
    SetPipSize {
        size: String,
    },
    PipDragStart,
    PipDragMove {
        dx: i32,
        dy: i32,
    },
    PopoutPip,
    OpenSettings,
    OpenGithub,
    OpenTerminal,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    GithubRefresh,
    SetSearchEngine {
        template: String,
    },
    ToggleDownloadsPopup,
    CloseDownloadsPopup,
    OpenDownloads,
    OpenDownloadsFolder,
    RevealDownload {
        id: String,
    },
    OpenDownload {
        id: String,
    },
    PauseDownload {
        id: String,
    },
    ResumeDownload {
        id: String,
    },
    CancelDownload {
        id: String,
    },
    RetryDownload {
        id: String,
    },
    RemoveDownload {
        id: String,
    },
    ClearDownloads,
    SetDownloadDir {
        #[serde(default)]
        path: String,
    },
    ToggleAskBeforeDownload,
}
