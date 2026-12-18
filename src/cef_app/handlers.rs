use cef::*;
use std::sync::{Arc, Mutex};

use super::bridge::MSG_PAGE_CONTEXT_RESULT;
use super::controller::BrowserController;
use super::display_share::MSG_PICK_DISPLAY_SOURCE;
use super::permissions::{MediaKinds, PermissionReply};
use super::pip::MSG_VIDEO_PROBE_RESULT;
use crate::model::UiCommand;

pub const PROCESS_MSG_CMD: &str = "rowser_cmd";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromeRole {
    Sidebar,
    Toolbar,
    PipBar,
    DownloadsPopup,
}

fn is_safe_http_url(url: &str) -> bool {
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

fn is_blank_popup(url: &str) -> bool {
    let url = url.trim();
    url.is_empty() || url.eq_ignore_ascii_case("about:blank")
}

fn is_safe_popup_url_from_web(url: &str) -> bool {
    is_blank_popup(url) || is_safe_http_url(url.trim())
}

fn is_secure_display_origin(origin: &str) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    if lower.starts_with("https://") {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("http://") {
        let host = rest.split('/').next().unwrap_or("");
        return host == "localhost"
            || host.starts_with("localhost:")
            || host == "127.0.0.1"
            || host.starts_with("127.0.0.1:")
            || host == "[::1]"
            || host.starts_with("[::1]:");
    }
    false
}

fn expected_chrome_url(role: ChromeRole) -> &'static str {
    match role {
        ChromeRole::Sidebar => super::controller::SIDEBAR_URL,
        ChromeRole::Toolbar => super::controller::TOOLBAR_URL,
        ChromeRole::PipBar => super::pip::PIP_BAR_URL,
        ChromeRole::DownloadsPopup => super::controller::DOWNLOADS_POPUP_URL,
    }
}

fn command_allowed_for_chrome(role: ChromeRole, frame_url: &str, cmd: &UiCommand) -> bool {
    if !frame_url.eq_ignore_ascii_case(expected_chrome_url(role)) {
        return false;
    }
    match role {
        ChromeRole::Toolbar => matches!(
            cmd,
            UiCommand::RequestState
                | UiCommand::ToggleSidebar
                | UiCommand::GoBack
                | UiCommand::GoForward
                | UiCommand::Reload
                | UiCommand::StopLoading
                | UiCommand::EnterPip { .. }
                | UiCommand::ExitPip { .. }
                | UiCommand::OpenSettings
                | UiCommand::CreateTab { .. }
                | UiCommand::OpenDevtools { .. }
                | UiCommand::ZoomIn
                | UiCommand::ZoomOut
                | UiCommand::ZoomReset
                | UiCommand::ResolvePermission { .. }
                | UiCommand::Navigate { .. }
                | UiCommand::ToggleDownloadsPopup
                | UiCommand::CloseDownloadsPopup
                | UiCommand::OpenDownloads
                | UiCommand::OpenDownloadsFolder
        ),
        ChromeRole::Sidebar => matches!(
            cmd,
            UiCommand::RequestState
                | UiCommand::OpenSettings
                | UiCommand::OpenDownloads
                | UiCommand::OpenGithub
                | UiCommand::OpenTerminal
                | UiCommand::SuspendInactiveTabs
                | UiCommand::CreateTerminal { .. }
                | UiCommand::CreateTab { .. }
                | UiCommand::ReopenClosedTab
                | UiCommand::ToggleSidebar
                | UiCommand::SetSidebarWidth { .. }
                | UiCommand::CloseTab { .. }
                | UiCommand::ActivateTab { .. }
                | UiCommand::ToggleFolderCollapsed { .. }
                | UiCommand::CreateFolder { .. }
                | UiCommand::RenameFolder { .. }
                | UiCommand::SetFolderColor { .. }
                | UiCommand::MoveFolder { .. }
                | UiCommand::DeleteFolder { .. }
                | UiCommand::RenameTab { .. }
                | UiCommand::PinTab { .. }
                | UiCommand::MoveTab { .. }
                | UiCommand::DuplicateTab { .. }
                | UiCommand::SuspendTab { .. }
                | UiCommand::EnterPip { .. }
                | UiCommand::ExitPip { .. }
                | UiCommand::OpenDevtools { .. }
                | UiCommand::GithubRefresh
        ),
        ChromeRole::PipBar => matches!(
            cmd,
            UiCommand::RequestState
                | UiCommand::PipDragStart
                | UiCommand::PipDragMove { .. }
                | UiCommand::ExitPip { .. }
                | UiCommand::TogglePipPlayPause
                | UiCommand::TogglePipMute
                | UiCommand::TogglePipVideoFocus
                | UiCommand::SetPipSize { .. }
                | UiCommand::SetPipCorner { .. }
                | UiCommand::PopoutPip
        ),
        ChromeRole::DownloadsPopup => matches!(
            cmd,
            UiCommand::RequestState
                | UiCommand::CloseDownloadsPopup
                | UiCommand::OpenDownloads
                | UiCommand::OpenDownloadsFolder
                | UiCommand::RevealDownload { .. }
                | UiCommand::OpenDownload { .. }
                | UiCommand::PauseDownload { .. }
                | UiCommand::ResumeDownload { .. }
                | UiCommand::CancelDownload { .. }
                | UiCommand::RetryDownload { .. }
                | UiCommand::RemoveDownload { .. }
                | UiCommand::ClearDownloads
        ),
    }
}

fn command_allowed_for_rowser_tab(frame_url: &str, cmd: &UiCommand) -> bool {
    let base = frame_url
        .split(['?', '#'])
        .next()
        .unwrap_or(frame_url)
        .trim_end_matches('/')
        .to_ascii_lowercase();
    match base.as_str() {
        "rowser://settings" | "rowser://ui/settings.html" => matches!(
            cmd,
            UiCommand::RequestState
                | UiCommand::SetSkin { .. }
                | UiCommand::SetSidebarWidth { .. }
                | UiCommand::ToggleSidebar
                | UiCommand::ToggleAutoPip
                | UiCommand::ToggleAgentAutoApprove
                | UiCommand::SetPipCorner { .. }
                | UiCommand::SetPipSize { .. }
                | UiCommand::SetSearchEngine { .. }
                | UiCommand::SuspendInactiveTabs
                | UiCommand::SetDownloadDir { .. }
                | UiCommand::ToggleAskBeforeDownload
                | UiCommand::OpenDownloadsFolder
                | UiCommand::OpenDownloads
        ),
        "rowser://downloads" | "rowser://ui/downloads.html" => matches!(
            cmd,
            UiCommand::RequestState
                | UiCommand::OpenDownloadsFolder
                | UiCommand::RevealDownload { .. }
                | UiCommand::OpenDownload { .. }
                | UiCommand::PauseDownload { .. }
                | UiCommand::ResumeDownload { .. }
                | UiCommand::CancelDownload { .. }
                | UiCommand::RetryDownload { .. }
                | UiCommand::RemoveDownload { .. }
                | UiCommand::ClearDownloads
                | UiCommand::OpenSettings
        ),
        "rowser://github" | "rowser://ui/github.html" => match cmd {
            UiCommand::RequestState | UiCommand::GithubRefresh => true,
            UiCommand::CreateTab { url, .. } => url.as_deref().is_some_and(is_safe_http_url),
            _ => false,
        },
        "rowser://newtab" | "rowser://ui/newtab.html" => matches!(
            cmd,
            UiCommand::RequestState
                | UiCommand::Navigate { .. }
                | UiCommand::ActivateTab { .. }
                | UiCommand::CreateTab { .. }
                | UiCommand::CreateFolder { .. }
                | UiCommand::OpenSettings
        ),
        _ => false,
    }
}

