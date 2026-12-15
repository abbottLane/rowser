//! Page-local Chromium input, never OS key events, clipboard operations or
//! arbitrary protocol commands. Renderer must have validated and focused the ref.
use super::*;

// Chromium modifier bits: Control 2, Meta 4, Shift 8.
fn key_event(chord: &str) -> Option<Value> {
    let chord = chord.to_ascii_lowercase();
    let mut parts = chord.split('+').collect::<Vec<_>>();
    let key = parts.pop()?;
    let mut modifiers = 0;
    for part in parts {
        let bit = match part {
            "mod" => {
                if cfg!(target_os = "macos") {
                    4
                } else {
                    2
                }
            }
            "ctrl" | "control" => 2,
            "cmd" | "meta" => 4,
            "shift" => 8,
            _ => return None,
        };
        if modifiers & bit != 0 {
            return None;
        }
        modifiers |= bit;
    }
    if modifiers & 6 != 0 {
        if modifiers & 6 == 6
            || !matches!(key, "a" | "b" | "i" | "u" | "z")
            || (modifiers & 8 != 0 && key != "z")
        {
            return None;
        }
        let upper = key.to_ascii_uppercase();
        return Some(json!({"key": key, "code": format!("Key{upper}"),
            "windowsVirtualKeyCode": upper.as_bytes()[0], "modifiers": modifiers}));
    }
    let (name, vk) = match key {
        "enter" => ("Enter", 13),
        "escape" => ("Escape", 27),
        "tab" => ("Tab", 9),
        "backspace" => ("Backspace", 8),
        "delete" => ("Delete", 46),
        "space" => ("Space", 32),
        "arrowleft" => ("ArrowLeft", 37),
        "arrowup" => ("ArrowUp", 38),
        "arrowright" => ("ArrowRight", 39),
        "arrowdown" => ("ArrowDown", 40),
        "home" => ("Home", 36),
        "end" => ("End", 35),
        _ => return None,
    };
    Some(
        json!({"key": if name == "Space" { " " } else { name }, "code":name,
        "windowsVirtualKeyCode":vk, "modifiers":modifiers}),
    )
}

pub(super) fn valid_key(key: &str) -> bool {
    key.len() <= 32 && key_event(key).is_some()
}

fn events(action: &Action) -> Option<Vec<(&'static str, Value)>> {
    match action {
        Action::Insert { text, .. } => Some(vec![("Input.insertText", json!({"text":text}))]),
        Action::Press { key, .. } => {
            let mut up = key_event(key)?;
            let mut down = up.clone();
            up["type"] = json!("keyUp");
            down["type"] = json!("rawKeyDown");
            if let Some(code @ ("Space" | "Enter")) = up["code"].as_str() {
                down["type"] = json!("keyDown");
                down["text"] = json!(if code == "Space" { " " } else { "\r" });
            }
            Some(vec![
                ("Input.dispatchKeyEvent", down),
                ("Input.dispatchKeyEvent", up),
            ])
        }
        _ => None,
    }
}

pub(super) fn dispatch(browser: &Browser, action: &Action) -> Option<()> {
    let host = browser.host()?;
    for (method, params) in events(action)? {
        let text = CefString::from(params.to_string().as_str());
        let mut args = cef::parse_json(Some(&text), JsonParserOptions::RFC)?.dictionary()?;
        if host.execute_dev_tools_method(0, Some(&CefString::from(method)), Some(&mut args)) == 0 {
            return None;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_page_editing_shortcuts_and_balanced_keys() {
        for key in [
            "Cmd+V",
            "Ctrl+C",
            "Meta+L",
            "F12",
            "Ctrl+Shift+I",
            "Mod+Alt+B",
            "Shift+Shift+Tab",
            "Enter\nTab",
        ] {
            assert!(!valid_key(key), "{key}");
        }
        for key in ["Mod+B", "Shift+Tab", "Enter", "Cmd+Shift+Z", "ArrowDown"] {
            let sequence = events(&Action::Press {
                target: "ref".into(),
                key: key.into(),
            })
            .unwrap();
            assert_eq!(sequence.len(), 2);
            assert_eq!(sequence[0].1["code"], sequence[1].1["code"]);
            assert_eq!(sequence[1].1["type"], "keyUp");
            assert!(sequence[1].1.get("text").is_none());
        }
    }
}
