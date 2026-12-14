//! Screen-share source picker (macOS).
//!
//! Alloy-style CEF has no getDisplayMedia picker: an approved request always captures the
//! entire main screen. CEF does honor an explicit source for desktop-capture getUserMedia
//! (`chromeMediaSource: 'desktop'`, `chromeMediaSourceId: 'screen:<display>:0'` /
//! `'window:<CGWindowID>:0'`), so web pages get a `getDisplayMedia` that first asks Rowser
//! which source to share (toolbar prompt), then captures exactly that source.
//!
//! Flow: page calls getDisplayMedia -> renderer sends MSG_PICK_DISPLAY_SOURCE -> browser
//! lists sources and shows the prompt -> user picks -> browser replies
//! MSG_DISPLAY_SOURCE_PICKED (source id, or "" when cancelled) and pre-approves that tab's
//! follow-up desktop-capture request -> page calls getUserMedia with the chosen source.

pub use crate::model::ShareSource as DisplaySource;

pub const MSG_PICK_DISPLAY_SOURCE: &str = "rowser_pick_display_source";
pub const MSG_DISPLAY_SOURCE_PICKED: &str = "rowser_display_source_picked";

/// True for ids this picker produced (guards against arbitrary strings from the UI).
pub fn is_valid_source_id(id: &str) -> bool {
    let mut parts = id.split(':');
    matches!(parts.next(), Some("screen" | "window"))
        && parts.next().is_some_and(|n| n.parse::<i64>().is_ok())
        && parts.next() == Some("0")
        && parts.next().is_none()
}

/// Installed into each web page's main world before page scripts run.
#[cfg(target_os = "macos")]
const JS_GET_DISPLAY_MEDIA_WRAPPER: &str = r#"(function () {
  var pick = window.__rowserPickDisplaySource;
  try { delete window.__rowserPickDisplaySource; } catch (_) {}
  var md = navigator.mediaDevices;
  if (typeof pick !== 'function' || !md || typeof md.getDisplayMedia !== 'function') return;
  var getUserMedia = md.getUserMedia.bind(md);
  function getDisplayMedia(constraints) {
    return new Promise(function (resolve, reject) {
      pick(function (sourceId) {
        if (!sourceId) {
          reject(new DOMException('Permission denied', 'NotAllowedError'));
          return;
        }
        var video = { mandatory: { chromeMediaSource: 'desktop', chromeMediaSourceId: sourceId,
                                   maxFrameRate: 30, maxWidth: 7680, maxHeight: 4320 } };
        getUserMedia({ audio: false, video: video }).then(resolve, reject);
      });
    });
  }
  try {
    Object.defineProperty(md, 'getDisplayMedia', { value: getDisplayMedia, configurable: true, writable: true });
  } catch (_) {
    md.getDisplayMedia = getDisplayMedia;
  }
})();"#;