fn parse_cmd_from_process_message(message: Option<&mut ProcessMessage>) -> Option<UiCommand> {
    let msg = message?;
    let name = CefString::from(&msg.name()).to_string();
    if name != PROCESS_MSG_CMD {
        return None;
    }
    let args = msg.argument_list()?;
    if args.size() == 0 {
        return None;
    }
    let payload = CefString::from(&args.string(0)).to_string();
    match serde_json::from_str::<UiCommand>(&payload) {
        Ok(cmd) => Some(cmd),
        Err(err) => {
            eprintln!("[rowser] failed to parse UiCommand JSON: {err} (payload: {payload})");
            None
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ShortcutAction {
    Command(UiCommand),
    NewTab,
    CloseActiveTab,
    PreviousTab,
    FocusNewFolder,
    TogglePip,
    CycleTab { forward: bool },
}

fn match_global_shortcut(ev: &KeyEvent, terminal_limited: bool) -> Option<ShortcutAction> {
    if ev.type_ != KeyEventType::RAWKEYDOWN {
        return None;
    }

    #[cfg(target_os = "macos")]
    let ctrl = (ev.modifiers & sys::cef_event_flags_t::EVENTFLAG_COMMAND_DOWN.0) != 0;
    #[cfg(not(target_os = "macos"))]
    let ctrl = (ev.modifiers & sys::cef_event_flags_t::EVENTFLAG_CONTROL_DOWN.0) != 0;
    let shift = (ev.modifiers & sys::cef_event_flags_t::EVENTFLAG_SHIFT_DOWN.0) != 0;
    let alt = (ev.modifiers & sys::cef_event_flags_t::EVENTFLAG_ALT_DOWN.0) != 0;
    let key = ev.windows_key_code;

    // Key codes (Chromium VKEY_* / Windows VK_*)
    const VK_TAB: i32 = 0x09;
    const VK_LEFT: i32 = 0x25;
    const VK_RIGHT: i32 = 0x27;
    const VK_0: i32 = 0x30;
    const VK_1: i32 = 0x31;
    const VK_2: i32 = 0x32;
    const VK_B: i32 = 0x42;
    const VK_F: i32 = 0x46;
    const VK_I: i32 = 0x49;
    const VK_J: i32 = 0x4A;
    const VK_L: i32 = 0x4C;
    const VK_P: i32 = 0x50;
    const VK_R: i32 = 0x52;
    const VK_T: i32 = 0x54;
    const VK_W: i32 = 0x57;
    const VK_NUMPAD0: i32 = 0x60;
    const VK_ADD: i32 = 0x6B;
    const VK_SUBTRACT: i32 = 0x6D;
    const VK_F5: i32 = 0x74;
    const VK_F12: i32 = 0x7B;
    const VK_OEM_PLUS: i32 = 0xBB;
    const VK_OEM_COMMA: i32 = 0xBC;
    const VK_OEM_MINUS: i32 = 0xBD;

    // Always active, including inside Linux terminal tabs (no shell conflict).
    if ctrl && !alt && !shift && key == VK_1 {
        return Some(ShortcutAction::Command(UiCommand::OpenGithub));
    }
    if ctrl && !alt && !shift && key == VK_2 {
        return Some(ShortcutAction::Command(UiCommand::OpenTerminal));
    }
    if ctrl && !alt && (key == VK_OEM_PLUS || key == VK_ADD) {
        return Some(ShortcutAction::Command(UiCommand::ZoomIn));
    }
    if ctrl && !alt && !shift && (key == VK_OEM_MINUS || key == VK_SUBTRACT) {
        return Some(ShortcutAction::Command(UiCommand::ZoomOut));
    }
    if ctrl && !alt && !shift && (key == VK_0 || key == VK_NUMPAD0) {
        return Some(ShortcutAction::Command(UiCommand::ZoomReset));
    }

    // Reserve the tab switcher even when the PTY has focus (overrides shell Ctrl+B).
    if ctrl && !alt && !shift && key == VK_B {
        return Some(ShortcutAction::PreviousTab);
    }

    if terminal_limited {
        return None;
    }

    if ctrl && !alt && !shift && key == VK_OEM_COMMA {
        return Some(ShortcutAction::Command(UiCommand::OpenSettings));
    }
    if ctrl && !alt && !shift && key == VK_J {
        return Some(ShortcutAction::Command(UiCommand::OpenDownloads));
    }
    if ctrl && !alt && !shift && key == VK_T {
        return Some(ShortcutAction::NewTab);
    }
    if ctrl && !alt && shift && key == VK_T {
        return Some(ShortcutAction::Command(UiCommand::ReopenClosedTab));
    }
    if ctrl && !alt && !shift && key == VK_W {
        return Some(ShortcutAction::CloseActiveTab);
    }
    if ctrl && !alt && !shift && key == VK_L {
        return Some(ShortcutAction::Command(UiCommand::FocusOmnibox));
    }
    if ctrl && !alt && shift && key == VK_B {
        return Some(ShortcutAction::Command(UiCommand::ToggleSidebar));
    }
    if ctrl && !alt && shift && key == VK_F {
        return Some(ShortcutAction::FocusNewFolder);
    }
    if ctrl && !alt && shift && key == VK_P {
        return Some(ShortcutAction::TogglePip);
    }
    if (ctrl && !alt && !shift && key == VK_R) || (!ctrl && !alt && !shift && key == VK_F5) {
        return Some(ShortcutAction::Command(UiCommand::Reload));
    }
    if (!ctrl && !alt && !shift && key == VK_F12) || (ctrl && !alt && shift && key == VK_I) {
        return Some(ShortcutAction::Command(UiCommand::OpenDevtools { tab_id: None }));
    }
    if !ctrl && alt && !shift && key == VK_LEFT {
        return Some(ShortcutAction::Command(UiCommand::GoBack));
    }
    if !ctrl && alt && !shift && key == VK_RIGHT {
        return Some(ShortcutAction::Command(UiCommand::GoForward));
    }
    if ctrl && !alt && key == VK_TAB {
        return Some(ShortcutAction::CycleTab { forward: !shift });
    }

    None
}

fn handle_global_shortcut(
    controller: &Arc<Mutex<BrowserController>>,
    event: Option<&KeyEvent>,
    terminal_limited: bool,
) -> bool {
    let Some(ev) = event else {
        return false;
    };
    let Some(action) = match_global_shortcut(ev, terminal_limited) else {
        return false;
    };
    match action {
        ShortcutAction::Command(cmd) => BrowserController::post_command(controller, cmd),
        ShortcutAction::NewTab => BrowserController::post_shortcut_new_tab(controller),
        ShortcutAction::CloseActiveTab => BrowserController::post_shortcut_close_active_tab(controller),
        ShortcutAction::PreviousTab => BrowserController::post_previous_tab(controller),
        ShortcutAction::FocusNewFolder => BrowserController::post_focus_new_folder(controller),
        ShortcutAction::TogglePip => BrowserController::post_shortcut_toggle_pip(controller),
        ShortcutAction::CycleTab { forward } => BrowserController::post_cycle_tab(controller, forward),
    }
    true
}

fn extract_first_favicon(icon_urls: Option<&mut CefStringList>) -> Option<String> {
    let list = icon_urls?;
    let raw: *mut sys::_cef_string_list_t = list.into();
    if raw.is_null() {
        return None;
    }
    unsafe {
        let count = sys::cef_string_list_size(raw);
        for i in 0..count {
            let mut val: sys::cef_string_t = std::mem::zeroed();
            if sys::cef_string_list_value(raw, i, &mut val) > 0 {
                let s = CefString::from(std::ptr::from_ref(&val)).to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
    }
    None
}

// ============================================================================
// Chrome UI Client (Sidebar + Toolbar BrowserViews)
// ============================================================================

wrap_client! {
    pub struct ChromeUiClient {
        controller: Arc<Mutex<BrowserController>>,
        role: ChromeRole,
    }

    impl Client {
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(ChromeLifeSpanHandler::new(
                self.controller.clone(),
                self.role,
            ))
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(ChromeLoadHandler::new(self.controller.clone()))
        }

        fn keyboard_handler(&self) -> Option<KeyboardHandler> {
            Some(RowserKeyboardHandler::new(self.controller.clone(), false))
        }

        fn on_process_message_received(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            let Some(frame) = frame.filter(|f| f.is_main() != 0) else {
                return 0;
            };
            let frame_url = CefString::from(&frame.url()).to_string();
            if let Some(cmd) = parse_cmd_from_process_message(message) {
                if !command_allowed_for_chrome(self.role, &frame_url, &cmd) {
                    return 0;
                }
                BrowserController::post_command(&self.controller, cmd);
                return 1;
            }
            0
        }
    }
}

wrap_life_span_handler! {
    struct ChromeLifeSpanHandler {
        controller: Arc<Mutex<BrowserController>>,
        role: ChromeRole,
    }

    impl LifeSpanHandler {
        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                BrowserController::on_chrome_browser_created(
                    &self.controller,
                    self.role,
                    browser.clone(),
                );
            }
        }

        fn do_close(&self, browser: Option<&mut Browser>) -> ::std::os::raw::c_int {
            if matches!(self.role, ChromeRole::PipBar | ChromeRole::DownloadsPopup)
                && let Some(browser) = browser
                && BrowserController::handle_browser_do_close(
                    &self.controller,
                    browser.identifier(),
                )
            {
                return 1;
            }
            0
        }

        fn on_before_close(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                BrowserController::on_browser_before_close(&self.controller, browser.identifier());
            }
        }
    }
}

wrap_load_handler! {
    struct ChromeLoadHandler {
        controller: Arc<Mutex<BrowserController>>,
    }

    impl LoadHandler {
        fn on_load_end(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _http_status_code: ::std::os::raw::c_int,
        ) {
            if frame.is_some_and(|f| f.is_main() != 0) {
                BrowserController::post_force_sync_ui(&self.controller);
            }
        }
    }
}

// ============================================================================
// Web Tab Client (Every User Web Tab + rowser://newtab)
// ============================================================================

wrap_client! {
    pub struct WebTabClient {
        controller: Arc<Mutex<BrowserController>>,
        tab_id: String,
        terminal: bool,
    }

    impl Client {
        fn request_handler(&self) -> Option<RequestHandler> {
            self.terminal.then(TerminalNavigation::new)
        }

        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(WebTabDisplayHandler::new(
                self.controller.clone(),
                self.tab_id.clone(),
            ))
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(WebTabLoadHandler::new(
                self.controller.clone(),
                self.tab_id.clone(),
            ))
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(WebTabLifeSpanHandler::new(
                self.controller.clone(),
                self.tab_id.clone(),
            ))
        }

        fn keyboard_handler(&self) -> Option<KeyboardHandler> {
            // Linux Ctrl+R, Ctrl+L, Ctrl+W, etc. belong to the foreground job; keep only
            // non-conflicting pin jumps (Ctrl+1/2) and display zoom (Ctrl+/-/0).
            let terminal_limited = self.terminal && cfg!(target_os = "linux");
            Some(RowserKeyboardHandler::new(
                self.controller.clone(),
                terminal_limited,
            ))
        }

        fn permission_handler(&self) -> Option<PermissionHandler> {
            Some(WebTabPermissionHandler::new(
                self.controller.clone(),
                self.tab_id.clone(),
            ))
        }

        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(WebTabContextMenuHandler::new(
                self.controller.clone(),
                self.tab_id.clone(),
            ))
        }

        fn download_handler(&self) -> Option<DownloadHandler> {
            (!self.terminal).then(|| RowserDownloadHandler::new(self.controller.clone()))
        }

        fn on_process_message_received(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            if let Some(msg) = message.as_ref() {
                let name = CefString::from(&msg.name()).to_string();
                if self.terminal {
                    if name == PROCESS_MSG_CMD
                        && let Some(f) = frame.as_deref()
                        && f.is_main() != 0
                        && CefString::from(&f.url()).to_string() == crate::model::TERMINAL_URL
                        && let Some(browser) = browser
                        && let Some(args) = msg.argument_list().filter(|a| a.size() > 0)
                    {
                        BrowserController::terminal_message(&self.controller, &self.tab_id, browser,
                            &CefString::from(&args.string(0)).to_string());
                    }
                    return 1;
                }
                // A page's getDisplayMedia asks which screen/window to share (any web page
                // may ask; it only shows the screen-share prompt).
                if name == MSG_PICK_DISPLAY_SOURCE {
                    if let (Some(browser), Some(frame), Some(args)) =
                        (browser, frame.as_deref(), msg.argument_list())
                    {
                        let url = CefString::from(&frame.url()).to_string();
                        let origin = url_origin(&url);
                        if !is_secure_display_origin(&origin) {
                            super::display_share::reply_to_page(frame, args.int(0), "");
                            return 1;
                        }
                        BrowserController::handle_display_pick_request(
                            &self.controller,
                            &self.tab_id,
                            browser.identifier(),
                            &origin,
                            frame.clone(),
                            args.int(0),
                        );
                    }
                    return 1;
                }
                if name == MSG_VIDEO_PROBE_RESULT {
                    if let Some(args) = msg.argument_list()
                        && args.size() >= 2
                    {
                        let tab_id = CefString::from(&args.string(0)).to_string();
                        let playing = args.bool(1) != 0;
                        BrowserController::post_video_probe_result(
                            &self.controller,
                            tab_id,
                            playing,
                        );
                    }
                    return 1;
                }
                if name == MSG_PAGE_CONTEXT_RESULT {
                    if let Some(args) = msg.argument_list()
                        && args.size() >= 2
                    {
                        let turn_id = CefString::from(&args.string(0)).to_string();
                        let json = CefString::from(&args.string(1)).to_string();
                        if turn_id.starts_with("terminal:")
                            && let Some(f) = frame.as_deref().filter(|f| f.is_main() != 0)
                        {
                            BrowserController::terminal_context(&self.controller, &self.tab_id,
                                &CefString::from(&f.url()).to_string(), &turn_id, &json);
                        }
                    }
                    return 1;
                }
            }

            // Security boundary: only top-level built-in rowser:// pages may invoke
            // explicitly allowlisted commands for that page.
            let Some(frame) = frame.filter(|f| f.is_main() != 0) else {
                return 0;
            };
            let frame_url = CefString::from(&frame.url()).to_string();
            if !frame_url.starts_with("rowser://") {
                return 0;
            }
            if let Some(cmd) = parse_cmd_from_process_message(message) {
                if !command_allowed_for_rowser_tab(&frame_url, &cmd) {
                    return 0;
                }
                BrowserController::post_command(&self.controller, cmd);
                return 1;
            }
            0
        }
    }
}

