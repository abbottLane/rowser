use std::borrow::Cow;
use std::sync::LazyLock;

// Match the target OS used by match_global_shortcut, including cross-builds.
// Format only built-in templates, before any user content or PTY output arrives.
pub fn shortcut_labels(text: &str) -> Cow<'_, str> {
    if !cfg!(target_os = "macos") {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.replace("Ctrl+Shift+", "⇧⌘")
            .replace("Ctrl+", "⌘")
            .replace("Alt+Left", "⌥←")
            .replace("Alt+Right", "⌥→")
            .replace("Alt+", "⌥"),
    )
}

// Cache the platform copy once, including labels in inline JS that redraws the UI.
static SIDEBAR_HTML: LazyLock<Cow<'static, str>> =
    LazyLock::new(|| shortcut_labels(include_str!("sidebar.html")));
static TOOLBAR_HTML: LazyLock<Cow<'static, str>> =
    LazyLock::new(|| shortcut_labels(include_str!("toolbar.html")));
static NEWTAB_HTML: LazyLock<Cow<'static, str>> =
    LazyLock::new(|| shortcut_labels(include_str!("newtab.html")));
static PIP_BAR_HTML: LazyLock<Cow<'static, str>> =
    LazyLock::new(|| shortcut_labels(include_str!("pip_bar.html")));
static SETTINGS_HTML: LazyLock<Cow<'static, str>> =
    LazyLock::new(|| shortcut_labels(include_str!("settings.html")));
static DOWNLOADS_HTML: LazyLock<Cow<'static, str>> =
    LazyLock::new(|| shortcut_labels(include_str!("downloads.html")));
static DOWNLOADS_POPUP_HTML: LazyLock<Cow<'static, str>> =
    LazyLock::new(|| shortcut_labels(include_str!("downloads_popup.html")));

pub const SKIN_CSS: &str = include_str!("skin.css");
pub const GITHUB_HTML: &str = include_str!("github.html");

pub const APP_ICON_64_PNG: &[u8] = include_bytes!("../../assets/icon-64.png");
pub const APP_ICON_128_PNG: &[u8] = include_bytes!("../../assets/icon-128.png");

/// Resolves a `rowser://` asset path to its `(mime_type, bytes)` pair.
pub fn resolve_asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    let without_fragment = path.split('#').next().unwrap_or(path);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    let trimmed = without_query.trim();
    let normalized = if trimmed.len() > 1 {
        trimmed.trim_end_matches('/')
    } else {
        trimmed
    };

    match normalized {
        "/terminal" => Some(("text/html", include_bytes!("terminal.html"))),
        "/terminal/terminal.js" => Some(("text/javascript", include_bytes!("terminal.js"))),
        "/terminal/xterm.js" => Some(("text/javascript", include_bytes!("vendor/xterm.js"))),
        "/terminal/addon-fit.js" => Some(("text/javascript", include_bytes!("vendor/addon-fit.js"))),
        "/terminal/addon-web-links.js" => Some((
            "text/javascript",
            include_bytes!("vendor/addon-web-links.js"),
        )),
        "/terminal/xterm.css" => Some(("text/css", include_bytes!("vendor/xterm.css"))),
        "/logo.png" | "logo.png" | "/ui/logo.png" | "ui/logo.png" | "/favicon.ico"
        | "favicon.ico" => Some(("image/png", APP_ICON_128_PNG)),
        "/terminal/skin.css" | "/skin.css" | "skin.css" | "/ui/skin.css" | "ui/skin.css" => {
            Some(("text/css", SKIN_CSS.as_bytes()))
        }
        "/sidebar.html" | "sidebar.html" | "/ui/sidebar.html" | "ui/sidebar.html" => {
            Some(("text/html", SIDEBAR_HTML.as_bytes()))
        }
        "/toolbar.html" | "toolbar.html" | "/ui/toolbar.html" | "ui/toolbar.html" => {
            Some(("text/html", TOOLBAR_HTML.as_bytes()))
        }
        "/pip_bar.html" | "pip_bar.html" | "/ui/pip_bar.html" | "ui/pip_bar.html" => {
            Some(("text/html", PIP_BAR_HTML.as_bytes()))
        }
        "/settings"
        | "settings"
        | "/settings.html"
        | "settings.html"
        | "/ui/settings.html"
        | "ui/settings.html" => Some(("text/html", SETTINGS_HTML.as_bytes())),
        "/downloads"
        | "downloads"
        | "/downloads.html"
        | "downloads.html"
        | "/ui/downloads.html"
        | "ui/downloads.html" => Some(("text/html", DOWNLOADS_HTML.as_bytes())),
        "/downloads_popup.html"
        | "downloads_popup.html"
        | "/ui/downloads_popup.html"
        | "ui/downloads_popup.html" => Some(("text/html", DOWNLOADS_POPUP_HTML.as_bytes())),
        "/github"
        | "github"
        | "/github.html"
        | "github.html"
        | "/ui/github.html"
        | "ui/github.html" => Some(("text/html", GITHUB_HTML.as_bytes())),
        "/newtab.html"
        | "newtab.html"
        | "/ui/newtab.html"
        | "ui/newtab.html"
        | "/newtab"
        | "newtab"
        | "/"
        | "" => Some(("text/html", NEWTAB_HTML.as_bytes())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_hints_follow_the_target_platform() {
        let mac = cfg!(target_os = "macos");
        for (path, linux_hint, mac_hint) in [
            ("/ui/sidebar.html", "Ctrl+2", "⌘2"),
            ("/ui/toolbar.html", "Ctrl+0", "⌘0"),
            ("/ui/toolbar.html", "Alt+Left", "⌥←"),
            ("/ui/pip_bar.html", "Ctrl+Shift+P", "⇧⌘P"),
            ("/newtab", "Ctrl+Shift+T", "⇧⌘T"),
            ("/settings", "Ctrl++ / Ctrl+-", "⌘+ / ⌘-"),
        ] {
            let (_, bytes) = resolve_asset(path).unwrap();
            let page = std::str::from_utf8(bytes).unwrap();
            assert!(
                page.contains(if mac { mac_hint } else { linux_hint }),
                "{path}"
            );
            assert!(!page.contains(if mac { "Ctrl+" } else { "⌘" }), "{path}");
        }
    }
}
