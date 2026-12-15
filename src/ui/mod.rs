pub const SKIN_CSS: &str = include_str!("skin.css");
pub const SIDEBAR_HTML: &str = include_str!("sidebar.html");
pub const TOOLBAR_HTML: &str = include_str!("toolbar.html");
pub const NEWTAB_HTML: &str = include_str!("newtab.html");
pub const PIP_BAR_HTML: &str = include_str!("pip_bar.html");
pub const SETTINGS_HTML: &str = include_str!("settings.html");
pub const GITHUB_HTML: &str = include_str!("github.html");
pub const ASSISTANT_HTML: &str = include_str!("assistant.html");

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
        "/assistant"
        | "assistant"
        | "/assistant.html"
        | "assistant.html"
        | "/ui/assistant.html"
        | "ui/assistant.html" => Some(("text/html", ASSISTANT_HTML.as_bytes())),
        "/settings"
        | "settings"
        | "/settings.html"
        | "settings.html"
        | "/ui/settings.html"
        | "ui/settings.html" => Some(("text/html", SETTINGS_HTML.as_bytes())),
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
