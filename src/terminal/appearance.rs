//! Import typography and cursor shape only. Rowser owns the terminal palette.
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};

/// Resolve includes with Ghostty, off the CEF thread. Never evaluate rc files.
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
        {
            let _ = tx.send(parse(&String::from_utf8_lossy(&result.stdout)));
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

fn parse(config: &str) -> Value {
    let mut options = json!({});
    for line in config.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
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
            "cursor-style" if matches!(value, "bar" | "underline" | "block") => {
                options["cursorStyle"] = json!(value);
            }
            "cursor-style-blink" if matches!(value, "true" | "false") => {
                options["cursorBlink"] = json!(value == "true");
            }
            _ => (),
        }
    }
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ghostty_cannot_replace_rowser_colors() {
        let config = "background = #282c34\nforeground = #ffffff\npalette = 2=#b5bd68\ncursor-color = #123456\nfont-family = MesloLGS Nerd Font Mono\nfont-size = 13\ncursor-style = bar\ncommand = ignored\nenv = ignored\n";
        assert_eq!(
            parse(config),
            json!({"fontFamily":"MesloLGS Nerd Font Mono", "fontSize":13.0, "cursorStyle":"bar"})
        );
        assert_eq!(parse("font-size = 0\nbold-color = bright"), json!({}));
    }
}