wrap_request_handler! {
    struct TerminalNavigation;
    impl RequestHandler {
        fn on_before_browse(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>,
            request: Option<&mut Request>, _gesture: i32, _redirect: i32) -> i32 {
            let allowed = frame.is_some_and(|f| f.is_main() != 0)
                && request.is_some_and(|r| CefString::from(&r.url()).to_string() == crate::model::TERMINAL_URL);
            (!allowed).into()
        }
    }
}

wrap_display_handler! {
    struct WebTabDisplayHandler {
        controller: Arc<Mutex<BrowserController>>,
        tab_id: String,
    }

    impl DisplayHandler {
        fn on_console_message(
            &self,
            _browser: Option<&mut Browser>,
            level: LogSeverity,
            message: Option<&CefString>,
            source: Option<&CefString>,
            line: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let level = match level {
                l if l == LogSeverity::ERROR => "error",
                l if l == LogSeverity::WARNING => "warning",
                l if l == LogSeverity::INFO => "info",
                l if l == LogSeverity::VERBOSE => "verbose",
                l if l == LogSeverity::FATAL => "fatal",
                _ => "log",
            };
            let message = message.map(|m| m.to_string()).unwrap_or_default();
            if !message.is_empty() {
                BrowserController::on_console_message(
                    &self.controller,
                    &self.tab_id,
                    level,
                    message,
                    source.map(|s| s.to_string()),
                    line,
                );
            }
            0
        }

        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            let title = title.map(|t| t.to_string()).unwrap_or_default();
            if !title.is_empty() {
                BrowserController::on_tab_title_change(&self.controller, &self.tab_id, title);
            }
        }

        fn on_address_change(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            url: Option<&CefString>,
        ) {
            if frame.is_some_and(|f| f.is_main() != 0) {
                let url = url.map(|u| u.to_string()).unwrap_or_default();
                if !url.is_empty() && !url.starts_with("data:text/html;charset=utf-8,<!--rowser-error-->") {
                    BrowserController::on_tab_address_change(&self.controller, &self.tab_id, url);
                }
            }
        }

        fn on_favicon_urlchange(
            &self,
            _browser: Option<&mut Browser>,
            icon_urls: Option<&mut CefStringList>,
        ) {
            let favicon = extract_first_favicon(icon_urls);
            BrowserController::on_tab_favicon_change(&self.controller, &self.tab_id, favicon);
        }
    }
}

