pub mod assistant;
pub mod assistant_providers;
pub mod controller;
pub mod display_share;
pub mod handlers;
pub mod permissions;
pub mod pip;
pub mod scheme;
pub mod window;

use cef::*;
use std::sync::{Arc, Mutex};

use self::assistant::{
    JS_EXTRACT_PAGE_CONTEXT, MSG_ASSISTANT_CONTEXT_RESULT, MSG_ASSISTANT_EXEC_JS,
    MSG_ASSISTANT_EXEC_JS_RESULT, MSG_ASSISTANT_EXTRACT_CONTEXT,
};
use self::controller::BrowserController;
use self::handlers::PROCESS_MSG_CMD;
use self::pip::{
    JS_ENTER_PIP_VIDEO_FOCUS, JS_EXIT_PIP_VIDEO_FOCUS, JS_PAUSE_ALL_VIDEOS, JS_PROBE_PLAYING_VIDEO,
    JS_TOGGLE_PLAY_VIDEO, MSG_PIP_CSS_ENTER, MSG_PIP_CSS_EXIT, MSG_PIP_PAUSE, MSG_PIP_TOGGLE_PLAY,
    MSG_PROBE_VIDEO, MSG_VIDEO_PROBE_RESULT,
};
use self::scheme::{register_rowser_scheme_handler, rowser_scheme_options};
use self::window::RowserWindowDelegate;

fn merge_csv_switch(cmd: &mut CommandLine, switch_name: &str, items: &[&str]) {
    let switch = CefString::from(switch_name);
    let mut values: Vec<String> = if cmd.has_switch(Some(&switch)) != 0 {
        CefString::from(&cmd.switch_value(Some(&switch)))
            .to_string()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };

    let mut changed = false;
    for item in items {
        if !values.iter().any(|v| v == item) {
            values.push((*item).to_string());
            changed = true;
        }
    }

    if changed {
        // CEF 156 pre-populates --disable-features (e.g. GlicActorUi, LensOverlay),
        // so merge instead of skipping when the switch is already present.
        cmd.remove_switch(Some(&switch));
        let merged = CefString::from(values.join(",").as_str());
        cmd.append_switch_with_value(Some(&switch), Some(&merged));
    }
}

wrap_app! {
    pub struct RowserApp {
        controller: Option<Arc<Mutex<BrowserController>>>,
    }

    impl App {
        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            let Some(cmd) = command_line else { return };

            #[cfg(target_os = "linux")]
            {
                // Avoid Linux keyring daemon prompts/hangs in minimal Wayland compositors
                let pw_switch = CefString::from("password-store");
                if cmd.has_switch(Some(&pw_switch)) == 0 {
                    let pw_val = CefString::from("basic");
                    cmd.append_switch_with_value(Some(&pw_switch), Some(&pw_val));
                }

                // Use Chromium's Ozone platform hint so Wayland/X11 is selected cleanly
                let ozone_switch = CefString::from("ozone-platform-hint");
                if cmd.has_switch(Some(&ozone_switch)) == 0 {
                    let ozone_val = CefString::from("auto");
                    cmd.append_switch_with_value(Some(&ozone_switch), Some(&ozone_val));
                }

                let class_switch = CefString::from("class");
                if cmd.has_switch(Some(&class_switch)) == 0 {
                    let class_val = CefString::from("rowser");
                    cmd.append_switch_with_value(Some(&class_switch), Some(&class_val));
                }
            }

            // Hardware-accelerated GPU rasterization, zero-copy tile uploads, & smooth scroll
            for sw in [
                "enable-gpu-rasterization",
                "enable-zero-copy",
                "enable-smooth-scrolling",
                // Strip background telemetry, CRX component downloads, & first-run bloat
                "disable-background-networking",
                "disable-component-update",
                "disable-domain-reliability",
                "disable-breakpad",
                "metrics-recording-only",
                "no-first-run",
                "no-default-browser-check",
            ] {
                let s = CefString::from(sw);
                if cmd.has_switch(Some(&s)) == 0 {
                    cmd.append_switch(Some(&s));
                }
            }

            // Disable FedCm in Alloy runtime (no Chrome FedCM UI) & 3PCD so OAuth iframes work;
            // on Linux also disable incompatible Ozone-Wayland Vulkan.
            #[cfg(target_os = "linux")]
            merge_csv_switch(
                cmd,
                "disable-features",
                &[
                    "Vulkan",
                    "FedCm",
                    "FedCmIdpSigninStatusEnabled",
                    "TrackingProtection3pcd",
                ],
            );
            #[cfg(not(target_os = "linux"))]
            merge_csv_switch(
                cmd,
                "disable-features",
                &[
                    "FedCm",
                    "FedCmIdpSigninStatusEnabled",
                    "TrackingProtection3pcd",
                ],
            );

            // Enable hardware video decode, BackForwardCache (instant Back/Forward),
            // and out-of-process GPU 2D canvas rasterization.
            #[cfg(target_os = "linux")]
            merge_csv_switch(
                cmd,
                "enable-features",
                &[
                    "AcceleratedVideoDecodeLinuxGL",
                    "AcceleratedVideoDecodeLinuxZeroCopyGL",
                    "BackForwardCache",
                    "CanvasOopRasterization",
                    "VaapiVideoDecoder",
                ],
            );
            #[cfg(not(target_os = "linux"))]
            merge_csv_switch(
                cmd,
                "enable-features",
                &["BackForwardCache", "CanvasOopRasterization"],
            );

            // Generous 256MB HTTP disk cache for instant repeat loads
            let cache_size_switch = CefString::from("disk-cache-size");
            if cmd.has_switch(Some(&cache_size_switch)) == 0 {
                let cache_val = CefString::from("268435456");
                cmd.append_switch_with_value(Some(&cache_size_switch), Some(&cache_val));
            }
        }

        fn on_register_custom_schemes(&self, registrar: Option<&mut SchemeRegistrar>) {
            let Some(registrar) = registrar else { return };
            let scheme = CefString::from("rowser");
            registrar.add_custom_scheme(Some(&scheme), rowser_scheme_options());
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            self.controller
                .clone()
                .map(RowserBrowserProcessHandler::new)
        }

        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(RowserRenderProcessHandler::new())
        }
    }
}

