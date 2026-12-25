//! Keyboard capability vocabulary shared by the CLI, model planner and speech UI.
//! The pinned driver catalog describes syntax. It grants no native input.
// i18n-allow-file: keyboard shortcut parsing lexicon
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

#[derive(Deserialize, Serialize)]
pub struct Binding {
    pub name: String,
    pub aliases: Vec<String>,
}
impl Binding {
    fn matches(&self, word: &str) -> bool {
        self.name.eq_ignore_ascii_case(word)
            || self.aliases.iter().any(|s| s.eq_ignore_ascii_case(word))
    }
}
#[derive(Deserialize, Serialize)]
pub struct Catalog {
    pub keys: Vec<Binding>,
    pub modifiers: Vec<Binding>,
    pub schema: String,
    pub layout: String,
    pub scope: String,
    pub sequence_max_modifiers: usize,
}
pub static WINDOWS: LazyLock<Catalog> = LazyLock::new(|| {
    serde_json::from_str(include_str!("windows-keyboard.json")).expect("pinned keyboard catalog")
});

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct Chord {
    pub keys: Vec<String>,
    pub reserved: bool,
}

fn translate(word: &str) -> &str {
    match word {
        "命令" | "⌘" => "cmd",
        "视窗" | "徽标" => "win",
        "控制" => "ctrl",
        "换挡" | "上档" => "shift",
        "选项" => "alt",
        "左控制" => "lctrl",
        "右控制" => "rctrl",
        "左换挡" => "lshift",
        "右换挡" => "rshift",
        "删除" => "delete",
        "插入" => "insert",
        "回车" | "回车键" => "enter",
        "退格" => "backspace",
        "退出" | "取消" => "escape",
        "空格" => "space",
        "制表" => "tab",
        "打印屏幕" | "截屏" => "printscreen",
        "上" | "向上" | "上箭头" => "up",
        "下" | "向下" | "下箭头" => "down",
        "左" | "向左" | "左箭头" => "left",
        "右" | "向右" | "右箭头" => "right",
        "行首" => "home",
        "行尾" => "end",
        "上一页" | "向上翻页" => "pageup",
        "下一页" | "向下翻页" => "pagedown",
        "逗号" => "comma",
        "句号" | "点" => "period",
        "减号" => "minus",
        "加号" => "plus",
        "等号" => "equal",
        "分号" => "semicolon",
        "斜杠" => "slash",
        "反斜杠" => "backslash",
        "左方括号" | "左中括号" => "bracketleft",
        "右方括号" | "右中括号" => "bracketright",
        "单引号" => "quote",
        "反引号" => "backquote",
        "大小写锁定" => "capslock",
        "数字锁定" => "numlock",
        "滚动锁定" => "scrolllock",
        "菜单" => "contextmenu",
        "小键盘回车" => "numpadenter",
        "小键盘加号" => "numpadadd",
        "小键盘减号" => "numpadsubtract",
        "小键盘乘号" => "numpadmultiply",
        "小键盘除号" => "numpaddivide",
        "小键盘小数点" => "numpaddecimal",
        "音量加" => "volumeup",
        "音量减" => "volumedown",
        "静音" => "volumemute",
        "播放暂停" => "mediaplaypause",
        "零" | "zero" => "0",
        "一" | "one" => "1",
        "二" | "two" => "2",
        "三" | "three" => "3",
        "四" | "four" => "4",
        "五" | "five" => "5",
        "六" | "six" => "6",
        "七" | "seven" => "7",
        "八" | "eight" => "8",
        "九" | "nine" => "9",
        other => other,
    }
}