wrap_load_handler! {
    struct WebTabLoadHandler {
        controller: Arc<Mutex<BrowserController>>,
        tab_id: String,
    }

    impl LoadHandler {
        fn on_loading_state_change(
            &self,
            _browser: Option<&mut Browser>,
            is_loading: ::std::os::raw::c_int,
            can_go_back: ::std::os::raw::c_int,
            can_go_forward: ::std::os::raw::c_int,
        ) {
            BrowserController::on_tab_loading_state(
                &self.controller,
                &self.tab_id,
                is_loading != 0,
                can_go_back != 0,
                can_go_forward != 0,
            );
        }

        fn on_load_start(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _transition_type: TransitionType,
        ) {
            // A new document replaced the page: its old camera/mic requests can't be used.
            if let (Some(browser), Some(frame)) = (browser, frame)
                && frame.is_main() != 0
            {
                BrowserController::on_tab_document_changed(&self.controller, browser.identifier());
            }
        }

        fn on_load_end(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _http_status_code: ::std::os::raw::c_int,
        ) {
            if let Some(frame) = frame
                && frame.is_main() != 0
            {
                let url = CefString::from(&frame.url()).to_string();
                if url.starts_with("rowser://") {
                    BrowserController::post_force_sync_ui(&self.controller);
                }
            }
        }

        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            error_code: Errorcode,
            error_text: Option<&CefString>,
            failed_url: Option<&CefString>,
        ) {
            if error_code == Errorcode::ABORTED {
                return;
            }
            let Some(frame) = frame else { return };
            if frame.is_main() == 0 {
                return;
            }
            let failed_url = failed_url
                .map(|u| u.to_string())
                .unwrap_or_else(|| "unknown URL".to_string());
            let error_text = error_text
                .map(|t| t.to_string())
                .unwrap_or_else(|| "Page failed to load".to_string());

            let escaped_url = html_escape(&failed_url);
            let escaped_err = html_escape(&error_text);
            let html = format!(
                "<!--rowser-error--><!doctype html><html><head><meta charset='utf-8'><title>Page Failed to Load</title>\
                <style>body{{margin:0;background:#0e1015;color:#e5e7eb;font-family:system-ui,-apple-system,sans-serif;\
                display:flex;align-items:center;justify-content:center;min-height:100vh;}}\
                .card{{max-width:520px;padding:32px;border-radius:14px;background:#161920;border:1px solid rgba(255,255,255,.08);}}\
                h1{{margin:0 0 8px;font-size:20px;}}p{{margin:6px 0;color:#9ca3af;font-size:14px;word-break:break-all;}}\
                code{{color:#f43f5e;font-size:13px;}}button{{margin-top:18px;padding:8px 16px;border-radius:8px;border:none;\
                background:#6366f1;color:#fff;cursor:pointer;font-size:13px;font-weight:500;}}</style></head>\
                <body><div class='card'><h1>This site can&apos;t be reached</h1>\
                <p>{escaped_url}</p><p><code>{escaped_err}</code></p>\
                <button onclick='location.reload()'>Retry</button></div></body></html>"
            );
            let encoded = percent_encode_data_uri(&html);
            let uri = CefString::from(format!("data:text/html;charset=utf-8,{encoded}").as_str());
            frame.load_url(Some(&uri));
        }
    }
}

