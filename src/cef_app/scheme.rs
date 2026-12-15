use cef::*;
use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use crate::ui;

/// Registers the `rowser://` scheme handler factory on the global request context.
pub fn register_rowser_scheme_handler() {
    let scheme = CefString::from("rowser");
    let domain = CefString::from("");
    let mut factory = RowserSchemeHandlerFactory::new();
    register_scheme_handler_factory(Some(&scheme), Some(&domain), Some(&mut factory));
}

/// Returns the CEF scheme registration bitmask for the `rowser://` custom scheme.
pub fn rowser_scheme_options() -> i32 {
    (SchemeOptions::STANDARD.get_raw()
        | SchemeOptions::SECURE.get_raw()
        | SchemeOptions::DISPLAY_ISOLATED.get_raw()
        | SchemeOptions::CORS_ENABLED.get_raw()
        | SchemeOptions::FETCH_ENABLED.get_raw()) as i32
}

/// Strict CSP for the embedded terminal page (no inline scripts, no remote images/connections).
const CSP_TERMINAL: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src data:; connect-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

/// Defense-in-depth CSP for Rowser's built-in chrome UI HTML pages (blocks remote scripts,
/// network fetches/XHR/WebSockets, iframes, and form posts while permitting compiled-in
/// `rowser://` stylesheets/assets — e.g. `rowser://ui/skin.css` loaded from `rowser://github`,
/// `rowser://settings`, and `rowser://newtab` — plus favicons/avatars).
const CSP_CHROME_HTML: &str = "default-src 'none'; script-src 'self' rowser: 'unsafe-inline'; style-src 'self' rowser: 'unsafe-inline'; img-src 'self' rowser: https: http: data:; font-src 'self' rowser: data:; connect-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

fn csp_for_asset(path: &str, mime_type: &str) -> Option<&'static str> {
    if mime_type != "text/html" {
        return None;
    }
    if path == "/terminal" || path == "/ui/terminal.html" {
        Some(CSP_TERMINAL)
    } else {
        Some(CSP_CHROME_HTML)
    }
}

/// Extracts the logical asset path from a `rowser://` URL.
fn extract_asset_path(url: &str) -> String {
    let without_scheme = url
        .strip_prefix("rowser://")
        .or_else(|| url.strip_prefix("rowser:"))
        .unwrap_or(url);
    let without_query = without_scheme
        .split(['?', '#'])
        .next()
        .unwrap_or(without_scheme);
    let trimmed = without_query.trim_matches('/');
    if trimmed.is_empty() {
        "/newtab".to_string()
    } else {
        format!("/{trimmed}")
    }
}

wrap_scheme_handler_factory! {
    pub struct RowserSchemeHandlerFactory;

    impl SchemeHandlerFactory {
        fn create(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _scheme_name: Option<&CefString>,
            request: Option<&mut Request>,
        ) -> Option<ResourceHandler> {
            let url = request
                .map(|req| CefString::from(&req.url()).to_string())
                .unwrap_or_default();
            let path = extract_asset_path(&url);

            let (status, mime_type, cache_control, body): (i32, &'static str, &'static str, Cow<'static, [u8]>) =
                match ui::resolve_asset(&path) {
                    Some((mime, content)) => {
                        // Embedded binary assets are immutable for the lifetime of the process.
                        let cc = if mime == "text/css" || mime.starts_with("image/") {
                            "public, max-age=31536000, immutable"
                        } else {
                            "public, max-age=3600"
                        };
                        (200, mime, cc, Cow::Borrowed(content))
                    }
                    None => (
                        404,
                        "text/plain",
                        "no-store",
                        Cow::Owned(format!("Rowser asset not found: {path}").into_bytes()),
                    ),
                };

            let csp = csp_for_asset(&path, mime_type);
            Some(StaticResourceHandler::new(
                status,
                mime_type,
                cache_control,
                csp,
                body,
                Arc::new(Mutex::new(0)),
            ))
        }
    }
}

wrap_resource_handler! {
    struct StaticResourceHandler {
        status: i32,
        mime_type: &'static str,
        cache_control: &'static str,
        csp: Option<&'static str>,
        body: Cow<'static, [u8]>,
        offset: Arc<Mutex<usize>>,
    }

    impl ResourceHandler {
        fn open(
            &self,
            _request: Option<&mut Request>,
            handle_request: Option<&mut ::std::os::raw::c_int>,
            _callback: Option<&mut Callback>,
        ) -> ::std::os::raw::c_int {
            if let Some(flag) = handle_request {
                *flag = 1;
            }
            1
        }

        fn response_headers(
            &self,
            response: Option<&mut Response>,
            response_length: Option<&mut i64>,
            _redirect_url: Option<&mut CefString>,
        ) {
            if let Some(resp) = response {
                resp.set_status(self.status);
                let status_text = CefString::from(if self.status == 200 { "OK" } else { "Not Found" });
                resp.set_status_text(Some(&status_text));

                let mime = CefString::from(self.mime_type);
                resp.set_mime_type(Some(&mime));

                let charset = CefString::from("utf-8");
                resp.set_charset(Some(&charset));

                let k = CefString::from("Cache-Control");
                let v = CefString::from(self.cache_control);
                resp.set_header_by_name(Some(&k), Some(&v), 1);

                let nosniff_k = CefString::from("X-Content-Type-Options");
                let nosniff_v = CefString::from("nosniff");
                resp.set_header_by_name(Some(&nosniff_k), Some(&nosniff_v), 1);

                if let Some(policy) = self.csp {
                    let csp_k = CefString::from("Content-Security-Policy");
                    let csp_v = CefString::from(policy);
                    resp.set_header_by_name(Some(&csp_k), Some(&csp_v), 1);
                }
            }
            if let Some(len) = response_length {
                *len = self.body.len() as i64;
            }
        }

        fn read(
            &self,
            data_out: *mut u8,
            bytes_to_read: ::std::os::raw::c_int,
            bytes_read: Option<&mut ::std::os::raw::c_int>,
            _callback: Option<&mut ResourceReadCallback>,
        ) -> ::std::os::raw::c_int {
            if data_out.is_null() || bytes_to_read <= 0 {
                if let Some(out) = bytes_read {
                    *out = 0;
                }
                return 0;
            }

            let mut offset = self.offset.lock().expect("resource offset mutex poisoned");
            if *offset >= self.body.len() {
                if let Some(out) = bytes_read {
                    *out = 0;
                }
                return 0;
            }

            let remaining = self.body.len() - *offset;
            let to_copy = remaining.min(bytes_to_read as usize);
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.body.as_ptr().add(*offset),
                    data_out,
                    to_copy,
                );
            }
            *offset += to_copy;

            if let Some(out) = bytes_read {
                *out = to_copy as i32;
            }
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csp_allows_rowser_assets_across_internal_hosts() {
        let gh_csp = csp_for_asset("/github", "text/html").unwrap();
        let settings_csp = csp_for_asset("/settings", "text/html").unwrap();
        assert!(gh_csp.contains("style-src 'self' rowser: 'unsafe-inline'"));
        assert!(settings_csp.contains("img-src 'self' rowser:"));
        assert!(gh_csp.contains("connect-src 'none'"));

        let term_csp = csp_for_asset("/terminal", "text/html").unwrap();
        assert!(term_csp.contains("script-src 'self'"));
        assert!(!term_csp.contains("script-src 'self' rowser: 'unsafe-inline'"));

        assert_eq!(csp_for_asset("/ui/skin.css", "text/css"), None);
    }
}