// ---------------------------------------------------------------------------
// Renderer process
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod renderer {
    use super::{JS_GET_DISPLAY_MEDIA_WRAPPER, MSG_DISPLAY_SOURCE_PICKED, MSG_PICK_DISPLAY_SOURCE};
    use cef::*;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    thread_local! {
        /// Pending picks in this renderer: request id -> (page context, JS callback).
        static PENDING: RefCell<HashMap<i32, (V8Context, V8Value)>> = RefCell::new(HashMap::new());
        static NEXT_ID: Cell<i32> = const { Cell::new(1) };
    }

    wrap_v8_handler! {
        struct PickDisplaySourceHandler;

        impl V8Handler {
            fn execute(
                &self,
                _name: Option<&CefString>,
                _object: Option<&mut V8Value>,
                arguments: Option<&[Option<V8Value>]>,
                _retval: Option<&mut Option<V8Value>>,
                _exception: Option<&mut CefString>,
            ) -> ::std::os::raw::c_int {
                let callback = arguments
                    .and_then(|args| args.first())
                    .and_then(|first| first.clone())
                    .filter(|val| val.is_function() != 0);
                let (Some(callback), Some(context)) = (callback, v8_context_get_current_context())
                else {
                    return 1;
                };
                let Some(frame) = context.frame() else { return 1 };
                let id = NEXT_ID.with(|n| {
                    let id = n.get();
                    n.set(id.wrapping_add(1).max(1));
                    id
                });
                PENDING.with(|p| p.borrow_mut().insert(id, (context, callback)));
                let name = CefString::from(MSG_PICK_DISPLAY_SOURCE);
                if let Some(mut msg) = process_message_create(Some(&name)) {
                    if let Some(args) = msg.argument_list() {
                        args.set_int(0, id);
                    }
                    frame.send_process_message(ProcessId::BROWSER, Some(&mut msg));
                }
                1
            }
        }
    }

    /// Replaces `navigator.mediaDevices.getDisplayMedia` in http(s) pages.
    pub fn install(frame: &Frame, context: &V8Context) {
        let url = CefString::from(&frame.url()).to_string();
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        let Some(global) = context.global() else {
            return;
        };
        let name = CefString::from("__rowserPickDisplaySource");
        let mut handler = PickDisplaySourceHandler::new();
        let Some(mut func) = v8_value_create_function(Some(&name), Some(&mut handler)) else {
            return;
        };
        global.set_value_bykey(Some(&name), Some(&mut func), V8Propertyattribute::default());
        if context.enter() == 0 {
            return;
        }
        let code = CefString::from(JS_GET_DISPLAY_MEDIA_WRAPPER);
        let script_url = CefString::from("rowser://display-share");
        let mut retval = None;
        let mut exception = None;
        context.eval(
            Some(&code),
            Some(&script_url),
            0,
            Some(&mut retval),
            Some(&mut exception),
        );
        context.exit();
    }

    /// Handles the browser's answer; returns true if `message` was a pick result.
    pub fn handle_message(message: &ProcessMessage) -> bool {
        if CefString::from(&message.name()).to_string() != MSG_DISPLAY_SOURCE_PICKED {
            return false;
        }
        let Some(args) = message.argument_list() else {
            return true;
        };
        let id = args.int(0);
        let source = CefString::from(&args.string(1)).to_string();
        let Some((context, callback)) = PENDING.with(|p| p.borrow_mut().remove(&id)) else {
            return true;
        };
        if context.is_valid() == 0 || context.enter() == 0 {
            return true;
        }
        let value = CefString::from(source.as_str());
        let arg = v8_value_create_string(Some(&value));
        callback.execute_function(None, Some(&[arg]));
        context.exit();
        true
    }
}

#[cfg(target_os = "macos")]
pub use renderer::{handle_message as handle_renderer_message, install as install_in_page};

/// Sends the user's choice (or "" for cancel) back to the page that asked.
pub fn reply_to_page(frame: &cef::Frame, request_id: i32, source_id: &str) {
    use cef::*;
    let name = CefString::from(MSG_DISPLAY_SOURCE_PICKED);
    if let Some(mut msg) = process_message_create(Some(&name)) {
        if let Some(args) = msg.argument_list() {
            args.set_int(0, request_id);
            let source = CefString::from(source_id);
            args.set_string(1, Some(&source));
        }
        frame.send_process_message(ProcessId::RENDERER, Some(&mut msg));
    }
}

// ---------------------------------------------------------------------------
// Browser process: shareable sources
// ---------------------------------------------------------------------------

/// Displays, Rowser's own window, then other apps' on-screen windows.
/// `rowser_window` is the CGWindowID of Rowser's main window, if known.
#[cfg(target_os = "macos")]
pub fn list_sources(rowser_window: Option<u32>) -> Vec<DisplaySource> {
    let mut sources = macos::displays();
    if let Some(id) = rowser_window {
        sources.push(DisplaySource {
            id: format!("window:{id}:0"),
            label: "Rowser window".to_string(),
            kind: "browser".to_string(),
        });
    }
    sources.extend(macos::other_windows(rowser_window));
    sources
}