wrap_life_span_handler! {
    struct WebTabLifeSpanHandler {
        controller: Arc<Mutex<BrowserController>>,
        tab_id: String,
    }

    impl LifeSpanHandler {
        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                BrowserController::on_tab_browser_created(
                    &self.controller,
                    &self.tab_id,
                    browser.clone(),
                );
            }
        }

        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _popup_id: ::std::os::raw::c_int,
            target_url: Option<&CefString>,
            target_frame_name: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            _user_gesture: ::std::os::raw::c_int,
            popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            no_javascript_access: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            let url = target_url.map(|u| u.to_string()).unwrap_or_default();
            let source_is_rowser = frame
                .map(|f| CefString::from(&f.url()).to_string())
                .is_some_and(|u| u.starts_with("rowser://"));

            // Never allow untrusted web pages to open rowser://, file://, chrome://,
            // javascript:, or data: URLs as popups or new tabs.
            if !source_is_rowser && !is_safe_popup_url_from_web(&url) {
                return 1;
            }

            let wants_popup_window = target_disposition == WindowOpenDisposition::NEW_POPUP
                || popup_features.is_some_and(|pf| {
                    pf.is_popup != 0 || pf.width_set != 0 || pf.height_set != 0
                });
            let js_access_allowed = no_javascript_access.as_deref().copied().unwrap_or(0) == 0;
            // window.open(url, "name") targets a specific scripted window; target="_blank" links
            // and window.open(url) arrive unnamed.
            let named_target = target_frame_name
                .map(|n| n.to_string())
                .is_some_and(|n| !n.is_empty() && n != "_blank");

            if needs_native_popup(&url, wants_popup_window, js_access_allowed, named_target) {
                if let Some(client_slot) = client {
                    *client_slot = Some(PopupBrowserClient::new(Some(self.controller.clone())));
                }
                return 0;
            }

            // Convert regular target="_blank" navigation links into Rowser tabs in the same folder.
            BrowserController::post_open_popup_as_tab(&self.controller, self.tab_id.clone(), url);
            1
        }

        fn do_close(&self, browser: Option<&mut Browser>) -> ::std::os::raw::c_int {
            if let Some(browser) = browser
                && BrowserController::handle_browser_do_close(
                    &self.controller,
                    browser.identifier(),
                )
            {
                return 1;
            }
            0
        }

        fn on_before_close(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                BrowserController::on_browser_before_close(&self.controller, browser.identifier());
            }
        }
    }
}

// Camera/microphone requests (e.g. Google Meet). Alloy-style browsers deny these unless
// the client handles them, so ask the user via the toolbar prompt.
wrap_permission_handler! {
    struct WebTabPermissionHandler {
        controller: Arc<Mutex<BrowserController>>,
        tab_id: String,
    }

    impl PermissionHandler {
        fn on_request_media_access_permission(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut MediaAccessCallback>,
        ) -> ::std::os::raw::c_int {
            let (Some(browser), Some(callback), Some(kinds)) = (
                browser,
                callback,
                MediaKinds::from_media_mask(requested_permissions),
            ) else {
                return 0; // e.g. screen capture: keep CEF's default (deny)
            };
            BrowserController::handle_media_request(
                &self.controller,
                &self.tab_id,
                browser.identifier(),
                &requesting_origin.map(|o| o.to_string()).unwrap_or_default(),
                kinds,
                PermissionReply::Media {
                    callback: callback.clone(),
                    mask: requested_permissions,
                },
            );
            1
        }

        fn on_show_permission_prompt(
            &self,
            browser: Option<&mut Browser>,
            prompt_id: u64,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut PermissionPromptCallback>,
        ) -> ::std::os::raw::c_int {
            let (Some(browser), Some(callback), Some(kinds)) = (
                browser,
                callback,
                MediaKinds::from_prompt_mask(requested_permissions),
            ) else {
                return 0; // non-media permissions keep CEF's default handling
            };
            BrowserController::handle_media_request(
                &self.controller,
                &self.tab_id,
                browser.identifier(),
                &requesting_origin.map(|o| o.to_string()).unwrap_or_default(),
                kinds,
                PermissionReply::Prompt {
                    callback: callback.clone(),
                    prompt_id,
                },
            );
            1
        }

        fn on_dismiss_permission_prompt(
            &self,
            _browser: Option<&mut Browser>,
            prompt_id: u64,
            _result: PermissionRequestResult,
        ) {
            BrowserController::handle_permission_prompt_dismissed(&self.controller, prompt_id);
        }
    }
}

/// Context-menu command ids (user ids start at MENU_ID_USER_FIRST).
const MENU_ID_INSPECT: i32 = sys::cef_menu_id_t::MENU_ID_USER_FIRST as i32 + 1;
const MENU_ID_DOWNLOAD_LINK: i32 = sys::cef_menu_id_t::MENU_ID_USER_FIRST as i32 + 2;
const MENU_ID_DOWNLOAD_IMAGE: i32 = sys::cef_menu_id_t::MENU_ID_USER_FIRST as i32 + 3;

