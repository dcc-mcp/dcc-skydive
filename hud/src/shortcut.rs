//! Speech and typed chord notation. Actual delivery stays behind the native input fence.
fn tokens(s: &str) -> Vec<String> {
    let mut s = s
        .to_ascii_lowercase()
        .replace("控制键", " ctrl ")
        .replace("换挡键", " shift ")
        .replace("徽标键", " win ")
        .replace("windows键", " win ")
        .replace("win键", " win ")
        .replace("视窗键", " win ")
        .replace("加上", " ")
        .replace("键盘", " ")
        .replace("加号", " plus ")
        .replace(['+', '加', '，', ',', '＋'], " ");
    for alias in [
        "control", "ctrl", "shift", "windows", "command", "alt", "win",
    ] {
        s = s.replace(alias, &format!(" {alias} "));
    }
    s.split_whitespace()
        .filter(|v| *v != "键" && *v != "pluskey")
        .map(|v| v.trim_end_matches('键').to_owned())
        .collect()
}

fn canonical(word: &str) -> Option<&str> {
    Some(match word {
        "control" | "ctrl" => "Ctrl",
        "shift" => "Shift",
        "option" | "alt" => "Alt",
        "win" | "windows" | "meta" => "Win",
        "command" | "cmd" | "⌘" => "Cmd",
        "回车" | "enter" | "return" => "Enter",
        "退格" | "backspace" => "Backspace",
        "删除" | "delete" | "del" => "Delete",
        "空格" | "space" => "Space",
        "退出" | "escape" | "esc" => "Escape",
        "制表" | "tab" => "Tab",
        "上" | "向上" | "上箭头" | "up" => "Up",
        "下" | "向下" | "下箭头" | "down" => "Down",
        "左" | "向左" | "左箭头" | "left" => "Left",
        "右" | "向右" | "右箭头" | "right" => "Right",
        "home" | "行首" => "Home",
        "end" | "行尾" => "End",
        "pageup" | "pgup" | "上一页" => "PageUp",
        "pagedown" | "pgdn" | "下一页" => "PageDown",
        "逗号" | "comma" => "comma",
        "句号" | "period" | "." => ".",
        "minus" | "减号" | "-" => "-",
        "plus" => "plus",
        "一" => "1",
        "二" => "2",
        "三" => "3",
        "四" => "4",
        "五" => "5",
        "六" => "6",
        "七" => "7",
        "八" => "8",
        "九" => "9",
        "零" => "0",
        w if w.len() == 1 && w.as_bytes()[0].is_ascii_alphanumeric() => w,
        w if w
            .strip_prefix('f')
            .and_then(|v| v.parse::<u8>().ok())
            .is_some_and(|v| (1..=12).contains(&v)) =>
        {
            w
        }
        w if w
            .strip_prefix("numpad")
            .is_some_and(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_digit()) =>
        {
            w
        }
        _ => return None,
    })
}
pub fn is_modifier(key: &str) -> bool {
    matches!(key, "Ctrl" | "Shift" | "Alt" | "Win" | "Cmd")
}
pub fn chord(raw: &str) -> Option<Vec<String>> {
    let words = tokens(raw);
    let (key, mods) = words.split_last()?;
    let mut result = Vec::new();
    for m in mods {
        let name = canonical(m)?;
        if !is_modifier(name) || result.iter().any(|v| v == name) {
            return None;
        }
        result.push(name.to_owned());
    }
    let key = canonical(key)?;
    if is_modifier(key) || result.len() > 4 {
        return None;
    }
    let has = |s: &str| result.iter().any(|m| m == s);
    // OS task switching, session controls and elevated surfaces are not exact-window commands.
    if (has("Alt") && matches!(key, "Tab" | "Escape" | "f4"))
        || (has("Ctrl") && matches!(key, "Escape" | "f4" | "w"))
        || (has("Alt") && has("Ctrl") && key == "Delete")
        || (has("Win")
            && matches!(
                key,
                "l" | "r"
                    | "x"
                    | "d"
                    | "m"
                    | "Tab"
                    | "e"
                    | "u"
                    | "i"
                    | "s"
                    | "v"
                    | "p"
                    | "Space"
                    | "Left"
                    | "Right"
                    | "Up"
                    | "Down"
            ))
        || (has("Cmd") && matches!(key, "Space" | "Tab" | "q" | "w"))
    {
        return None;
    }
    result.push(key.into());
    Some(result)
}

pub fn sequence(s: &str) -> Option<Vec<String>> {
    let s = s
        .replace("然后", ",")
        .replace("接着", ",")
        .replace("，", ",")
        .replace(" then ", ",");
    let seq = s
        .split(',')
        .map(|step| chord(step).map(|v| v.join("+")))
        .collect::<Option<Vec<_>>>()?;
    (2..=12).contains(&seq.len()).then_some(seq)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modifier_combinations() {
        for (heard, keys) in [
            ("shift加a", "Shift+a"),
            ("shift tab", "Shift+Tab"),
            ("Control + Shift + S", "Ctrl+Shift+s"),
            ("Windows键加Shift加F9", "Win+Shift+f9"),
            ("Ctrl+Alt+Shift+Win+F8", "Ctrl+Alt+Shift+Win+f8"),
            ("Ctrl 加 右箭头", "Ctrl+Right"),
            ("ctrl shift 加号", "Ctrl+Shift+plus"),
            ("numpad2", "numpad2"),
        ] {
            assert_eq!(chord(heard).unwrap().join("+"), keys, "{heard}")
        }
        for x in [
            "Ctrl Ctrl A",
            "alt f4",
            "win+r",
            "Win L",
            "alt tab",
            "ctrl alt delete",
            "shift",
            "a c",
        ] {
            assert_eq!(chord(x), None)
        }
        assert_eq!(
            sequence("ctrl a 然后 shift end").unwrap(),
            ["Ctrl+a", "Shift+End"]
        );
    }
}
