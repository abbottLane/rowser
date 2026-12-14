use cef::*;
use std::sync::{Arc, Mutex};

use super::assistant::{MSG_ASSISTANT_CONTEXT_RESULT, MSG_ASSISTANT_EXEC_JS_RESULT};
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
    Assistant,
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

fn handle_global_shortcut(
    controller: &Arc<Mutex<BrowserController>>,
    event: Option<&KeyEvent>,
) -> bool {
    let Some(ev) = event else {
        return false;
    };
    if ev.type_ != KeyEventType::RAWKEYDOWN {
        return false;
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
    const VK_A: i32 = 0x41;
    const VK_B: i32 = 0x42;
    const VK_F: i32 = 0x46;
    const VK_I: i32 = 0x49;
    const VK_L: i32 = 0x4C;
    const VK_P: i32 = 0x50;
    const VK_R: i32 = 0x52;
    const VK_T: i32 = 0x54;
    const VK_W: i32 = 0x57;
    const VK_F5: i32 = 0x74;
    const VK_F12: i32 = 0x7B;
    const VK_OEM_COMMA: i32 = 0xBC;

    if ctrl && !alt && !shift && key == VK_OEM_COMMA {
        BrowserController::post_command(controller, UiCommand::OpenSettings);
        return true;
    }

    if ctrl && !alt && !shift && key == VK_T {
        BrowserController::post_shortcut_new_tab(controller);
        return true;
    }
    if ctrl && !alt && shift && key == VK_T {
        BrowserController::post_command(controller, UiCommand::ReopenClosedTab);
        return true;
    }
    if ctrl && !alt && !shift && key == VK_W {
        BrowserController::post_shortcut_close_active_tab(controller);
        return true;
    }
    if ctrl && !alt && !shift && key == VK_L {
        BrowserController::post_command(controller, UiCommand::FocusOmnibox);
        return true;
    }
    if ctrl && !alt && !shift && key == VK_B {
        BrowserController::post_command(controller, UiCommand::ToggleSidebar);
        return true;
    }
    if ctrl && !alt && shift && key == VK_A {
        BrowserController::post_command(controller, UiCommand::ToggleAssistant);
        return true;
    }
    if ctrl && !alt && shift && key == VK_F {
        BrowserController::post_focus_new_folder(controller);
        return true;
    }
    if ctrl && !alt && shift && key == VK_P {
        BrowserController::post_shortcut_toggle_pip(controller);
        return true;
    }
    if (ctrl && !alt && !shift && key == VK_R) || (!ctrl && !alt && !shift && key == VK_F5) {
        BrowserController::post_command(controller, UiCommand::Reload);
        return true;
    }
    if (!ctrl && !alt && !shift && key == VK_F12) || (ctrl && !alt && shift && key == VK_I) {
        BrowserController::post_command(controller, UiCommand::OpenDevtools { tab_id: None });
        return true;
    }
    if !ctrl && alt && !shift && key == VK_LEFT {
        BrowserController::post_command(controller, UiCommand::GoBack);
        return true;
    }
    if !ctrl && alt && !shift && key == VK_RIGHT {
        BrowserController::post_command(controller, UiCommand::GoForward);
        return true;
    }
    if ctrl && !alt && key == VK_TAB {
        BrowserController::post_cycle_tab(controller, !shift);
        return true;
    }

    false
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
            Some(RowserKeyboardHandler::new(self.controller.clone()))
        }

        fn on_process_message_received(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            if let Some(cmd) = parse_cmd_from_process_message(message) {
                if matches!(cmd, UiCommand::CreateTerminal { .. }) && (self.role != ChromeRole::Sidebar
                    || !frame.is_some_and(|f| f.is_main() != 0 && CefString::from(&f.url()).to_string() == super::controller::SIDEBAR_URL)) {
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
            if self.role == ChromeRole::PipBar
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
            // Linux Ctrl+R, Ctrl+L, Ctrl+W, etc. belong to the foreground job.
            if self.terminal && cfg!(target_os = "linux") { return None; }
            Some(RowserKeyboardHandler::new(self.controller.clone()))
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
                        BrowserController::handle_display_pick_request(
                            &self.controller,
                            &self.tab_id,
                            browser.identifier(),
                            &url_origin(&url),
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
                if name == MSG_ASSISTANT_CONTEXT_RESULT {
                    if let Some(args) = msg.argument_list()
                        && args.size() >= 2
                    {
                        let turn_id = CefString::from(&args.string(0)).to_string();
                        let json = CefString::from(&args.string(1)).to_string();
                        if turn_id.starts_with("terminal:") {
                            if let Some(f) = frame.as_deref().filter(|f| f.is_main() != 0) {
                                BrowserController::terminal_context(&self.controller, &self.tab_id,
                                    &CefString::from(&f.url()).to_string(), &turn_id, &json);
                            }
                            return 1;
                        }
                        BrowserController::post_assistant_context_result(
                            &self.controller,
                            turn_id,
                            json,
                        );
                    }
                    return 1;
                }
                if name == MSG_ASSISTANT_EXEC_JS_RESULT {
                    if let Some(args) = msg.argument_list()
                        && args.size() >= 2
                    {
                        let action_id = CefString::from(&args.string(0)).to_string();
                        let json = CefString::from(&args.string(1)).to_string();
                        BrowserController::post_assistant_exec_js_result(
                            &self.controller,
                            action_id,
                            json,
                        );
                    }
                    return 1;
                }
            }

            // Security boundary: only built-in rowser:// pages (such as rowser://newtab)
            // are allowed to invoke Rowser browser commands.
            let is_rowser_origin = frame
                .map(|f| CefString::from(&f.url()).to_string())
                .is_some_and(|url| url.starts_with("rowser://"));
            if !is_rowser_origin {
                return 0;
            }
            if let Some(cmd) = parse_cmd_from_process_message(message) {
                if matches!(cmd, UiCommand::CreateTerminal { .. }) { return 0; }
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
            _frame: Option<&mut Frame>,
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

            let wants_popup_window = target_disposition == WindowOpenDisposition::NEW_POPUP
                || popup_features.is_some_and(|pf| {
                    pf.is_popup != 0 || pf.width_set != 0 || pf.height_set != 0
                });
            let is_auth_flow = is_oauth_or_auth_url(&url);
            let js_access_allowed = no_javascript_access.as_deref().copied().unwrap_or(0) == 0;
            // window.open(url, "name") targets a specific scripted window; target="_blank" links
            // and window.open(url) arrive unnamed.
            let named_target = target_frame_name
                .map(|n| n.to_string())
                .is_some_and(|n| !n.is_empty() && n != "_blank");

            // Preserve real linked popup windows (with window.opener intact!) for OAuth,
            // Google Sign-In (GSI), SSO, checkout popups, and explicit JS window.open popups.
            // Unnamed new-tab navigations to an auth page (e.g. Google's target="_blank"
            // "Sign in" link with continue=calendar.google.com) open as a Rowser tab instead,
            // so the post-login page lands in the main window rather than a stray popup.
            if wants_popup_window || (js_access_allowed && is_auth_flow && named_target) {
                if let Some(client_slot) = client {
                    *client_slot = Some(PopupBrowserClient::new());
                }
                return 0;
            }

            // Convert regular target="_blank" navigation links into Rowser tabs in the same folder.
            if !url.is_empty() {
                BrowserController::post_open_popup_as_tab(
                    &self.controller,
                    self.tab_id.clone(),
                    url,
                );
                return 1;
            }
            0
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

/// Context-menu command id for "Inspect" (user ids start at MENU_ID_USER_FIRST).
const MENU_ID_INSPECT: i32 = sys::cef_menu_id_t::MENU_ID_USER_FIRST as i32 + 1;

// Adds "Inspect" to every web page's right-click menu, opening DevTools (Elements,
// Console, Network, ...) for the tab that was right-clicked.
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
            _params: Option<&mut ContextMenuParams>,
            model: Option<&mut MenuModel>,
        ) {
            let Some(model) = model else { return };
            if model.count() > 0 {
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
            if command_id != MENU_ID_INSPECT {
                return 0;
            }
            // macOS: in-process DevTools focused on the right-clicked element.
            #[cfg(target_os = "macos")]
            if let Some(browser) = browser {
                let at = params.map(|p| Point { x: p.xcoord(), y: p.ycoord() });
                BrowserController::show_native_devtools(browser, at.as_ref());
                return 1;
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (browser, params);
            BrowserController::post_command(
                &self.controller,
                UiCommand::OpenDevtools {
                    tab_id: Some(self.tab_id.clone()),
                },
            );
            1
        }
    }
}

wrap_keyboard_handler! {
    struct RowserKeyboardHandler {
        controller: Arc<Mutex<BrowserController>>,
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
            if handle_global_shortcut(&self.controller, event) {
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
            if handle_global_shortcut(&self.controller, event) {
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
    pub struct PopupBrowserClient;

    impl Client {
        fn keyboard_handler(&self) -> Option<KeyboardHandler> {
            Some(PopupKeyboardHandler::new())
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
    let primary = sys::cef_event_flags_t::EVENTFLAG_COMMAND_DOWN.0;
    #[cfg(not(target_os = "macos"))]
    let primary = sys::cef_event_flags_t::EVENTFLAG_CONTROL_DOWN.0;
    let others = sys::cef_event_flags_t::EVENTFLAG_SHIFT_DOWN.0
        | sys::cef_event_flags_t::EVENTFLAG_ALT_DOWN.0;
    const VK_W: i32 = 0x57;
    if ev.windows_key_code != VK_W || ev.modifiers & primary == 0 || ev.modifiers & others != 0 {
        return false;
    }
    if let Some(host) = browser.host() {
        // Runs onbeforeunload, then CEF closes the hosting popup window (DoClose -> false).
        host.close_browser(0);
    }
    true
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