wrap_browser_process_handler! {
    struct RowserBrowserProcessHandler {
        controller: Arc<Mutex<BrowserController>>,
    }

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            debug_assert_ne!(currently_on(ThreadId::UI), 0);

            register_rowser_scheme_handler();

            let mut window_delegate = RowserWindowDelegate::new(self.controller.clone());
            window_create_top_level(Some(&mut window_delegate));
        }
    }
}

wrap_render_process_handler! {
    struct RowserRenderProcessHandler;

    impl RenderProcessHandler {
        fn on_context_created(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            context: Option<&mut V8Context>,
        ) {
            let Some(frame) = frame else { return };
            #[cfg(target_os = "macos")]
            if let Some(context) = context.as_deref() {
                display_share::install_in_page(frame, context);
            }
            let url = CefString::from(&frame.url()).to_string();
            // Only inject the native IPC bridge into trusted rowser:// pages
            if !url.starts_with("rowser://") {
                return;
            }
            let Some(context) = context else { return };
            let Some(global) = context.global() else { return };

            let fn_name = CefString::from("__rowserSend");
            let mut handler = RowserV8Handler::new();
            let Some(mut func) = v8_value_create_function(Some(&fn_name), Some(&mut handler))
            else {
                return;
            };
            global.set_value_bykey(Some(&fn_name), Some(&mut func), V8Propertyattribute::default());
        }

        fn on_process_message_received(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            let (Some(frame), Some(msg)) = (frame, message) else {
                return 0;
            };
            #[cfg(target_os = "macos")]
            if display_share::handle_renderer_message(msg) {
                return 1;
            }
            let name = CefString::from(&msg.name()).to_string();

            match name.as_str() {
                MSG_PROBE_VIDEO => {
                    let tab_id = msg
                        .argument_list()
                        .filter(|a| a.size() > 0)
                        .map(|a| CefString::from(&a.string(0)).to_string())
                        .unwrap_or_default();
                    let playing = eval_js_string_in_frame(frame, JS_PROBE_PLAYING_VIDEO)
                        .as_deref()
                        == Some("1");
                    let reply_name = CefString::from(MSG_VIDEO_PROBE_RESULT);
                    if let Some(mut reply) = process_message_create(Some(&reply_name)) {
                        if let Some(args) = reply.argument_list() {
                            let tid = CefString::from(tab_id.as_str());
                            args.set_string(0, Some(&tid));
                            args.set_bool(1, if playing { 1 } else { 0 });
                        }
                        frame.send_process_message(ProcessId::BROWSER, Some(&mut reply));
                    }
                    1
                }
                MSG_PIP_CSS_ENTER => {
                    let _ = eval_js_string_in_frame(frame, JS_ENTER_PIP_VIDEO_FOCUS);
                    1
                }
                MSG_PIP_CSS_EXIT => {
                    let _ = eval_js_string_in_frame(frame, JS_EXIT_PIP_VIDEO_FOCUS);
                    1
                }
                MSG_PIP_TOGGLE_PLAY => {
                    let _ = eval_js_string_in_frame(frame, JS_TOGGLE_PLAY_VIDEO);
                    1
                }
                MSG_PIP_PAUSE => {
                    let _ = eval_js_string_in_frame(frame, JS_PAUSE_ALL_VIDEOS);
                    1
                }
                MSG_ASSISTANT_EXTRACT_CONTEXT => {
                    let turn_id = msg
                        .argument_list()
                        .filter(|a| a.size() > 0)
                        .map(|a| CefString::from(&a.string(0)).to_string())
                        .unwrap_or_default();
                    // Use the assistant's request/reply plumbing, not its broader DOM
                    // extraction. A selection request never reads the body or form values.
                    let script = if turn_id.starts_with("terminal:selection:") {
                        JS_TERMINAL_SELECTION
                    } else if turn_id.starts_with("terminal:read:") {
                        JS_TERMINAL_READ
                    } else {
                        JS_EXTRACT_PAGE_CONTEXT
                    };
                    let json = eval_js_string_in_frame(frame, script)
                        .unwrap_or_else(|| "{}".to_string());
                    let reply_name = CefString::from(MSG_ASSISTANT_CONTEXT_RESULT);
                    if let Some(mut reply) = process_message_create(Some(&reply_name)) {
                        if let Some(args) = reply.argument_list() {
                            let tid = CefString::from(turn_id.as_str());
                            let body = CefString::from(json.as_str());
                            args.set_string(0, Some(&tid));
                            args.set_string(1, Some(&body));
                        }
                        frame.send_process_message(ProcessId::BROWSER, Some(&mut reply));
                    }
                    1
                }
                MSG_ASSISTANT_EXEC_JS => {
                    let action_id = msg
                        .argument_list()
                        .filter(|a| a.size() > 0)
                        .map(|a| CefString::from(&a.string(0)).to_string())
                        .unwrap_or_default();
                    let code = msg
                        .argument_list()
                        .filter(|a| a.size() > 1)
                        .map(|a| CefString::from(&a.string(1)).to_string())
                        .unwrap_or_default();
                    let json = eval_js_string_in_frame(frame, &code)
                        .unwrap_or_else(|| r#"{"ok":false,"error":"JS execution failed"}"#.to_string());
                    let reply_name = CefString::from(MSG_ASSISTANT_EXEC_JS_RESULT);
                    if let Some(mut reply) = process_message_create(Some(&reply_name)) {
                        if let Some(args) = reply.argument_list() {
                            let aid = CefString::from(action_id.as_str());
                            let body = CefString::from(json.as_str());
                            args.set_string(0, Some(&aid));
                            args.set_string(1, Some(&body));
                        }
                        frame.send_process_message(ProcessId::BROWSER, Some(&mut reply));
                    }
                    1
                }
                _ => 0,
            }
        }
    }
}

const JS_TERMINAL_SELECTION: &str = r#"JSON.stringify({url: location.href,
  selection: document.activeElement?.matches('input, textarea') ? '' : String(window.getSelection() || '').slice(0, 16000)
})"#;
const JS_TERMINAL_READ: &str = r#"JSON.stringify({url: location.href,
  selection: document.activeElement?.matches('input, textarea') ? '' : String(window.getSelection() || '').slice(0, 16000),
  text: (document.body?.innerText || '').slice(0, 64000)
})"#;

