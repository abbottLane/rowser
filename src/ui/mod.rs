pub const SKIN_CSS: &str = include_str!("skin.css");
pub const SIDEBAR_HTML: &str = include_str!("sidebar.html");
pub const TOOLBAR_HTML: &str = include_str!("toolbar.html");
pub const NEWTAB_HTML: &str = include_str!("newtab.html");
pub const PIP_BAR_HTML: &str = include_str!("pip_bar.html");
pub const SETTINGS_HTML: &str = include_str!("settings.html");

/// Resolves a `rowser://` asset path to its `(mime_type, body)` pair.
pub fn resolve_asset(path: &str) -> Option<(&'static str, &'static str)> {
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
        "/skin.css" | "skin.css" | "/ui/skin.css" | "ui/skin.css" => {
            Some(("text/css", SKIN_CSS))
        }
        "/sidebar.html" | "sidebar.html" | "/ui/sidebar.html" | "ui/sidebar.html" => {
            Some(("text/html", SIDEBAR_HTML))
        }
        "/toolbar.html" | "toolbar.html" | "/ui/toolbar.html" | "ui/toolbar.html" => {
            Some(("text/html", TOOLBAR_HTML))
        }
        "/pip_bar.html" | "pip_bar.html" | "/ui/pip_bar.html" | "ui/pip_bar.html" => {
            Some(("text/html", PIP_BAR_HTML))
        }
        "/settings"
        | "settings"
        | "/settings.html"
        | "settings.html"
        | "/ui/settings.html"
        | "ui/settings.html" => Some(("text/html", SETTINGS_HTML)),
        "/newtab.html"
        | "newtab.html"
        | "/ui/newtab.html"
        | "ui/newtab.html"
        | "/newtab"
        | "newtab"
        | "/"
        | "" => Some(("text/html", NEWTAB_HTML)),
        _ => None,
    }
}
