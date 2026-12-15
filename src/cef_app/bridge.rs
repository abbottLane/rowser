//! Page ↔ browser IPC bridge shared by the terminal agent pipeline.
//!
//! Provides:
//! - On-demand DOM/text/selection/interactive-element extraction (renderer IPC constants)
//! - In-process CEF DevTools `Page.captureScreenshot` observer
//! - A minimal base64 decoder for DevTools responses

use cef::*;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicI32, Ordering};

/// Browser -> renderer: extract active tab DOM text, selection, and interactive elements.
pub const MSG_PAGE_EXTRACT_CONTEXT: &str = "rowser_page_extract_context";
/// Renderer -> browser: JSON payload with extracted page context.
pub const MSG_PAGE_CONTEXT_RESULT: &str = "rowser_page_context_result";
/// Browser -> renderer: evaluate a fixed JS snippet (reserved for future agent use).
pub const MSG_PAGE_EXEC_JS: &str = "rowser_page_exec_js";
/// Renderer -> browser: JSON result of `MSG_PAGE_EXEC_JS`.
pub const MSG_PAGE_EXEC_JS_RESULT: &str = "rowser_page_exec_js_result";

/// Extracts a compact, LLM-friendly snapshot of the current page's visible text,
/// selection, scroll state, and interactive elements with usable CSS selectors.
pub const JS_EXTRACT_PAGE_CONTEXT: &str = r#"(function() {
  try {
    function cssPath(el) {
      if (!el || el.nodeType !== 1) return '';
      if (el.id) return '#' + CSS.escape(el.id);
      var parts = [];
      var cur = el;
      var depth = 0;
      while (cur && cur.nodeType === 1 && depth < 5) {
        var sel = cur.tagName.toLowerCase();
        var nameAttr = cur.getAttribute('name');
        var aria = cur.getAttribute('aria-label');
        if (nameAttr) {
          sel += '[name="' + nameAttr.replace(/"/g, '\\"') + '"]';
          parts.unshift(sel);
          break;
        }
        if (aria && aria.length < 48) {
          sel += '[aria-label="' + aria.replace(/"/g, '\\"') + '"]';
          parts.unshift(sel);
          break;
        }
        if (cur.parentElement) {
          var siblings = Array.prototype.filter.call(
            cur.parentElement.children,
            function(c) { return c.tagName === cur.tagName; }
          );
          if (siblings.length > 1) {
            sel += ':nth-of-type(' + (siblings.indexOf(cur) + 1) + ')';
          }
        }
        parts.unshift(sel);
        cur = cur.parentElement;
        depth++;
      }
      return parts.join(' > ');
    }

    function isVisible(el) {
      var r = el.getBoundingClientRect();
      if (r.width === 0 || r.height === 0) return false;
      var st = window.getComputedStyle(el);
      return st.display !== 'none' && st.visibility !== 'hidden' && st.opacity !== '0';
    }

    var text = '';
    if (document.body) {
      text = (document.body.innerText || '').replace(/\n{3,}/g, '\n\n').trim();
    }
    if (text.length > 16000) {
      text = text.slice(0, 16000) + '\n...[truncated]';
    }

    var selection = '';
    try { selection = String(window.getSelection() || '').trim().slice(0, 4000); } catch (e) {}

    var interactive = [];
    var nodes = document.querySelectorAll('a[href], button, input, textarea, select, [role="button"], [contenteditable="true"]');
    for (var i = 0; i < nodes.length && interactive.length < 60; i++) {
      var el = nodes[i];
      if (!isVisible(el)) continue;
      var tag = el.tagName.toLowerCase();
      var label = (el.innerText || el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('title') || el.getAttribute('value') || '').trim().replace(/\s+/g, ' ').slice(0, 80);
      var item = { tag: tag, selector: cssPath(el) };
      if (label) item.label = label;
      if (tag === 'a' && el.href) item.href = String(el.href).slice(0, 160);
      if (tag === 'input' || tag === 'textarea' || tag === 'select') {
        item.type = el.getAttribute('type') || tag;
        if (el.type !== 'password' && el.value) item.value = String(el.value).slice(0, 80);
      }
      interactive.push(item);
    }

    return JSON.stringify({
      url: location.href,
      title: document.title || '',
      selection: selection,
      scroll: {
        x: Math.round(window.scrollX || 0),
        y: Math.round(window.scrollY || 0),
        width: window.innerWidth || 0,
        height: window.innerHeight || 0,
        scrollHeight: document.documentElement ? document.documentElement.scrollHeight : 0
      },
      text: text,
      interactive: interactive
    });
  } catch (e) {
    return JSON.stringify({ url: location.href, title: document.title || '', error: String(e) });
  }
})()"#;

// Keep the encoded viewport in memory until the caller has rechecked its permissions.
type ViewportCallback = Box<dyn FnOnce(Option<String>) + Send>;

pub fn capture_viewport(browser: &Browser, callback: ViewportCallback) -> Option<Registration> {
    let host = browser.host()?;
    let target_msg_id = Arc::new(AtomicI32::new(0));
    let mut observer = ScreenshotObserver::new(
        target_msg_id.clone(),
        Arc::new(Mutex::new(Some(callback))),
    );
    let registration = host.add_dev_tools_message_observer(Some(&mut observer))?;
    // Page.captureScreenshot defaults to PNG; pass message_id=0 so CEF assigns a
    // monotonically increasing ID that can never collide with prior DevTools Input.* calls.
    let method = CefString::from("Page.captureScreenshot");
    let params_json = CefString::from(r#"{"format":"png","fromSurface":true}"#);
    let mut params = cef::parse_json(Some(&params_json), JsonParserOptions::RFC)
        .and_then(|v| v.dictionary());
    let assigned = host.execute_dev_tools_method(0, Some(&method), params.as_mut());
    if assigned == 0 {
        return None;
    }
    target_msg_id.store(assigned, Ordering::SeqCst);
    Some(registration)
}

// One-shot observer for `Page.captureScreenshot` via `execute_dev_tools_method`.
wrap_dev_tools_message_observer! {
    pub struct ScreenshotObserver {
        target_msg_id: Arc<std::sync::atomic::AtomicI32>,
        callback: Arc<Mutex<Option<ViewportCallback>>>,
    }

    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(
            &self,
            _browser: Option<&mut Browser>,
            message_id: ::std::os::raw::c_int,
            success: ::std::os::raw::c_int,
            result: Option<&[u8]>,
        ) {
            let target = self.target_msg_id.load(std::sync::atomic::Ordering::SeqCst);
            if target == 0 || message_id != target {
                return;
            }
            let cb = self.callback.lock().ok().and_then(|mut g| g.take());
            let Some(cb) = cb else { return };

            if success == 0 {
                cb(None);
                return;
            }
            let Some(bytes) = result else {
                cb(None);
                return;
            };
            let parsed: Option<serde_json::Value> = serde_json::from_slice(bytes).ok();
            let data = parsed
                .as_ref()
                .and_then(|v| v.get("data"))
                .and_then(|d| d.as_str());
            let Some(b64) = data else {
                cb(None);
                return;
            };
            cb(Some(b64.to_owned()));
        }
    }
}