fn tokens(s: &str) -> Vec<String> {
    let mut text = s
        .trim()
        .to_lowercase()
        .replace('⌘', " cmd ")
        .replace('⌃', " ctrl ")
        .replace('⇧', " shift ")
        .replace('⌥', " alt ")
        .replace("控制键", " ctrl ")
        .replace("徽标键", " win ")
        .replace("换挡键", " shift ")
        .replace("windows", "win")
        .replace("command", "cmd")
        .replace("右 ", "右")
        .replace("左 ", "左")
        .replace("page up", "pageup")
        .replace("page down", "pagedown")
        .replace("print screen", "printscreen")
        .replace("caps lock", "capslock")
        .replace("num lock", "numlock")
        .replace("scroll lock", "scrolllock")
        .replace("num pad ", "numpad")
        .replace("numpad ", "numpad")
        .replace("numpad+", "numpadadd")
        .replace("小键盘加号", "numpadadd")
        .replace("音量加", "volumeup")
        .replace("加号", "plus")
        .replace("加上", "+")
        .replace('＋', "+")
        .replace("加", "+");
    for (from, to) in [
        ("left ctrl", "lctrl"),
        ("right ctrl", "rctrl"),
        ("left shift", "lshift"),
        ("right shift", "rshift"),
        ("left alt", "lalt"),
        ("right alt", "ralt"),
        ("left win", "win"),
        ("right win", "rwin"),
        ("左ctrl", "lctrl"),
        ("右ctrl", "rctrl"),
        ("左shift", "lshift"),
        ("右shift", "rshift"),
        ("左alt", "lalt"),
        ("右alt", "ralt"),
        ("右win", "rwin"),
    ] {
        text = text.replace(from, to);
    }
    for (i, d) in "零一二三四五六七八九".chars().enumerate() {
        text = text.replace(&format!("小键盘{d}"), &format!("numpad{i}"));
    }
    text = text.replace("小键盘 ", "小键盘");
    for n in 0..10 {
        text = text.replace(&format!("小键盘{n}"), &format!("numpad{n}"));
    }
    if text.ends_with("++") {
        text.pop();
        text.push_str("plus");
    }
    if text == "+" {
        text = "plus".into()
    }
    if text.contains("++") || text.starts_with('+') || text.ends_with('+') {
        return vec![];
    }
    let mut words = Vec::new();
    let clean = text.replace(['+', '，'], " ");
    let mut it = clean.split_whitespace().peekable();
    while let Some(part) = it.next() {
        let part = part.trim_end_matches('键');
        if part.is_empty() {
            continue;
        }
        if part == "plus" && it.peek().is_some() {
            continue;
        }
        if part == "f" && it.peek().is_some_and(|v| v.parse::<u8>().is_ok()) {
            words.push(format!("f{}", it.next().unwrap()));
            continue;
        }
        words.push(translate(part).to_owned());
    }
    words
}

fn family(key: &str) -> &str {
    match key {
        "RCtrl" | "LCtrl" => "Ctrl",
        "RShift" | "LShift" => "Shift",
        "LAlt" | "RAlt" => "Alt",
        "RWin" | "Cmd" => "Win",
        other => other,
    }
}
pub fn modifiers(raw: &str) -> Option<Vec<String>> {
    canonical_modifiers(&tokens(raw))
}
fn canonical_modifiers(words: &[String]) -> Option<Vec<String>> {
    let mut keys: Vec<String> = Vec::new();
    for word in words {
        let entry = WINDOWS.modifiers.iter().find(|m| m.matches(word))?;
        let name = if word == "cmd" { "Cmd" } else { &entry.name };
        if keys.iter().any(|k| family(k) == family(name)) {
            return None;
        }
        keys.push(name.to_owned());
    }
    (keys.len() <= WINDOWS.sequence_max_modifiers).then_some(keys)
}

