//! Closed command language. Display labels and dictated strings are data, never code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    Stop,
    Cancel,
    Confirm,
    Clear,
    List,
    Grid,
    Locate(String),
    Act(Action),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Click(String),
    Toggle(String),
    Fill(String, String),
    Type(String),
    Keys(Vec<String>),
    Sequence(Vec<String>),
    Hold(Vec<String>, u32),
    ModifiedPoint(Vec<String>, u8),
    Document(crate::actions::Operation),
    Scroll(i32),
    Point(&'static str, u8),
    Drag(u8, u8),
}

impl Action {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Click(_) => "click",
            Self::Toggle(_) => "toggle",
            Self::Fill(..) => "set_text",
            Self::Type(_) => "type",
            Self::Document(_) => "document",
            Self::Sequence(_) => "key_sequence",
            Self::Hold(..) => "keypress",
            Self::ModifiedPoint(..) => "click",
            Self::Keys(keys) if keys.len() > 1 => "keyboard_shortcut",
            Self::Keys(_) => "keypress",
            Self::Scroll(_) => "scroll",
            Self::Point(action, _) => action,
            Self::Drag(..) => "drag",
        }
    }
    pub fn label(&self) -> Option<&str> {
        match self {
            Self::Click(s) | Self::Toggle(s) | Self::Fill(s, _) => Some(s),
            _ => None,
        }
    }
}

pub fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && *c != '&')
        .flat_map(char::to_lowercase)
        .collect()
}

fn cell(raw: &str) -> Option<u8> {
    let raw = raw.trim().trim_end_matches(['号', '格']);
    let digit = |c| {
        "零一二三四五六七八九"
            .chars()
            .position(|v| v == c)
            .map(|n| n as u8)
    };
    let n = if let Ok(n) = raw.parse::<u8>() {
        n
    } else if let Some((l, r)) = raw.split_once('十') {
        let part = |s: &str, default| match s.chars().collect::<Vec<_>>().as_slice() {
            [] => Some(default),
            [c] => digit(*c),
            _ => None,
        };
        part(l, 1)? * 10 + part(r, 0)?
    } else if raw.chars().count() == 1 {
        digit(raw.chars().next()?)?
    } else {
        return None;
    };
    (1..=81).contains(&n).then_some(n)
}

