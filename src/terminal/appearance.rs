//! Import only display settings. The shell owns prompt configuration; never
//! evaluate rc files or run a command from a terminal profile here.
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};

/// Resolve themes, overrides and included config files using Ghostty itself.
/// Never block terminal startup or the CEF thread on the external helper.
pub fn load() -> Receiver<Value> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        if let Some(bin) = ghostty_binary()
            && let Ok(result) = Command::new(bin)
                .args(["+show-config", "--changes-only=false", "--no-pager"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
            && result.status.success()
            && let Some(options) = parse(&String::from_utf8_lossy(&result.stdout))
        {
            let _ = tx.send(options);
        }
    });
    rx
}

fn ghostty_binary() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"))
        .join("ghostty");
    let dirs = [
        config,
        home.join("Library/Application Support/com.mitchellh.ghostty"),
    ];
    let configured = dirs
        .iter()
        .any(|dir| dir.join("config.ghostty").is_file() || dir.join("config").is_file());
    match std::env::var("TERM_PROGRAM").as_deref() {
        Ok("ghostty") => (),
        Err(_) | Ok("") if configured => (), // Finder / desktop launch
        _ => return None,
    }
    #[cfg(target_os = "macos")]
    let paths = [
        PathBuf::from("/Applications/Ghostty.app/Contents/MacOS/ghostty"),
        home.join("Applications/Ghostty.app/Contents/MacOS/ghostty"),
    ];
    #[cfg(target_os = "linux")]
    let paths = [
        PathBuf::from("/usr/bin/ghostty"),
        PathBuf::from("/usr/local/bin/ghostty"),
    ];
    paths.into_iter().find(|p| p.is_file())
}

const ANSI: [&str; 16] = [
    "black",
    "red",
    "green",
    "yellow",
    "blue",
    "magenta",
    "cyan",
    "white",
    "brightBlack",
    "brightRed",
    "brightGreen",
    "brightYellow",
    "brightBlue",
    "brightMagenta",
    "brightCyan",
    "brightWhite",
];

fn color(s: &str) -> Option<Value> {
    let hex = s.trim().strip_prefix('#')?;
    (hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| json!(s.trim()))
}

fn parse(config: &str) -> Option<Value> {
    let mut theme = json!({});
    let mut options = json!({"drawBoldTextInBrightColors":false});
    let mut extended = vec![Value::Null; 240];
    for line in config.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "palette" => {
                let Some((index, c)) = value.split_once('=') else {
                    continue;
                };
                let (Ok(i), Some(c)) = (index.trim().parse::<u8>(), color(c)) else {
                    continue;
                };
                if i < 16 {
                    theme[ANSI[i as usize]] = c;
                } else {
                    extended[i as usize - 16] = c;
                }
            }
            "font-family" if !value.is_empty() && options.get("fontFamily").is_none() => {
                options["fontFamily"] = json!(value.trim_matches('"'));
            }
            "font-size" => {
                if let Ok(size) = value.parse::<f64>()
                    && (5.0..=96.0).contains(&size)
                {
                    options["fontSize"] = json!(size);
                }
            }
            "bold-color" => {
                options["drawBoldTextInBrightColors"] =
                    json!(value == "bright" || color(value).is_some())
            }
            "cursor-style" => match value {
                "bar" => options["cursorStyle"] = json!("bar"),
                "underline" => options["cursorStyle"] = json!("underline"),
                "block" => options["cursorStyle"] = json!("block"),
                _ => (),
            },
            "cursor-style-blink" if matches!(value, "true" | "false") => {
                options["cursorBlink"] = json!(value == "true")
            }
            key => {
                let name = match key {
                    "foreground" | "background" => key,
                    "cursor-color" => "cursor",
                    "cursor-text" => "cursorAccent",
                    "selection-foreground" => "selectionForeground",
                    "selection-background" => "selectionBackground",
                    _ => continue,
                };
                if let Some(c) = color(value) {
                    theme[name] = c;
                }
            }
        }
    }
    let fg = theme.get("foreground")?.clone();
    let bg = theme.get("background")?.clone();
    if extended.iter().all(Value::is_string) {
        theme["extendedAnsi"] = Value::Array(extended);
    }
    // Unset selection colors in Ghostty invert the foreground and background.
    let colors = theme.as_object_mut()?;
    colors.entry("cursor").or_insert(fg.clone());
    colors.entry("cursorAccent").or_insert(bg.clone());
    colors.entry("selectionBackground").or_insert(fg);
    colors.entry("selectionForeground").or_insert(bg);
    options["theme"] = theme;
    Some(options)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_only_display_options_and_preserves_ansi_indices() {
        let config = "background = #282c34\nforeground = #ffffff\npalette = 2=#b5bd68\npalette = 12=#7aa6da\nfont-family = MesloLGS Nerd Font Mono\nfont-size = 13\ncommand = ignored\nenv = ignored\n";
        let opts = parse(config).unwrap();
        assert_eq!(opts["theme"]["green"], "#b5bd68");
        assert_eq!(opts["theme"]["brightBlue"], "#7aa6da");
        assert_eq!(opts["theme"]["selectionForeground"], "#282c34");
        assert_eq!(opts["fontFamily"], "MesloLGS Nerd Font Mono");
        assert_eq!(opts["fontSize"], 13.0);
        assert_eq!(opts["drawBoldTextInBrightColors"], false);
        assert!(!opts.to_string().contains("ignored"));
    }

    #[test]
    fn invalid_or_partial_profiles_keep_the_builtin_theme() {
        assert!(parse("background = #zzzzzz\nforeground = #ffffff").is_none());
        assert!(parse("font-family = Mono").is_none());
    }
}