// Adds download actions ("Download Link", "Save Image") and "Inspect" to every web
// page's right-click menu.
wrap_context_menu_handler! {
    struct WebTabContextMenuHandler {
        controller: Arc<Mutex<BrowserController>>,
        tab_id: String,
    }

    impl ContextMenuHandler {
        fn on_before_context_menu(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            params: Option<&mut ContextMenuParams>,
            model: Option<&mut MenuModel>,
        ) {
            let Some(model) = model else { return };
            let mut added_download = false;
            if let Some(params) = params {
                let link_url = CefString::from(&params.link_url()).to_string();
                let source_url = CefString::from(&params.source_url()).to_string();
                let has_image = params.has_image_contents() != 0 && !source_url.trim().is_empty();
                let has_link = is_safe_http_url(&link_url);
                if (has_link || has_image) && model.count() > 0 {
                    model.add_separator();
                }
                if has_link {
                    let label = CefString::from("Download Link");
                    model.add_item(MENU_ID_DOWNLOAD_LINK, Some(&label));
                    added_download = true;
                }
                if has_image {
                    let label = CefString::from("Save Image");
                    model.add_item(MENU_ID_DOWNLOAD_IMAGE, Some(&label));
                    added_download = true;
                }
            }
            if model.count() > 0 && !added_download {
                model.add_separator();
            } else if added_download {
                model.add_separator();
            }
            let label = CefString::from("Inspect");
            model.add_item(MENU_ID_INSPECT, Some(&label));
        }

        fn on_context_menu_command(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            params: Option<&mut ContextMenuParams>,
            command_id: ::std::os::raw::c_int,
            _event_flags: EventFlags,
        ) -> ::std::os::raw::c_int {
            if command_id == MENU_ID_DOWNLOAD_LINK {
                if let (Some(browser), Some(params)) = (browser, params) {
                    let link_url = CefString::from(&params.link_url()).to_string();
                    if is_safe_http_url(&link_url)
                        && let Some(host) = browser.host()
                    {
                        let cef_url = CefString::from(link_url.as_str());
                        host.start_download(Some(&cef_url));
                    }
                }
                return 1;
            }
            if command_id == MENU_ID_DOWNLOAD_IMAGE {
                if let (Some(browser), Some(params)) = (browser, params) {
                    let source_url = CefString::from(&params.source_url()).to_string();
                    if !source_url.trim().is_empty()
                        && let Some(host) = browser.host()
                    {
                        let cef_url = CefString::from(source_url.as_str());
                        host.start_download(Some(&cef_url));
                    }
                }
                return 1;
            }
            if command_id != MENU_ID_INSPECT {
                return 0;
            }
            // Open the bundled Chromium DevTools focused on the right-clicked element.
            if let Some(browser) = browser {
                let at = params.map(|p| Point { x: p.xcoord(), y: p.ycoord() });
                BrowserController::show_native_devtools(browser, at.as_ref());
            } else {
                BrowserController::post_command(
                    &self.controller,
                    UiCommand::OpenDevtools {
                        tab_id: Some(self.tab_id.clone()),
                    },
                );
            }
            1
        }
    }
}

// Handles all file downloads for Alloy-style web tabs and popups.
wrap_download_handler! {
    pub struct RowserDownloadHandler {
        controller: Arc<Mutex<BrowserController>>,
    }

    impl DownloadHandler {
        fn can_download(
            &self,
            _browser: Option<&mut Browser>,
            _url: Option<&CefString>,
            _request_method: Option<&CefString>,
        ) -> ::std::os::raw::c_int {
            1
        }

        fn on_before_download(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            suggested_name: Option<&CefString>,
            callback: Option<&mut BeforeDownloadCallback>,
        ) -> ::std::os::raw::c_int {
            let (Some(item), Some(cb)) = (download_item, callback) else {
                return 0;
            };
            let cef_id = item.id();
            let url = CefString::from(&item.url()).to_string();
            let original_url = CefString::from(&item.original_url()).to_string();
            let mime_type = CefString::from(&item.mime_type()).to_string();
            let total_bytes = item.total_bytes();
            let suggested = suggested_name
                .map(|s| s.to_string())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| CefString::from(&item.suggested_file_name()).to_string());

            let (target_path, show_dialog) = BrowserController::on_before_download(
                &self.controller,
                cef_id,
                url,
                original_url,
                &suggested,
                mime_type,
                total_bytes,
            );
            let cef_path = CefString::from(target_path.to_string_lossy().as_ref());
            cb.cont(Some(&cef_path), if show_dialog { 1 } else { 0 });
            1
        }

        fn on_download_updated(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            callback: Option<&mut DownloadItemCallback>,
        ) {
            let Some(item) = download_item else { return };
            if item.is_valid() == 0 {
                return;
            }
            let update = crate::downloads::DownloadProgressUpdate {
                cef_id: item.id(),
                is_in_progress: item.is_in_progress() != 0,
                is_paused: item.is_paused() != 0,
                is_complete: item.is_complete() != 0,
                is_canceled: item.is_canceled() != 0,
                is_interrupted: item.is_interrupted() != 0,
                interrupt_reason: item.interrupt_reason(),
                received_bytes: item.received_bytes(),
                total_bytes: item.total_bytes(),
                percent_complete: item.percent_complete(),
                current_speed: item.current_speed(),
                full_path: CefString::from(&item.full_path()).to_string(),
                url: CefString::from(&item.url()).to_string(),
                mime_type: CefString::from(&item.mime_type()).to_string(),
            };
            BrowserController::on_download_updated(
                &self.controller,
                update,
                callback.cloned(),
            );
        }
    }
}

wrap_keyboard_handler! {
    struct RowserKeyboardHandler {
        controller: Arc<Mutex<BrowserController>>,
        terminal_limited: bool,
    }

    impl KeyboardHandler {
        #[cfg(target_os = "linux")]
        fn on_pre_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: Option<&mut sys::XEvent>,
            _is_keyboard_shortcut: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            if handle_global_shortcut(&self.controller, event, self.terminal_limited) {
                1
            } else {
                0
            }
        }

        #[cfg(target_os = "macos")]
        fn on_pre_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: *mut u8,
            _is_keyboard_shortcut: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            if handle_global_shortcut(&self.controller, event, self.terminal_limited) {
                1
            } else {
                0
            }
        }
    }
}

// Clean isolated client for real popup windows (Google OAuth / SSO / DevTools)
// so popup navigations and closes never overwrite the parent tab's state.
wrap_client! {
    pub struct PopupBrowserClient {
        controller: Option<Arc<Mutex<BrowserController>>>,
    }

    impl Client {
        fn keyboard_handler(&self) -> Option<KeyboardHandler> {
            Some(PopupKeyboardHandler::new())
        }

        fn download_handler(&self) -> Option<DownloadHandler> {
            self.controller
                .as_ref()
                .map(|ctrl| RowserDownloadHandler::new(ctrl.clone()))
        }
    }
}

