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
    let s = trim(raw);
    for word in ["OK", "好的", "好吧", "好", "小模", "请", "麻烦你", "嗯"] {
        if s.get(..word.len())
            .is_some_and(|v| v.eq_ignore_ascii_case(word))
        {
            return trim(&s[word.len()..]);
        }
    }
    s
}
fn cut(s: &str) -> Option<&str> {
    [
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
    if matches!(s, "挂断" | "结束通话" | "关闭语音") {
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
    }
}
