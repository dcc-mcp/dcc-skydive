//! Closed command language. Display labels and dictated strings are data, never code.
// i18n-allow-file: speech-recognition command lexicon
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    Stop,
    Cancel,
    Confirm,
    Clear,
    List,
    Grid,
    Zoom(u8),
    Locate(String),
    Act(Action),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Batch(Vec<Action>),
    Click(String),
    Toggle(String),
    Check(String, bool),
    Fill(String, String),
    Type(String),
    Keys(Vec<String>),
    Sequence(Vec<String>),
    Hold(Vec<String>, u32),
    Modified(Vec<String>, Box<Action>),
    Document(crate::actions::Operation),
    Scroll(i32),
    Horizontal(i32),
    Point(&'static str, u8),
    Drag(u8, u8, &'static str),
}

impl Action {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Batch(_) => "batch",
            Self::Click(_) => "click",
            Self::Toggle(_) | Self::Check(..) => "toggle",
            Self::Fill(..) => "set_text",
            Self::Type(_) => "type",
            Self::Document(_) => "document",
            Self::Sequence(_) => "key_sequence",
            Self::Hold(..) => "keypress",
            Self::Modified(_, action) => action.name(),
            Self::Keys(keys) if keys.len() > 1 => "keyboard_shortcut",
            Self::Keys(_) => "keypress",
            Self::Scroll(_) | Self::Horizontal(_) => "scroll",
            Self::Point("middle_click", _) => "click",
            Self::Point(action, _) => action,
            Self::Drag(..) => "drag",
        }
    }
    pub fn semantic(&self) -> bool {
        self.label().is_some() || matches!(self, Self::Batch(_))
    }
    pub fn label(&self) -> Option<&str> {
        match self {
            Self::Click(s) | Self::Toggle(s) | Self::Check(s, _) | Self::Fill(s, _) => Some(s),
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
    if raw.is_ascii() && raw.chars().any(char::is_alphabetic) {
        let english = raw.to_lowercase().replace('-', " ");
        let mut words = english.split_whitespace();
        let first = words.next()?;
        let ones = |s: &str| {
            [
                "zero",
                "one",
                "two",
                "three",
                "four",
                "five",
                "six",
                "seven",
                "eight",
                "nine",
                "ten",
                "eleven",
                "twelve",
                "thirteen",
                "fourteen",
                "fifteen",
                "sixteen",
                "seventeen",
                "eighteen",
                "nineteen",
            ]
            .iter()
            .position(|&w| w == s)
            .map(|x| x as u8)
        };
        let n = if let Some(n) = ones(first) {
            n
        } else {
            let tens = [
                "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty",
            ]
            .iter()
            .position(|&w| w == first)? as u8
                + 2;
            let unit = if let Some(s) = words.next() {
                ones(s).filter(|x| (1..=9).contains(x))?
            } else {
                0
            };
            10 * tens + unit
        };
        return (words.next().is_none() && (1..=81).contains(&n)).then_some(n);
    }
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
pub fn batch(steps: &[String]) -> Option<Action> {
    if !(2..=8).contains(&steps.len()) || steps.iter().map(|s| s.len()).sum::<usize>() > 1024 {
        return None;
    }
    let mut actions = Vec::new();
    let mut labels = std::collections::HashSet::new();
    for (i, step) in steps.iter().enumerate() {
        let Intent::Act(a) = single(step)? else {
            return None;
        };
        if matches!(a, Action::Click(_)) && i + 1 != steps.len() {
            return None;
        }
        if !labels.insert(normalize(a.label()?)) {
            return None;
        }
        actions.push(a)
    }
    Some(Action::Batch(actions))
}
/// Only call with one final utterance or deliberate text submission.
pub fn parse(raw: &str) -> Option<Intent> {
    if raw.len() > 4096 {
        return None;
    }
    let start = raw.trim_start().to_lowercase();
    if !["输入", "键入", "type "]
        .iter()
        .any(|p| start.starts_with(p))
    {
        let parts = raw
            .replace("，然后", "然后")
            .replace(",然后", "然后")
            .replace(", THEN ", "然后")
            .replace(", then ", "然后")
            .replace(" THEN ", "然后")
            .replace(" then ", "然后");
        if parts.contains("然后")
            && !["依次按", "连续按", "sequence "]
                .iter()
                .any(|p| start.starts_with(p))
        {
            return batch(
                &parts
                    .split("然后")
                    .map(|s| s.trim().trim_end_matches(['，', ',']).trim().into())
                    .collect::<Vec<_>>(),
            )
            .map(Intent::Act);
        }
    }
    single(raw)
}

fn strip_polite_prefix(raw: &str) -> &str {
    for prefix in [
        "请帮我",
        "请你",
        "麻烦帮我",
        "麻烦你",
        "帮我",
        "请",
        "please ",
        "Please ",
        "PLEASE ",
    ] {
        if let Some(rest) = raw.strip_prefix(prefix) {
            let trimmed = rest.trim_start_matches([' ', '，', ',']);
            if !trimmed.is_empty() {
                return trimmed;
            }
        }
    }
    raw
}

fn scroll_lines(raw: &str) -> Option<i32> {
    let cleaned = raw
        .trim()
        .trim_end_matches("lines")
        .trim_end_matches("line")
        .trim_end_matches('行')
        .trim_end_matches('格')
        .trim();
    if cleaned.is_empty() {
        return Some(3);
    }
    let n = cell(cleaned)?;
    (1..=12).contains(&n).then_some(i32::from(n))
}

fn single(raw: &str) -> Option<Intent> {
    use Intent::*;
    let raw = raw.trim();
    if raw.chars().count() > 512 || raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed_punct = raw.trim_end_matches(['。', '！', '!', '.', '？', '?']);
    let ends_with_question = raw[trimmed_punct.len()..].contains(['?', '？']);
    let cmd = trimmed_punct.trim();
    // Control confirmations and cancellations never accept polite wrappers.
    match normalize(cmd).as_str() {
        "stop" | "停止" | "停下" | "立即停止" | "停止操作" | "停" | "停止执行" | "现在停止执行"
        | "马上停止" | "停一下" | "不要执行" | "先停一下" => {
            return Some(Stop);
        }
        "取消" | "取消操作" | "取消执行" | "cancel" | "算了" => return Some(Cancel),
        "确认" | "确认执行" | "confirm" if !ends_with_question => {
            return Some(Confirm);
        }
        "清除" | "隐藏网格" | "clear" | "hidegrid" => return Some(Clear),
        "显示控件" | "列出控件" | "listcontrols" | "help" | "帮助" => return Some(List),
        "显示网格" | "网格" | "showgrid" | "grid" => return Some(Grid),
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
    let parse_fill = |input: &str| -> Option<Intent> {
        let s = tail(input, &["填写", "设置", "set ", "fill "])?;
        let (name, value) = s
            .split_once(" 为 ")
            .or_else(|| s.split_once('为'))
            .or_else(|| s.split_once(" to "))
            .or_else(|| s.split_once(" TO "))
            .or_else(|| s.split_once('='))?;
        if name.trim().is_empty() || value.trim().is_empty() {
            return None;
        }
        Some(Act(Action::Fill(name.trim().into(), value.trim().into())))
    };
    if let Some(s) = tail(raw, &["输入", "键入", "type "]) {
        return Some(Act(Action::Type(s)));
    }
    // Keep explicit literal fill commands ahead of question filtering and punctuation trimming.
    if let Some(fill) = parse_fill(raw) {
        return Some(fill);
    }
    if ends_with_question || cmd.ends_with(['吗', '么']) {
        return None;
    }
    let cmd = strip_polite_prefix(cmd);
    let raw_cmd = strip_polite_prefix(raw);
    match normalize(cmd).as_str() {
        "向上滚动" | "向上滚" | "上滚" | "往上滚动" | "往上滚" | "scrollup" => {
            return Some(Act(Action::Scroll(-3)));
        }
        "向下滚动" | "向下滚" | "下滚" | "往下滚动" | "往下滚" | "scrolldown" => {
            return Some(Act(Action::Scroll(3)));
        }
        "向左滚动" | "向左滚" | "左滚" | "往左滚动" | "往左滚" | "scrollleft" => {
            return Some(Act(Action::Horizontal(-3)));
        }
        "向右滚动" | "向右滚" | "右滚" | "往右滚动" | "往右滚" | "scrollright" => {
            return Some(Act(Action::Horizontal(3)));
        }
        "向上翻页" | "上一页" | "pageup" => return Some(Act(Action::Keys(keys("pageup")?))),
        "向下翻页" | "下一页" | "pagedown" => {
            return Some(Act(Action::Keys(keys("pagedown")?)));
        }
        "回车" | "换行" | "enter" => return Some(Act(Action::Keys(keys("enter")?))),
        "退格" | "backspace" => return Some(Act(Action::Keys(keys("backspace")?))),
        "下一项" | "下一个输入框" | "tab" => return Some(Act(Action::Keys(keys("tab")?))),
        "上一项" | "上一个输入框" | "shifttab" => {
            return Some(Act(Action::Keys(keys("shift tab")?)));
        }
        "撤销" | "undo" => return Some(Act(Action::Keys(keys("ctrl z")?))),
        "重做" | "redo" => return Some(Act(Action::Keys(keys("ctrl y")?))),
        "全选" | "selectall" => return Some(Act(Action::Keys(keys("ctrl a")?))),
        "复制" | "copy" => return Some(Act(Action::Keys(keys("ctrl c")?))),
        "保存" | "save" => return Some(Act(Action::Keys(keys("ctrl s")?))),
        _ => (),
    }
    for (prefixes, sign, horizontal) in [
        (
            &[
                "向上滚动",
                "向上滚",
                "上滚",
                "往上滚动",
                "往上滚",
                "scroll up ",
            ][..],
            -1,
            false,
        ),
        (
            &[
                "向下滚动",
                "向下滚",
                "下滚",
                "往下滚动",
                "往下滚",
                "scroll down ",
            ][..],
            1,
            false,
        ),
        (
            &[
                "向左滚动",
                "向左滚",
                "左滚",
                "往左滚动",
                "往左滚",
                "scroll left ",
            ][..],
            -1,
            true,
        ),
        (
            &[
                "向右滚动",
                "向右滚",
                "右滚",
                "往右滚动",
                "往右滚",
                "scroll right ",
            ][..],
            1,
            true,
        ),
    ] {
        if let Some(rest) = tail(cmd, prefixes)
            && let Some(lines) = scroll_lines(&rest)
        {
            return Some(Act(if horizontal {
                Action::Horizontal(sign * lines)
            } else {
                Action::Scroll(sign * lines)
            }));
        }
    }
    if raw_cmd != raw
        && let Some(fill) = parse_fill(raw_cmd)
    {
        return Some(fill);
    }
    if let Some(s) = tail(cmd, &["依次按", "连续按", "sequence "]) {
        return Some(Act(Action::Sequence(crate::shortcut::sequence(&s)?)));
    }
    if let Some(s) = tail(cmd, &["按住", "hold "]) {
        let lower = s.to_ascii_lowercase();
        let mouse = [
            "点击",
            "中键点击",
            "双击",
            "右击",
            "右键点击",
            "拖动",
            "中键拖动",
            "右键拖动",
            "向上滚动",
            "向下滚动",
            "向左滚动",
            "向右滚动",
            "click ",
            "middle click ",
            "double click ",
            "right click ",
            "drag ",
            "middle drag ",
            "right drag ",
            "scroll ",
        ];
        if let Some(at) = mouse.iter().filter_map(|prefix| lower.find(prefix)).min() {
            let mods = crate::shortcut::modifiers(&lower[..at])?;
            if mods.is_empty() {
                return None;
            }
            let Act(
                action @ (Action::Point(..)
                | Action::Drag(..)
                | Action::Scroll(_)
                | Action::Horizontal(_)),
            ) = single(&lower[at..])?
            else {
                return None;
            };
            return Some(Act(Action::Modified(mods, Box::new(action))));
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
        let parsed = keys(chord)?;
        let (key, mods) = parsed.split_last()?;
        if !matches!(
            key.as_str(),
            "W" | "A" | "S" | "D" | "Up" | "Down" | "Left" | "Right"
        ) || !(mods.is_empty() || mods == ["Shift"])
        {
            return None;
        }
        return Some(Act(Action::Hold(parsed, duration * 1000)));
    }
    if let Some(s) = tail(cmd, &["按下", "按键", "按", "press ", "快捷键", "hotkey "]) {
        return Some(Act(Action::Keys(keys(&s)?)));
    }
    if let Some(s) = tail(cmd, &["查找", "指向", "标出", "找到", "show ", "find "]) {
        return Some(Locate(s));
    }
    if let Some(s) = tail(cmd, &["切换", "勾选切换", "toggle "]) {
        let is_switch_to = cmd.starts_with("切换") && s.starts_with(['到', '至']); // i18n-allow
        if is_switch_to {
            return None;
        }
        return Some(Act(Action::Toggle(s)));
    }
    if let Some(s) = tail(cmd, &["勾选", "选中复选框", "check "]) {
        return Some(Act(Action::Check(s, true)));
    }
    if let Some(s) = tail(cmd, &["取消勾选", "取消选中", "uncheck "]) {
        return Some(Act(Action::Check(s, false)));
    }
    if let Some(s) = tail(cmd, &["放大网格", "放大", "zoom "]) {
        return Some(Zoom(cell(&s)?));
    }
    for (prefix, button) in [
        ("拖动", "left"),
        ("拖拽", "left"),
        ("drag ", "left"),
        ("中键拖动", "middle"),
        ("右键拖动", "right"),
        ("middle drag ", "middle"),
        ("right drag ", "right"),
    ] {
        if let Some(s) = tail(cmd, &[prefix]) {
            let s = s.to_ascii_lowercase();
            let (a, b) = s.split_once('到').or_else(|| s.split_once(" to "))?;
            return Some(Act(Action::Drag(cell(a)?, cell(b)?, button)));
        }
    }
    for (prefix, kind) in [
        ("鼠标移动到", "move"),
        ("悬停在", "move"),
        ("悬停", "move"),
        ("move to ", "move"),
        ("hover ", "move"),
        ("中键点击", "middle_click"),
        ("middle click ", "middle_click"),
        ("双击", "double_click"),
        ("右键点击", "right_click"),
        ("右击", "right_click"),
        ("点击", "click"),
        ("单击", "click"),
        ("点一下", "click"),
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
        assert_eq!(
            parse("鼠标移动到四十一"),
            Some(Intent::Act(Action::Point("move", 41)))
        );
        assert_eq!(parse("hover 41"), parse("悬停在四十一"));
        assert_eq!(
            parse("中键点击四十一"),
            Some(Intent::Act(Action::Point("middle_click", 41)))
        );
        assert_eq!(
            parse("按住 Shift 中键拖动一到九"),
            parse("hold shift middle drag 1 to 9")
        );
        assert!(
            matches!(parse("按住 Ctrl 向上滚动"),Some(Intent::Act(Action::Modified(_,inner))) if *inner==Action::Scroll(-3))
        );
        assert!(parse("按住 Shift W 2秒").is_some());
        assert_eq!(parse("click forty one"), parse("点击四十一"));
        assert_eq!(
            parse("right drag sixty to seventy nine"),
            parse("右键拖动六十到七十九")
        );
        assert_eq!(parse("zoom eight"), parse("放大八"));
        assert!(
            matches!(parse("填写 Title 为蓝天，然后切换 Grid 然后点击 Apply"),Some(Intent::Act(Action::Batch(v))) if v.len()==3)
        );
        assert!(parse("点击 Apply 然后填写 Title 为蓝天").is_none());
        assert!(parse("切换 Grid 然后确认").is_none());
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
        // Zero-visual-token polite prefixes, scroll counts, page keys, and comma-then batches.
        assert_eq!(
            parse("帮我点击保存"),
            Some(Intent::Act(Action::Click("保存".into())))
        );
        assert_eq!(
            parse("点一下确定"),
            Some(Intent::Act(Action::Click("确定".into())))
        );
        assert_eq!(
            parse("请勾选网格"),
            Some(Intent::Act(Action::Check("网格".into(), true)))
        );
        assert_eq!(
            parse("please scroll down 5 lines"),
            Some(Intent::Act(Action::Scroll(5)))
        );
        assert_eq!(
            parse("麻烦帮我往上滚六行"),
            Some(Intent::Act(Action::Scroll(-6)))
        );
        assert_eq!(parse("下一页"), parse("page down"));
        assert_eq!(parse("请撤销"), parse("undo"));
        assert_eq!(
            parse("set Title to Sky, then check Grid"),
            Some(Intent::Act(Action::Batch(vec![
                Action::Fill("Title".into(), "Sky".into()),
                Action::Check("Grid".into(), true),
            ])))
        );
        // Explicit fill payloads stay literal (including trailing ?, !, 。, 吗).
        assert_eq!(
            parse("set Title to Why?"),
            Some(Intent::Act(Action::Fill("Title".into(), "Why?".into())))
        );
        assert_eq!(
            parse("set Title to Hello!"),
            Some(Intent::Act(Action::Fill("Title".into(), "Hello!".into())))
        );
        assert_eq!(
            parse("填写助词为吗"),
            Some(Intent::Act(Action::Fill("助词".into(), "吗".into())))
        );
        // Polite wrappers must never turn into execution confirmations or bypass question guards.
        assert_eq!(parse("请确认"), None);
        assert_eq!(parse("确认?!"), None);
        assert_eq!(parse("please click Save?!"), None);
        assert_eq!(parse("帮我点击保存吗"), None);
        assert_eq!(parse("scroll down 50"), None);
        assert_eq!(parse("切换到三维建模软件"), None);
        assert_eq!(parse("切换至浏览器"), None);
        assert_eq!(parse("切换到 Maya"), None);
        assert_eq!(
            parse("切换 Grid"),
            Some(Intent::Act(Action::Toggle("Grid".into())))
        );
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
