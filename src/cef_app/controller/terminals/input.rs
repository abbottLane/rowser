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

pub(super) fn valid_click_at(
    x: i32,
    y: i32,
    button: Option<&str>,
    clicks: Option<u8>,
) -> bool {
    (0..=10000).contains(&x)
        && (0..=10000).contains(&y)
        && matches!(button, None | Some("left" | "right" | "middle"))
        && matches!(clicks, None | Some(1 | 2))
}

fn events(action: &Action) -> Option<Vec<(&'static str, Value)>> {
    match action {
        Action::Insert { text, .. } => Some(vec![("Input.insertText", json!({"text":text}))]),
        Action::ClickAt {
            x,
            y,
            button,
            clicks,
        } => {
            if !valid_click_at(*x, *y, button.as_deref(), *clicks) {
                return None;
            }
            let btn = button.as_deref().unwrap_or("left");
            let mask = match btn {
                "left" => 1,
                "right" => 2,
                "middle" => 4,
                _ => return None,
            };
            let count = clicks.unwrap_or(1);
            let mut seq = vec![(
                "Input.dispatchMouseEvent",
                json!({"type": "mouseMoved", "x": x, "y": y}),
            )];
            for c in 1..=count {
                seq.push((
                    "Input.dispatchMouseEvent",
                    json!({
                        "type": "mousePressed",
                        "x": x,
                        "y": y,
                        "button": btn,
                        "buttons": mask,
                        "clickCount": c
                    }),
                ));
                seq.push((
                    "Input.dispatchMouseEvent",
                    json!({
                        "type": "mouseReleased",
                        "x": x,
                        "y": y,
                        "button": btn,
                        "buttons": 0,
                        "clickCount": c
                    }),
                ));
            }
            Some(seq)
        }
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
    // Emulate page focus via DevTools so background/unfocused tabs (like Google Docs)
    // accept Input.insertText, Input.dispatchKeyEvent, and Input.dispatchMouseEvent
    // without stealing OS keyboard focus from the user's active terminal tab.
    let focus_params = CefString::from(r#"{"enabled":true}"#);
    if let Some(mut focus_args) =
        cef::parse_json(Some(&focus_params), JsonParserOptions::RFC).and_then(|v| v.dictionary())
    {
        let _ = host.execute_dev_tools_method(
            0,
            Some(&CefString::from("Emulation.setFocusEmulationEnabled")),
            Some(&mut focus_args),
        );
    }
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
                target: Some("ref".into()),
                key: key.into(),
            })
            .unwrap();
            assert_eq!(sequence.len(), 2);
            assert_eq!(sequence[0].1["code"], sequence[1].1["code"]);
            assert_eq!(sequence[1].1["type"], "keyUp");
            assert!(sequence[1].1.get("text").is_none());
        }
    }

    #[test]
    fn click_at_validates_bounds_and_emits_balanced_mouse_events() {
        assert!(!valid_click_at(-1, 10, None, None));
        assert!(!valid_click_at(10, 10001, None, None));
        assert!(!valid_click_at(10, 10, Some("back"), None));
        assert!(!valid_click_at(10, 10, None, Some(3)));
        let single = events(&Action::ClickAt {
            x: 120,
            y: 340,
            button: None,
            clicks: None,
        })
        .unwrap();
        assert_eq!(single.len(), 3);
        assert_eq!(single[0].1["type"], "mouseMoved");
        assert_eq!(single[1].1["type"], "mousePressed");
        assert_eq!(single[1].1["button"], "left");
        assert_eq!(single[2].1["type"], "mouseReleased");
        let dbl = events(&Action::ClickAt {
            x: 50,
            y: 60,
            button: Some("right".into()),
            clicks: Some(2),
        })
        .unwrap();
        assert_eq!(dbl.len(), 5);
        assert_eq!(dbl[3].1["clickCount"], 2);
        assert_eq!(dbl[4].1["button"], "right");
    }
}