// Popup windows hold a single page, so Cmd+W / Ctrl+W closes the popup window itself.
wrap_keyboard_handler! {
    struct PopupKeyboardHandler;

    impl KeyboardHandler {
        #[cfg(target_os = "linux")]
        fn on_pre_key_event(
            &self,
            browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: Option<&mut sys::XEvent>,
            _is_keyboard_shortcut: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            close_popup_on_shortcut(browser, event).into()
        }

        #[cfg(target_os = "macos")]
        fn on_pre_key_event(
            &self,
            browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: *mut u8,
            _is_keyboard_shortcut: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            close_popup_on_shortcut(browser, event).into()
        }
    }
}

fn close_popup_on_shortcut(browser: Option<&mut Browser>, event: Option<&KeyEvent>) -> bool {
    let (Some(browser), Some(ev)) = (browser, event) else {
        return false;
    };
    if ev.type_ != KeyEventType::RAWKEYDOWN {
        return false;
    }
    #[cfg(target_os = "macos")]
    let primary = (ev.modifiers & sys::cef_event_flags_t::EVENTFLAG_COMMAND_DOWN.0) != 0;
    #[cfg(not(target_os = "macos"))]
    let primary = (ev.modifiers & sys::cef_event_flags_t::EVENTFLAG_CONTROL_DOWN.0) != 0;
    if !primary {
        return false;
    }
    let shift = (ev.modifiers & sys::cef_event_flags_t::EVENTFLAG_SHIFT_DOWN.0) != 0;
    let alt = (ev.modifiers & sys::cef_event_flags_t::EVENTFLAG_ALT_DOWN.0) != 0;
    if alt {
        return false;
    }

    const VK_0: i32 = 0x30;
    const VK_W: i32 = 0x57;
    const VK_NUMPAD0: i32 = 0x60;
    const VK_ADD: i32 = 0x6B;
    const VK_SUBTRACT: i32 = 0x6D;
    const VK_OEM_PLUS: i32 = 0xBB;
    const VK_OEM_MINUS: i32 = 0xBD;

    if !shift && ev.windows_key_code == VK_W {
        if let Some(host) = browser.host() {
            // Runs onbeforeunload, then CEF closes the hosting popup window (DoClose -> false).
            host.close_browser(0);
        }
        return true;
    }
    if ev.windows_key_code == VK_OEM_PLUS || ev.windows_key_code == VK_ADD {
        if let Some(host) = browser.host() {
            let next = super::controller::step_zoom_level(host.zoom_level(), 1);
            host.set_zoom_level(next);
        }
        return true;
    }
    if !shift && (ev.windows_key_code == VK_OEM_MINUS || ev.windows_key_code == VK_SUBTRACT) {
        if let Some(host) = browser.host() {
            let next = super::controller::step_zoom_level(host.zoom_level(), -1);
            host.set_zoom_level(next);
        }
        return true;
    }
    if !shift && (ev.windows_key_code == VK_0 || ev.windows_key_code == VK_NUMPAD0) {
        if let Some(host) = browser.host() {
            host.set_zoom_level(0.0);
        }
        return true;
    }
    false
}

/// `scheme://host[:port]` of a URL (used to label permission prompts).
fn url_origin(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let host = rest.split(['/', '?', '#']).next().unwrap_or("");
            format!("{scheme}://{host}")
        }
        None => url.to_string(),
    }
}

fn needs_native_popup(url: &str, explicit: bool, js_access: bool, named: bool) -> bool {
    // Drive and other apps open a blank window synchronously, then navigate it
    // after an async operation. Replacing it with a tab loses the WindowProxy.
    // Keep named auth windows linked too, but open ordinary sign-in links as tabs.
    explicit || is_blank_popup(url) || (js_access && named && is_oauth_or_auth_url(url))
}

fn is_oauth_or_auth_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "accounts.google.com",
        "/gsi/",
        "/oauth",
        "oauth2",
        "login.microsoftonline.com",
        "appleid.apple.com",
        "github.com/login",
        "auth0.com",
        "okta.com",
        "clerk.",
        "/__/auth/",
        "/auth/v1/",
        "checkout.stripe.com",
        "paypal.com/checkout",
    ];
    PATTERNS.iter().any(|p| lower.contains(p))
}

fn html_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn percent_encode_data_uri(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 64);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

#[cfg(test)]
mod shortcut_tests {
    use super::{ShortcutAction, match_global_shortcut};
    use crate::model::UiCommand;
    use cef::{KeyEvent, KeyEventType, sys};

    fn primary_mod() -> u32 {
        #[cfg(target_os = "macos")]
        {
            sys::cef_event_flags_t::EVENTFLAG_COMMAND_DOWN.0
        }
        #[cfg(not(target_os = "macos"))]
        {
            sys::cef_event_flags_t::EVENTFLAG_CONTROL_DOWN.0
        }
    }

    fn key_event(windows_key_code: i32, modifiers: u32) -> KeyEvent {
        KeyEvent {
            type_: KeyEventType::RAWKEYDOWN,
            modifiers,
            windows_key_code,
            ..Default::default()
        }
    }

    #[test]
    fn previous_tab_shortcut_works_even_with_terminal_focus() {
        let p = primary_mod();
        let shift = sys::cef_event_flags_t::EVENTFLAG_SHIFT_DOWN.0;
        for limited in [false, true] {
            assert_eq!(match_global_shortcut(&key_event(0x42, p), limited), Some(ShortcutAction::PreviousTab));
            assert_eq!(match_global_shortcut(&key_event(0x42, 0), limited), None);
        }
        assert_eq!(match_global_shortcut(&key_event(0x42, p | shift), false), Some(ShortcutAction::Command(UiCommand::ToggleSidebar)));
    }