use crate::shortcut::chord as keys;
/// Only call with one final utterance or deliberate text submission.
pub fn parse(raw: &str) -> Option<Intent> {
    use Intent::*;
    let raw = raw.trim();
    if raw.chars().count() > 512 || raw.chars().any(char::is_control) {
        return None;
    }
    let cmd = raw
        .trim_end_matches(['。', '！', '!', '.', '？', '?'])
        .trim();
    match normalize(cmd).as_str() {
        "stop" | "停止" | "停下" | "立即停止" | "停止操作" | "停" => {
            return Some(Stop);
        }
        "取消" | "cancel" | "算了" => return Some(Cancel),
        "确认" | "确认执行" | "confirm" => return Some(Confirm),
        "清除" | "隐藏网格" | "clear" | "hidegrid" => return Some(Clear),
        "显示控件" | "列出控件" | "listcontrols" | "help" | "帮助" => return Some(List),
        "显示网格" | "网格" | "showgrid" | "grid" => return Some(Grid),
        "向上滚动" | "上滚" | "scrollup" => return Some(Act(Action::Scroll(-3))),
        "向下滚动" | "下滚" | "scrolldown" => return Some(Act(Action::Scroll(3))),
        "撤销" | "undo" => return Some(Act(Action::Keys(keys("ctrl z")?))),
        "重做" | "redo" => return Some(Act(Action::Keys(keys("ctrl y")?))),
        "全选" | "selectall" => return Some(Act(Action::Keys(keys("ctrl a")?))),
        "复制" | "copy" => return Some(Act(Action::Keys(keys("ctrl c")?))),
        "保存" | "save" => return Some(Act(Action::Keys(keys("ctrl s")?))),
        _ => (),
    }
    let tail = |s: &str, prefixes: &[&str]| -> Option<String> {
        prefixes.iter().find_map(|p| {
            if s.get(..p.len())?.eq_ignore_ascii_case(p) {
                let rest = s[p.len()..].trim_start_matches([' ', '，', '：', ':']);
                if !rest.is_empty() {
                    return Some(rest.to_owned());
                }
            }
            None
        })
    };
    if let Some(s) = tail(raw, &["输入", "键入", "type "]) {
        return Some(Act(Action::Type(s)));
    }
    if let Some(s) = tail(raw, &["填写", "设置", "set ", "fill "]) {
        let (name, value) = s
            .split_once(" 为 ")
            .or_else(|| s.split_once('为'))
            .or_else(|| s.split_once(" to "))
            .or_else(|| s.split_once(" TO "))
            .or_else(|| s.split_once('='))?;
        if name.trim().is_empty() || value.trim().is_empty() {
            return None;
        }
        return Some(Act(Action::Fill(name.trim().into(), value.trim().into())));
    }
    if let Some(s) = tail(cmd, &["依次按", "连续按", "sequence "]) {
        return Some(Act(Action::Sequence(crate::shortcut::sequence(&s)?)));
    }
    if let Some(s) = tail(cmd, &["按住", "hold "]) {
        let lower = s.to_ascii_lowercase();
        if let Some((mods, n)) = lower
            .split_once("点击")
            .or_else(|| lower.split_once(" click "))
        {
            let mut all = keys(&format!("{mods} a"))?;
            all.pop()?;
            if all.is_empty() {
                return None;
            }
            return Some(Act(Action::ModifiedPoint(all, cell(n)?)));
        }
        let (chord, secs) = lower
            .rsplit_once(" for ")
            .or_else(|| lower.rsplit_once(' '))?;
        let duration = secs
            .trim_end_matches("seconds")
            .trim_end_matches('秒')
            .trim_end_matches('s')
            .trim()
            .parse::<u32>()
            .ok()?;
        if !(1..=10).contains(&duration) {
            return None;
        }
        return Some(Act(Action::Hold(keys(chord)?, duration * 1000)));
    }
    if let Some(s) = tail(cmd, &["按下", "按键", "按", "press ", "快捷键", "hotkey "]) {
        return Some(Act(Action::Keys(keys(&s)?)));
    }
    if let Some(s) = tail(cmd, &["查找", "指向", "标出", "找到", "show ", "find "]) {
        return Some(Locate(s));
    }
    if let Some(s) = tail(cmd, &["切换", "勾选切换", "toggle "]) {
        return Some(Act(Action::Toggle(s)));
    }
    if let Some(s) = tail(cmd, &["拖动", "拖拽", "drag "]) {
        let s = s.to_ascii_lowercase();
        let (a, b) = s.split_once('到').or_else(|| s.split_once(" to "))?;
        return Some(Act(Action::Drag(cell(a)?, cell(b)?)));
    }
    for (prefix, kind) in [
        ("双击", "double_click"),
        ("右键点击", "right_click"),
        ("右击", "right_click"),
        ("点击", "click"),
        ("单击", "click"),
        ("double click ", "double_click"),
        ("right click ", "right_click"),
        ("click ", "click"),
    ] {
        if let Some(s) = tail(cmd, &[prefix]) {
            if let Some(n) = cell(&s) {
                return Some(Act(Action::Point(kind, n)));
            }
            if kind == "click" {
                return Some(Act(Action::Click(s)));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bilingual() {
        assert_eq!(parse("点击 四十五。"), parse("CLICK 45"));
        assert_eq!(parse("拖动一到八十一"), parse("drag 1 to 81"));
        assert_eq!(parse("按下 control 加 z"), parse("撤销"));
        assert_eq!(
            parse("填写 Title 为蓝天"),
            Some(Intent::Act(Action::Fill("Title".into(), "蓝天".into())))
        );
        assert_eq!(
            parse("输入 停止。"),
            Some(Intent::Act(Action::Type("停止。".into())))
        );
        assert_eq!(parse("确认执行"), Some(Intent::Confirm));
    }
    #[test]
    fn refuse_invalid_and_mixed_actions() {
        for phrase in [
            "press win r",
            "按 control",
            "按 Alt F4",
            "press ctrl alt tab",
            "确认 然后 删除",
            "拖动一到九十九",
            "type x\ny",
            "click ",
            "按下 ctrl c v",
            "输入",
        ] {
            assert_eq!(parse(phrase), None, "{phrase}");
        }
    }
}