fn eval_js_string_in_frame(frame: &Frame, code: &str) -> Option<String> {
    let ctx = frame.v8_context()?;
    if ctx.enter() == 0 {
        return None;
    }
    let cef_code = CefString::from(code);
    let cef_url = CefString::from("rowser://pip-internal");
    let mut retval: Option<V8Value> = None;
    let mut exception: Option<V8Exception> = None;
    let ok = ctx.eval(
        Some(&cef_code),
        Some(&cef_url),
        0,
        Some(&mut retval),
        Some(&mut exception),
    );
    let out = if ok != 0 {
        retval
            .as_ref()
            .filter(|v| v.is_string() != 0)
            .map(|v| CefString::from(&v.string_value()).to_string())
    } else {
        None
    };
    ctx.exit();
    out
}

wrap_v8_handler! {
    struct RowserV8Handler;

    impl V8Handler {
        fn execute(
            &self,
            _name: Option<&CefString>,
            _object: Option<&mut V8Value>,
            arguments: Option<&[Option<V8Value>]>,
            retval: Option<&mut Option<V8Value>>,
            _exception: Option<&mut CefString>,
        ) -> ::std::os::raw::c_int {
            let payload = arguments
                .and_then(|args| args.first())
                .and_then(|first| first.as_ref())
                .filter(|val| val.is_string() != 0)
                .map(|val| CefString::from(&val.string_value()).to_string());

            let Some(payload) = payload else {
                if let Some(out) = retval {
                    *out = v8_value_create_bool(0);
                }
                return 1;
            };

            let sent = if let Some(ctx) = v8_context_get_current_context()
                && let Some(frame) = ctx.frame()
            {
                let frame_url = CefString::from(&frame.url()).to_string();
                if frame_url.starts_with("rowser://") {
                    let msg_name = CefString::from(PROCESS_MSG_CMD);
                    if let Some(mut msg) = process_message_create(Some(&msg_name)) {
                        if let Some(args) = msg.argument_list() {
                            let cef_payload = CefString::from(payload.as_str());
                            args.set_string(0, Some(&cef_payload));
                        }
                        frame.send_process_message(ProcessId::BROWSER, Some(&mut msg));
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };

            if let Some(out) = retval {
                *out = v8_value_create_bool(if sent { 1 } else { 0 });
            }
            1
        }
    }
}