/// CGWindowID of the window containing a browser's native view.
#[cfg(target_os = "macos")]
pub fn window_number_for_browser(browser: &cef::Browser) -> Option<u32> {
    use cef::*;
    let view = browser.host()?.window_handle();
    if view.is_null() {
        return None;
    }
    unsafe {
        let view: &objc2::runtime::AnyObject = &*(view as *const objc2::runtime::AnyObject);
        let window: *mut objc2::runtime::AnyObject = objc2::msg_send![view, window];
        let window = window.as_ref()?;
        let number: isize = objc2::msg_send![window, windowNumber];
        u32::try_from(number).ok().filter(|n| *n > 0)
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::DisplaySource;
    use std::ffi::c_void;

    type CFTypeRef = *const c_void;
    type CFArrayRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFNumberRef = *const c_void;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct CGRect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGMainDisplayID() -> u32;
        fn CGDisplayIsBuiltin(display: u32) -> u32;
        fn CGDisplayPixelsWide(display: u32) -> usize;
        fn CGDisplayPixelsHigh(display: u32) -> usize;
        fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> CFArrayRef;
        fn CGRectMakeWithDictionaryRepresentation(dict: CFDictionaryRef, rect: *mut CGRect)
        -> bool;
        static kCGWindowNumber: CFStringRef;
        static kCGWindowOwnerPID: CFStringRef;
        static kCGWindowOwnerName: CFStringRef;
        static kCGWindowName: CFStringRef;
        static kCGWindowLayer: CFStringRef;
        static kCGWindowBounds: CFStringRef;
        static kCGWindowAlpha: CFStringRef;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFArrayGetCount(array: CFArrayRef) -> isize;
        fn CFArrayGetValueAtIndex(array: CFArrayRef, index: isize) -> CFTypeRef;
        fn CFDictionaryGetValue(dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
        fn CFNumberGetValue(number: CFNumberRef, kind: isize, out: *mut c_void) -> bool;
        fn CFStringGetCString(s: CFStringRef, buf: *mut u8, len: isize, encoding: u32) -> bool;
        fn CFRelease(cf: CFTypeRef);
    }

    const ON_SCREEN_ONLY: u32 = 1 << 0;
    const EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
    const CF_NUMBER_SINT64: isize = 4;
    const CF_NUMBER_FLOAT64: isize = 6;
    const UTF8: u32 = 0x0800_0100;
    const MAX_WINDOWS: usize = 30;
    /// System UI that shows up as normal windows but is not worth sharing.
    const SYSTEM_OWNERS: &[&str] = &[
        "Window Server",
        "Dock",
        "Control Center",
        "Notification Center",
        "universalAccessAuthWarn",
        "CoreServicesUIAgent",
        "UserNotificationCenter",
        "SecurityAgent",
        "Screenshot",
    ];

    pub fn displays() -> Vec<DisplaySource> {
        let mut ids = [0u32; 16];
        let mut count = 0u32;
        if unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) } != 0 {
            return vec![entire_desktop()];
        }
        let main = unsafe { CGMainDisplayID() };
        let mut list: Vec<u32> = ids[..count as usize].to_vec();
        list.sort_by_key(|&id| id != main); // main display first
        let multiple = list.len() > 1;
        let mut external = 0;
        let mut out: Vec<DisplaySource> = list
            .into_iter()
            .map(|id| {
                let (w, h) = unsafe { (CGDisplayPixelsWide(id), CGDisplayPixelsHigh(id)) };
                let name = if unsafe { CGDisplayIsBuiltin(id) } != 0 {
                    "Built-in display".to_string()
                } else {
                    external += 1;
                    if external == 1 {
                        "External display".to_string()
                    } else {
                        format!("External display {external}")
                    }
                };
                DisplaySource {
                    id: format!("screen:{id}:0"),
                    label: if multiple {
                        format!("Entire screen — {name} ({w}×{h})")
                    } else {
                        "Entire screen".to_string()
                    },
                    kind: "screen".to_string(),
                }
            })
            .collect();
        if out.is_empty() {
            out.push(entire_desktop());
        }
        out
    }

    fn entire_desktop() -> DisplaySource {
        DisplaySource {
            id: "screen:-1:0".into(),
            label: "Entire screen".into(),
            kind: "screen".into(),
        }
    }

    unsafe fn number(dict: CFDictionaryRef, key: CFStringRef) -> Option<i64> {
        let value = unsafe { CFDictionaryGetValue(dict, key) };
        let mut out = 0i64;
        (!value.is_null()
            && unsafe { CFNumberGetValue(value, CF_NUMBER_SINT64, (&mut out as *mut i64).cast()) })
        .then_some(out)
    }

    unsafe fn float(dict: CFDictionaryRef, key: CFStringRef) -> Option<f64> {
        let value = unsafe { CFDictionaryGetValue(dict, key) };
        let mut out = 0f64;
        (!value.is_null()
            && unsafe { CFNumberGetValue(value, CF_NUMBER_FLOAT64, (&mut out as *mut f64).cast()) })
        .then_some(out)
    }

    unsafe fn string(dict: CFDictionaryRef, key: CFStringRef) -> String {
        let value = unsafe { CFDictionaryGetValue(dict, key) };
        if value.is_null() {
            return String::new();
        }
        let mut buf = [0u8; 512];
        if !unsafe { CFStringGetCString(value, buf.as_mut_ptr(), buf.len() as isize, UTF8) } {
            return String::new();
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).trim().to_string()
    }

    /// Normal (layer 0), visible, reasonably sized windows of other apps, front to back.
    pub fn other_windows(rowser_window: Option<u32>) -> Vec<DisplaySource> {
        let own_pid = std::process::id() as i64;
        let mut out = Vec::new();
        unsafe {
            let list = CGWindowListCopyWindowInfo(ON_SCREEN_ONLY | EXCLUDE_DESKTOP_ELEMENTS, 0);
            if list.is_null() {
                return out;
            }
            for i in 0..CFArrayGetCount(list) {
                let dict = CFArrayGetValueAtIndex(list, i);
                let (Some(id), Some(pid), Some(layer)) = (
                    number(dict, kCGWindowNumber),
                    number(dict, kCGWindowOwnerPID),
                    number(dict, kCGWindowLayer),
                ) else {
                    continue;
                };
                if layer != 0 || pid == own_pid || Some(id as u32) == rowser_window {
                    continue;
                }
                if float(dict, kCGWindowAlpha).is_some_and(|a| a <= 0.0) {
                    continue;
                }
                let mut bounds = CGRect::default();
                let bounds_dict = CFDictionaryGetValue(dict, kCGWindowBounds);
                if bounds_dict.is_null()
                    || !CGRectMakeWithDictionaryRepresentation(bounds_dict, &mut bounds)
                    || bounds.w < 120.0
                    || bounds.h < 80.0
                {
                    continue;
                }
                let owner = string(dict, kCGWindowOwnerName);
                if owner.is_empty() || SYSTEM_OWNERS.contains(&owner.as_str()) {
                    continue;
                }
                let title = string(dict, kCGWindowName);
                let label = if title.is_empty() {
                    owner
                } else {
                    format!("{owner} — {title}")
                };
                out.push(DisplaySource {
                    id: format!("window:{id}:0"),
                    label,
                    kind: "window".into(),
                });
                if out.len() >= MAX_WINDOWS {
                    break;
                }
            }
            CFRelease(list);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::is_valid_source_id;

    #[test]
    fn only_picker_source_ids_are_accepted() {
        assert!(is_valid_source_id("screen:1:0"));
        assert!(is_valid_source_id("screen:-1:0"));
        assert!(is_valid_source_id("window:4242:0"));
        assert!(!is_valid_source_id("window:4242"));
        assert!(!is_valid_source_id("window:abc:0"));
        assert!(!is_valid_source_id("web-contents-media-stream://1:2"));
        assert!(!is_valid_source_id("screen:1:0:extra"));
        assert!(!is_valid_source_id(""));
    }
}