/// Parse and classify without activating a window or contacting a model.
pub fn describe(raw: &str) -> Option<Chord> {
    if raw.len() > 320 || raw.chars().any(char::is_control) {
        return None;
    }
    let words = tokens(raw);
    let (last, mods) = words.split_last()?;
    let mut keys = canonical_modifiers(mods)?;
    let name = WINDOWS.keys.iter().find(|k| k.matches(last))?.name.as_str();
    let has = |key: &str| keys.iter().any(|m| family(m) == key);
    let reserved = (has("Alt") && matches!(name, "Tab" | "Escape" | "F4"))
        || (has("Ctrl") && matches!(name, "Escape" | "F4" | "W"))
        || (has("Alt") && has("Ctrl") && name == "Delete")
        || (keys.iter().any(|m| matches!(m.as_str(), "Win" | "RWin"))
            && matches!(
                name,
                "L" | "R"
                    | "X"
                    | "D"
                    | "M"
                    | "Tab"
                    | "E"
                    | "U"
                    | "I"
                    | "S"
                    | "V"
                    | "P"
                    | "Space"
                    | "Left"
                    | "Right"
                    | "Up"
                    | "Down"
            ))
        || (keys.iter().any(|m| m == "Cmd") && matches!(name, "Q" | "W" | "Space" | "Tab"))
        || name.starts_with("Volume")
        || name.starts_with("Media")
        || matches!(name, "PrintScreen" | "BrowserSearch" | "BrowserHome");
    keys.push(name.to_owned());
    Some(Chord { keys, reserved })
}
pub fn chord(s: &str) -> Option<Vec<String>> {
    describe(s).filter(|c| !c.reserved).map(|c| c.keys)
}
pub fn sequence(s: &str) -> Option<Vec<String>> {
    let s = s
        .to_lowercase()
        .replace("然后", ",")
        .replace("接着", ",")
        .replace('，', ",")
        .replace(" then ", ",");
    let seq = s
        .split(',')
        .map(|step| chord(step).map(|v| v.join("+")))
        .collect::<Option<Vec<_>>>()?;
    (2..=64).contains(&seq.len()).then_some(seq)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registry_covers_every_modifier_family_order_and_key() {
        let mut count = 0;
        for ctrl in ["", "Ctrl+", "LCtrl+", "RCtrl+"] {
            for alt in ["", "Alt+", "LAlt+", "RAlt+"] {
                for shift in ["", "Shift+", "LShift+", "RShift+"] {
                    for win in ["", "Win+", "RWin+"] {
                        for k in &WINDOWS.keys {
                            let raw = format!("{ctrl}{alt}{shift}{win}{}", k.name);
                            assert_eq!(describe(&raw).expect(&raw).keys.join("+"), raw);
                            count += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(count, 25728);
    }
    #[test]
    fn common_combinations() {
        for (heard, keys) in [
            ("Windows + Shift + F7", "Win+Shift+F7"),
            ("shift加a", "Shift+A"),
            ("⌘⇧P", "Cmd+Shift+P"),
            ("shift tab", "Shift+Tab"),
            ("Control + Shift + S", "Ctrl+Shift+S"),
            ("Windows键加Shift加F9", "Win+Shift+F9"),
            ("Ctrl+Alt+Shift+Win+F8", "Ctrl+Alt+Shift+Win+F8"),
            ("Ctrl 加 右箭头", "Ctrl+Right"),
            ("ctrl shift 加号", "Ctrl+Shift+Equal"),
            ("Ctrl++", "Ctrl+Equal"),
            ("numpad2", "Numpad2"),
            ("ctrl + [", "Ctrl+BracketLeft"),
            ("ctrl+;", "Ctrl+Semicolon"),
            ("右 Alt 加 小键盘回车", "RAlt+NumpadEnter"),
            ("左shift+小键盘五", "LShift+Numpad5"),
            ("Ctrl plus F 24", "Ctrl+F24"),
            ("AltGr+;", "RAlt+Semicolon"),
            ("shift + /", "Shift+Slash"),
        ] {
            assert_eq!(chord(heard).expect(heard).join("+"), keys, "{heard}")
        }
        for x in [
            "ctrl ctrl a",
            "ctrl rctrl n",
            "alt f4",
            "win+r",
            "Win L",
            "cmd+space",
            "ctrl alt delete",
            "shift",
            "a c",
            "ctrl++a",
            "Alt+Tab",
            "F25",
        ] {
            assert_eq!(chord(x), None, "{x}")
        }
        assert!(describe("Win+R").unwrap().reserved);
        assert_eq!(
            sequence("ctrl a 然后 shift end").unwrap(),
            ["Ctrl+A", "Shift+End"]
        );
    }
}