    #[test]
    fn pin_and_zoom_shortcuts_match_in_browser_and_terminal() {
        let p = primary_mod();
        let shift = sys::cef_event_flags_t::EVENTFLAG_SHIFT_DOWN.0;

        for limited in [false, true] {
            assert_eq!(
                match_global_shortcut(&key_event(0x31, p), limited),
                Some(ShortcutAction::Command(UiCommand::OpenGithub))
            );
            assert_eq!(
                match_global_shortcut(&key_event(0x32, p), limited),
                Some(ShortcutAction::Command(UiCommand::OpenTerminal))
            );
            // Ctrl+=, Ctrl+Shift+= (Ctrl++), and Ctrl+Numpad+
            assert_eq!(
                match_global_shortcut(&key_event(0xBB, p), limited),
                Some(ShortcutAction::Command(UiCommand::ZoomIn))
            );
            assert_eq!(
                match_global_shortcut(&key_event(0xBB, p | shift), limited),
                Some(ShortcutAction::Command(UiCommand::ZoomIn))
            );
            assert_eq!(
                match_global_shortcut(&key_event(0x6B, p), limited),
                Some(ShortcutAction::Command(UiCommand::ZoomIn))
            );
            // Ctrl+- and Ctrl+Numpad- (Ctrl+Shift+- stays free for terminal Ctrl+_)
            assert_eq!(
                match_global_shortcut(&key_event(0xBD, p), limited),
                Some(ShortcutAction::Command(UiCommand::ZoomOut))
            );
            assert_eq!(
                match_global_shortcut(&key_event(0x6D, p), limited),
                Some(ShortcutAction::Command(UiCommand::ZoomOut))
            );
            assert_eq!(match_global_shortcut(&key_event(0xBD, p | shift), limited), None);
            // Ctrl+0 and Ctrl+Numpad0
            assert_eq!(
                match_global_shortcut(&key_event(0x30, p), limited),
                Some(ShortcutAction::Command(UiCommand::ZoomReset))
            );
            assert_eq!(
                match_global_shortcut(&key_event(0x60, p), limited),
                Some(ShortcutAction::Command(UiCommand::ZoomReset))
            );
        }

        // Shell-conflicting shortcuts remain suppressed in terminal_limited mode.
        assert_eq!(
            match_global_shortcut(&key_event(0x57, p), false),
            Some(ShortcutAction::CloseActiveTab)
        );
        assert_eq!(
            match_global_shortcut(&key_event(0x4A, p), false),
            Some(ShortcutAction::Command(UiCommand::OpenDownloads))
        );
        assert_eq!(match_global_shortcut(&key_event(0x4A, p), true), None);
        assert_eq!(match_global_shortcut(&key_event(0x57, p), true), None);
        assert_eq!(match_global_shortcut(&key_event(0x52, p), true), None);
        assert_eq!(match_global_shortcut(&key_event(0x4C, p), true), None);
    }

    #[test]
    fn delayed_popup_navigation_keeps_the_original_window() {
        use super::needs_native_popup;
        for url in ["", "about:blank", " ABOUT:BLANK "] {
            assert!(needs_native_popup(url, false, true, false));
        }
        let docs = "https://docs.google.com/document/";
        assert!(!needs_native_popup(docs, false, true, false));
        assert!(needs_native_popup(docs, true, true, false));
        let login = "https://accounts.google.com/";
        assert!(needs_native_popup(login, false, true, true));
        assert!(!needs_native_popup(login, false, true, false));
        assert!(!needs_native_popup(login, false, false, true));
    }

    #[test]
    fn ipc_allowlists_and_popup_scheme_guards_enforce_boundaries() {
        use super::{
            ChromeRole, command_allowed_for_chrome, command_allowed_for_rowser_tab,
            is_safe_popup_url_from_web, is_secure_display_origin,
        };

        // Untrusted web pages cannot pop open internal or local-file schemes.
        assert!(is_safe_popup_url_from_web("https://example.com/a"));
        assert!(is_safe_popup_url_from_web("http://localhost:3000"));
        assert!(is_safe_popup_url_from_web("about:blank"));
        assert!(!is_safe_popup_url_from_web("rowser://settings"));
        assert!(!is_safe_popup_url_from_web("file:///etc/passwd"));
        assert!(!is_safe_popup_url_from_web("chrome://settings"));
        assert!(!is_safe_popup_url_from_web("javascript:alert(1)"));
        assert!(!is_safe_popup_url_from_web("data:text/html,hi"));

        // Per-page rowser:// tab command isolation.
        assert!(command_allowed_for_rowser_tab(
            "rowser://settings",
            &UiCommand::ToggleAgentAutoApprove
        ));
        assert!(!command_allowed_for_rowser_tab(
            "rowser://github",
            &UiCommand::ToggleAgentAutoApprove
        ));
        assert!(!command_allowed_for_rowser_tab(
            "rowser://github",
            &UiCommand::CreateTab {
                url: Some("rowser://settings".into()),
                folder_id: None,
                activate: Some(true),
            }
        ));
        assert!(command_allowed_for_rowser_tab(
            "rowser://github",
            &UiCommand::CreateTab {
                url: Some("https://github.com/org/repo/pull/1".into()),
                folder_id: None,
                activate: Some(true),
            }
        ));
        assert!(!command_allowed_for_rowser_tab(
            "rowser://newtab",
            &UiCommand::ResolvePermission {
                id: 1,
                allow: true,
                source_id: None,
            }
        ));
        assert!(!command_allowed_for_rowser_tab(
            "rowser://unknown-404",
            &UiCommand::RequestState
        ));

        // Per-role chrome command isolation.
        assert!(command_allowed_for_chrome(
            ChromeRole::Sidebar,
            super::super::controller::SIDEBAR_URL,
            &UiCommand::CreateTerminal {
                folder_id: None,
                agent: None,
            }
        ));
        assert!(!command_allowed_for_chrome(
            ChromeRole::Toolbar,
            super::super::controller::TOOLBAR_URL,
            &UiCommand::CreateTerminal {
                folder_id: None,
                agent: None,
            }
        ));
        assert!(command_allowed_for_chrome(
            ChromeRole::DownloadsPopup,
            super::super::controller::DOWNLOADS_POPUP_URL,
            &UiCommand::RevealDownload { id: "dl_1".into() }
        ));
        assert!(!command_allowed_for_chrome(
            ChromeRole::DownloadsPopup,
            super::super::controller::DOWNLOADS_POPUP_URL,
            &UiCommand::ToggleAgentAutoApprove
        ));
        assert!(command_allowed_for_rowser_tab(
            "rowser://downloads",
            &UiCommand::RevealDownload { id: "dl_1".into() }
        ));
        assert!(!command_allowed_for_rowser_tab(
            "rowser://newtab",
            &UiCommand::RevealDownload { id: "dl_1".into() }
        ));
        assert!(command_allowed_for_rowser_tab(
            "rowser://settings",
            &UiCommand::SetDownloadDir {
                path: "~/Downloads".into(),
            }
        ));

        // Display share picker only allowed on secure origins / localhost.
        assert!(is_secure_display_origin("https://meet.google.com"));
        assert!(is_secure_display_origin("http://localhost:8080"));
        assert!(!is_secure_display_origin("http://evil.example"));
    }
}
