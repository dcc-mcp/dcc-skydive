//! Only an explicit leading control phrase changes the course of a turn.
//! A partial can withdraw permission. Only a final may propose a replacement.
// i18n-allow-file: speech-recognition interruption lexicon
#[derive(Debug, PartialEq, Eq)]
pub enum Request<'a> {
    Stop,
    Pause,
    Quiet,
    Hangup,
    Replace(&'a str),
}
fn trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || "。！!，,、.：:".contains(c))
}
fn prefix(raw: &str) -> &str {
    let mut s = trim(raw);
    for _ in 0..4 {
        let mut stripped = false;
        for word in [
            "OK",
            "好的",
            "好吧",
            "好",
            "小模",
            "请",
            "麻烦你",
            "嗯",
            "呃",
            "额",
            "那",
            "帮我",
            "可以",
            "先",
        ] {
            if s.get(..word.len())
                .is_some_and(|v| v.eq_ignore_ascii_case(word))
            {
                s = trim(&s[word.len()..]);
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    s
}

fn is_hangup_phrase(raw: &str) -> bool {
    let mut s = prefix(raw).replace("你你", "你");
    for _ in 0..3 {
        let t = trim(&s).to_owned();
        let next = [
            "就行了",
            "就行",
            "好了",
            "好吗",
            "吧",
            "了",
            "啊",
            "呀",
            "哦",
        ]
        .iter()
        .find_map(|suf| t.strip_suffix(suf).map(trim))
        .map(str::to_owned);
        match next {
            Some(v) if !v.is_empty() => s = v,
            _ => {
                s = t;
                break;
            }
        }
    }
    let s = prefix(&s);
    if s.contains("你自己退出") || s.contains("你退出") {
        return true;
    }
    if matches!(
        s,
        "挂断"
            | "挂电话"
            | "挂了"
            | "挂掉"
            | "结束通话"
            | "挂断通话"
            | "关闭通话"
            | "退出通话"
            | "断开通话"
            | "关闭语音"
            | "退出语音"
            | "结束语音"
            | "结束对话"
            | "你退出"
            | "你自己退出"
            | "你可以退出"
            | "退出"
            | "拜拜"
            | "再见"
    ) {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "hang up"
            | "hangup"
            | "end call"
            | "end the call"
            | "disconnect"
            | "close voice"
            | "goodbye"
            | "bye"
    )
}
fn cut_once(s: &str) -> Option<&str> {
    if let Some(rest) = [
        "我不需要了",
        "不需要了",
        "不要了",
        "算了",
        "别做了",
        "别继续了",
        "取消执行",
        "停止执行",
        "停止操作",
        "先停一下",
        "停一下",
        "立即停止",
        "马上停止",
        "现在停止执行",
        "停下",
        "暂停执行",
        "暂停操作",
    ]
    .iter()
    .find_map(|p| s.strip_prefix(p).map(trim))
    {
        return Some(rest);
    }
    let lower = s.to_ascii_lowercase();
    for p in ["never mind", "cancel that", "stop this"] {
        if let Some(rest) = lower.strip_prefix(p) {
            return Some(trim(&s[s.len() - rest.len()..]));
        }
    }
    // Strip an explicit task-cancellation clause such as "取消 Maya 这个任务。"
    // up to the next clause delimiter.
    if s.starts_with("取消") {
        let split_at = s
            .find(['。', '！', '!', '，', ',', '；', ';', '.'])
            .unwrap_or(s.len());
        let clause = trim(&s[..split_at]);
        if ["任务", "操作", "步骤", "这个"]
            .iter()
            .any(|end| clause.ends_with(end))
        {
            return Some(trim(&s[split_at..]));
        }
    }
    if lower.starts_with("cancel ") {
        let split_at = s
            .find(['。', '！', '!', '，', ',', '；', ';', '.'])
            .unwrap_or(s.len());
        let clause = trim(&lower[..split_at]);
        if clause.ends_with("task") || clause.ends_with("operation") {
            return Some(trim(&s[split_at..]));
        }
    }
    // Strip a negated-old-task clause after an interruption lead-in, e.g.
    // "算了,不创建十个随机小球了,你给我把dcc mcp写在屏幕上" -> "你给我把dcc mcp写在屏幕上".
    if [
        "不创建",
        "不要创建",
        "不用创建",
        "不画",
        "别画",
        "不做",
        "别做",
        "不用做",
        "不要做",
        "不用打开",
        "不打开",
        "别打开",
        "不用了",
        "不要再",
    ]
    .iter()
    .any(|neg| s.starts_with(neg))
    {
        if let Some(split_at) = s.find(['。', '！', '!', '，', ',', '；', ';']) {
            return Some(trim(&s[split_at..]));
        }
        return Some("");
    }
    None
}
fn cut(s: &str) -> Option<&str> {
    let mut rest = cut_once(s)?;
    while let Some(next) = cut_once(rest) {
        rest = next;
    }
    Some(rest)
}
pub fn early(text: &str) -> bool {
    let s = prefix(text);
    cut(s).is_some() && !s.ends_with(['?', '？'])
}
pub fn parse(text: &str) -> Option<Request<'_>> {
    use Request::*;
    let s = prefix(text);
    if s.ends_with(['?', '？']) {
        return None;
    }
    if is_hangup_phrase(s) {
        return Some(Hangup);
    }
    if matches!(
        s,
        "停止播放" | "先别说了" | "暂停播放" | "别说了" | "停止播报"
    ) {
        return Some(Quiet);
    }
    if matches!(s, "暂停" | "暂停执行" | "暂停操作" | "先停一下" | "停一下") {
        return Some(Pause);
    }
    if matches!(s, "停止" | "停" | "停止任务") || s.eq_ignore_ascii_case("stop") {
        return Some(Stop);
    }
    let tail = cut(s)?;
    if is_hangup_phrase(tail) {
        return Some(Hangup);
    }
    let tail_lower = tail.to_ascii_lowercase();
    for word in [
        "改成",
        "改为",
        "换成了",
        "换成",
        "现在改成",
        "还是",
        "请改为",
        "帮我改成",
        "重新",
        "然后",
        "再",
        "接下来",
    ] {
        if let Some(next) = tail.strip_prefix(word).map(trim)
            && !next.is_empty()
        {
            if matches!(
                crate::intent::parse(next),
                Some(
                    crate::intent::Intent::Confirm
                        | crate::intent::Intent::Cancel
                        | crate::intent::Intent::Stop
                )
            ) {
                return Some(Stop);
            }
            return Some(Replace(next));
        }
    }
    for word in ["and then ", "then ", "instead "] {
        if let Some(rest) = tail_lower.strip_prefix(word) {
            let next = trim(&tail[tail.len() - rest.len()..]);
            if !next.is_empty() {
                return Some(Replace(next));
            }
        }
    }
    if !tail.is_empty()
        && ([
            "现在",
            "先",
            "帮我",
            "你帮我",
            "你给我",
            "给我",
            "把",
            "在屏幕上",
            "屏幕上",
            "在桌面上",
            "桌面上",
            "请",
            "去",
            "打开",
            "启动",
            "关闭",
            "关掉",
            "退掉",
            "退出",
            "创建",
            "画",
            "写",
        ]
        .iter()
        .any(|p| tail.starts_with(p))
            || [
                "now ",
                "please ",
                "close ",
                "quit ",
                "open ",
                "launch ",
                "write ",
                "draw ",
                "switch to ",
            ]
            .iter()
            .any(|p| tail_lower.starts_with(p)))
        && !matches!(
            crate::intent::parse(tail),
            Some(
                crate::intent::Intent::Confirm
                    | crate::intent::Intent::Cancel
                    | crate::intent::Intent::Stop
            )
        )
    {
        return Some(Replace(tail));
    }
    Some(Stop)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires the bundled X-ASR model and local synthetic Mandarin fixtures"]
    fn synthetic_interruptions() {
        use std::path::PathBuf;
        let root = PathBuf::from(std::env::var("BUDDY_TEST_VOICE").unwrap());
        if !root.join("zh-switch.wav").is_file() {
            return;
        }
        let mut rec = crate::recognizer::Recognizer::load(&PathBuf::from(
            std::env::var("BUDDY_TEST_MODEL").unwrap(),
        ))
        .unwrap();
        for name in ["zh-switch", "zh-change", "zh-halt", "zh-dictate"] {
            let phrases = rec.transcribe(&root.join(format!("{name}.wav"))).unwrap();
            eprintln!("synthetic {name}: {phrases:?}");
            assert_eq!(phrases.len(), 1);
            let expected = match name {
                "zh-halt" => Some(Request::Stop),
                "zh-dictate" => None,
                _ => Some(Request::Replace("把标题填成白云")),
            };
            assert_eq!(parse(&phrases[0]), expected);
        }
    }
    #[test]
    fn priority_only_at_the_start_of_a_real_request() {
        for data in [
            "输入‘停止’",
            "输入停止",
            "键入不要了",
            "type stop",
            "填写标题为停止",
            "不要了吗？",
            "怎么停止",
            "\"停止\"",
            "请在标题里输入停止",
        ] {
            assert_eq!(parse(data), None, "{data}");
            assert!(!early(data));
        }
        assert_eq!(
            parse("OK，我不需要了，改成把标题填成白云。"),
            Some(Request::Replace("把标题填成白云"))
        );
        assert_eq!(parse("不要了改成确认"), Some(Request::Stop));
        assert_eq!(parse("不要了，换成了蓝天"), Some(Request::Replace("蓝天")));
        assert_eq!(parse("不要了"), Some(Request::Stop));
        assert_eq!(parse("先停一下"), Some(Request::Pause));
        assert_eq!(parse("停止播放"), Some(Request::Quiet));
        assert_eq!(parse("挂断"), Some(Request::Hangup));
        assert_eq!(parse("结束通话"), Some(Request::Hangup));
        assert_eq!(parse("结束通话吧"), Some(Request::Hangup));
        assert_eq!(parse("呃,不需要了,你你退出吧"), Some(Request::Hangup));
        assert_eq!(parse("挂断吧"), Some(Request::Hangup));
        assert_eq!(parse("帮我挂断通话"), Some(Request::Hangup));
        assert_eq!(parse("你自己退出就行"), Some(Request::Hangup));
        assert_eq!(
            parse("不是,是你自己退出,不是退出微信"),
            Some(Request::Hangup)
        );
        assert_eq!(parse("hang up"), Some(Request::Hangup));
        assert_eq!(parse("end call"), Some(Request::Hangup));
        assert_eq!(parse("退出微信"), None);
        assert_eq!(parse("关闭 Maya"), None);
        assert_eq!(
            parse("算了,不需要了,取消 Maya这个任务。然后先把Maya关闭吧"),
            Some(Request::Replace("先把Maya关闭吧"))
        );
        assert_eq!(
            parse("算了，取消当前任务，帮我关闭 Maya"),
            Some(Request::Replace("帮我关闭 Maya"))
        );
        assert_eq!(parse("算了，取消 Maya 这个任务"), Some(Request::Stop));
        assert_eq!(
            parse("不要了，关闭 Maya"),
            Some(Request::Replace("关闭 Maya"))
        );
        assert_eq!(
            parse("算了,不创建十个随机小球了,你给我 把dcc mcp写在屏幕上"),
            Some(Request::Replace("你给我 把dcc mcp写在屏幕上"))
        );
        assert_eq!(parse("算了，不创建十个随机小球了"), Some(Request::Stop));
        assert_eq!(
            parse("别做了，把 DCC MCP 写在屏幕上"),
            Some(Request::Replace("把 DCC MCP 写在屏幕上"))
        );
    }
}
