//! High-risk (`V`-risk) action safety confirmation gate.
// i18n-allow-file: spoken Chinese/English numeral lexicon for 2-digit confirmation codes.
//!
//! Combines three industry security patterns:
//! 1. **10-second confirmation window** (Freefall v0.6.0): gives the user time
//!    to inspect destructive deletes, payments, project overwrites, or external
//!    script triggers, failing closed on timeout.
//! 2. **Fresh random 2-digit spoken code** (Opensky v0.9.21): voice approval
//!    requires speaking a freshly generated 2-digit code (e.g. `"47"` / `"四十七"`),
//!    preventing speaker/webpage audio from ever falsely confirming an action
//!    with generic words like `"确认"` or `"yes"`.
//! 3. **Non-intrusive UI/Tab approval** (Skydive `confirm` capsule `0x140809b70`):
//!    also accepts explicit HUD/hotkey approval (`Tab` approve / `Esc` cancel)
//!    bound one-shot to the exact pending `id`.

use super::{Emit, Mode, running, timing};
use anyhow::{Result, ensure};
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{oneshot, watch};

pub const SAFETY_CONFIRM_TIMEOUT: Duration = Duration::from_secs(10);

struct PendingSafety {
    id: String,
    code: String,
    answer: oneshot::Sender<bool>,
}

#[derive(Default, Clone)]
pub struct SafetyReview(Arc<Mutex<Option<PendingSafety>>>);

impl SafetyReview {
    pub fn pending(&self) -> bool {
        self.0.lock().unwrap().is_some()
    }

    /// Resolve a pending high-risk gate via explicit UI click or hotkey (`Tab`/`Esc`).
    pub fn respond_ui(&self, id: Option<&str>, allow: bool) -> bool {
        let mut slot = self.0.lock().unwrap();
        if let Some(pending) = slot.as_ref()
            && id.is_none_or(|wanted| wanted == pending.id)
        {
            let choice = slot.take().expect("pending safety review");
            return choice.answer.send(allow).is_ok();
        }
        false
    }

    /// Resolve a pending high-risk gate via user microphone speech ONLY if the
    /// transcript explicitly cancels or matches the fresh random 2-digit code.
    /// Generic words like `"确认"`, `"好的"`, `"yes"` are ignored so webpage or
    /// speaker playback cannot hijack destructive actions.
    pub fn respond_speech(&self, transcript: &str) -> bool {
        let mut slot = self.0.lock().unwrap();
        let Some(pending) = slot.as_ref() else {
            return false;
        };
        if is_explicit_cancel(transcript) {
            let choice = slot.take().expect("pending safety review");
            let _ = choice.answer.send(false);
            return true;
        }
        if spoken_code_matches(transcript, &pending.code) {
            let choice = slot.take().expect("pending safety review");
            let _ = choice.answer.send(true);
            return true;
        }
        false
    }

    /// Gate a `Risk::Review` (`V`) step. Fails closed immediately when running
    /// non-interactively, on timeout (10 s), on `Mode::Stop`, or on cancel.
    pub async fn request(
        &self,
        mode: &mut watch::Receiver<Mode>,
        emit: &Emit,
        purpose: &str,
        action_summary: &str,
        interactive: bool,
    ) -> Result<()> {
        running(mode)?;
        if !interactive {
            timing::mark("safety_review_non_interactive_blocked");
            anyhow::bail!("{}", tr!("computer.review_needed", purpose = purpose));
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let code = generate_code();
        let (tx, rx) = oneshot::channel();
        {
            let mut slot = self.0.lock().unwrap();
            ensure!(slot.is_none(), "{}", tr!("computer.focus_review_pending"));
            *slot = Some(PendingSafety {
                id: id.clone(),
                code: code.clone(),
                answer: tx,
            });
        }
        timing::mark("safety_review_started");
        crate::diag::record(
            "computer.safety_review_started",
            json!({
                "id": id,
                "timeout_secs": SAFETY_CONFIRM_TIMEOUT.as_secs(),
                "purpose": crate::diag::preview(purpose, 120),
            }),
        );
        let screen_note = tr!(
            "computer.safety_screen_note",
            purpose = purpose,
            code = code,
            secs = SAFETY_CONFIRM_TIMEOUT.as_secs()
        );
        crate::guide_overlay::write_action_note(
            &tr!("computer.user_action_needed_title"),
            &screen_note,
        );
        emit(json!({
            "op": "safety_review",
            "id": id,
            "code": code,
            "purpose": purpose,
            "action": action_summary,
            "timeout_secs": SAFETY_CONFIRM_TIMEOUT.as_secs(),
        }));
        let approved = tokio::select! {
            biased;
            _ = mode.changed() => false,
            _ = tokio::time::sleep(SAFETY_CONFIRM_TIMEOUT) => false,
            decision = rx => decision.unwrap_or(false),
        };
        self.respond_ui(Some(&id), false);
        crate::guide_overlay::clear_action_note();
        emit(json!({
            "op": "safety_review_ended",
            "id": id,
            "approved": approved,
        }));
        timing::mark(if approved {
            "safety_review_approved"
        } else {
            "safety_review_declined"
        });
        crate::diag::record(
            "computer.safety_review_ended",
            json!({"id": id, "approved": approved}),
        );
        ensure!(
            approved,
            "{}",
            tr!("computer.review_needed", purpose = purpose)
        );
        running(mode)
    }
}

/// Generate a fresh 2-digit non-repeating confirmation code (`10..=99`, excluding
/// trivial doubles `11, 22, ..., 99` -> 81 distinct codes) using UUID v4 CSPRNG.
pub fn generate_code() -> String {
    let bytes = *uuid::Uuid::new_v4().as_bytes();
    let raw = u16::from_le_bytes([bytes[0], bytes[1]]) as usize;
    // 9 choices for tens (1..=9), 9 choices for ones (0..=9 excluding tens).
    let tens = (raw % 9) + 1;
    let ones_idx = (raw / 9) % 9;
    let ones = if ones_idx >= tens {
        ones_idx + 1
    } else {
        ones_idx
    };
    format!("{tens}{ones}")
}

fn is_explicit_cancel(transcript: &str) -> bool {
    let lower = transcript.trim().to_ascii_lowercase();
    [
        "取消", "别点", "不要", "停止", "算了", "拒绝", "cancel", "deny", "stop", "abort", "no",
    ]
    .iter()
    .any(|kw| lower == *kw || lower.contains(kw))
}

/// Match an exact 2-digit code in Arabic numerals (`47`), Chinese spoken forms
/// (`四十七`, `四七`, `肆柒`), or English spoken forms (`forty seven`, `four seven`),
/// rejecting partial substrings inside larger numbers (e.g. `147` or `472`).
pub fn spoken_code_matches(transcript: &str, expected_code: &str) -> bool {
    let bytes = expected_code.as_bytes();
    if bytes.len() != 2 || !bytes[0].is_ascii_digit() || !bytes[1].is_ascii_digit() {
        return false;
    }
    let tens = (bytes[0] - b'0') as usize;
    let ones = (bytes[1] - b'0') as usize;

    // 1. Exact standalone Arabic 2-digit token (not embedded inside 3+ digits).
    let chars: Vec<char> = transcript.chars().collect();
    for i in 0..chars.len() {
        if i + 2 <= chars.len() && chars[i] == bytes[0] as char && chars[i + 1] == bytes[1] as char
        {
            let prev_digit = i > 0 && chars[i - 1].is_ascii_digit();
            let next_digit = i + 2 < chars.len() && chars[i + 2].is_ascii_digit();
            if !prev_digit && !next_digit {
                return true;
            }
        }
    }

    // 2. Chinese spoken forms: digit-by-digit ("四七") and natural tens ("四十七", "十四").
    const ZH: [&str; 10] = ["零", "一", "二", "三", "四", "五", "六", "七", "八", "九"];
    let pair_zh = format!("{}{}", ZH[tens], ZH[ones]);
    let tens_zh = match (tens, ones) {
        (1, 0) => "十".to_owned(),
        (1, o) => format!("十{}", ZH[o]),
        (t, 0) => format!("{}十", ZH[t]),
        (t, o) => format!("{}十{}", ZH[t], ZH[o]),
    };
    let one_tens_zh = if tens == 1 && ones > 0 {
        Some(format!("一十{}", ZH[ones]))
    } else {
        None
    };
    let zh_alt_two = |s: &str| s.replace('二', "两");
    let mut zh_forms = vec![
        pair_zh.clone(),
        tens_zh.clone(),
        zh_alt_two(&pair_zh),
        zh_alt_two(&tens_zh),
    ];
    if let Some(ot) = one_tens_zh {
        zh_forms.push(ot);
    }
    for form in zh_forms {
        if contains_bounded_zh_number(transcript, &form) {
            return true;
        }
    }

    // 3. English spoken forms ("forty seven", "forty-seven", "four seven").
    const EN_DIGIT: [&str; 10] = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
    ];
    const EN_TEENS: [&str; 10] = [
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
    ];
    const EN_TENS: [&str; 10] = [
        "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    let norm_en: String = transcript
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect();
    let tokens: Vec<&str> = norm_en.split_whitespace().collect();
    for w in tokens.windows(2) {
        if w[0] == EN_DIGIT[tens] && w[1] == EN_DIGIT[ones] {
            return true;
        }
        if tens >= 2 && ones > 0 && w[0] == EN_TENS[tens] && w[1] == EN_DIGIT[ones] {
            return true;
        }
    }
    if tens == 1 && tokens.contains(&EN_TEENS[ones]) {
        return true;
    }
    if tens >= 2 && ones == 0 && tokens.contains(&EN_TENS[tens]) {
        return true;
    }
    false
}

fn is_zh_num_char(c: char) -> bool {
    matches!(
        c,
        '零' | '〇'
            | '一'
            | '二'
            | '两'
            | '三'
            | '四'
            | '五'
            | '六'
            | '七'
            | '八'
            | '九'
            | '十'
            | '百'
            | '千'
    )
}

fn contains_bounded_zh_number(text: &str, needle: &str) -> bool {
    for (idx, _) in text.match_indices(needle) {
        let prev_is_num = text[..idx].chars().next_back().is_some_and(is_zh_num_char);
        let next_is_num = text[idx + needle.len()..]
            .chars()
            .next()
            .is_some_and(is_zh_num_char);
        if !prev_is_num && !next_is_num {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    #[test]
    fn generated_codes_are_two_distinct_digits() {
        for _ in 0..100 {
            let code = generate_code();
            let b = code.as_bytes();
            assert_eq!(b.len(), 2);
            assert!((b'1'..=b'9').contains(&b[0]));
            assert!(b[1].is_ascii_digit());
            assert_ne!(b[0], b[1]);
        }
    }

    #[test]
    fn spoken_code_matches_arabic_chinese_english_and_rejects_injection() {
        assert!(spoken_code_matches("47", "47"));
        assert!(spoken_code_matches("确认 47", "47"));
        assert!(spoken_code_matches("四十七", "47"));
        assert!(spoken_code_matches("确认四七", "47"));
        assert!(spoken_code_matches("confirm forty-seven", "47"));
        assert!(spoken_code_matches("four seven", "47"));
        assert!(spoken_code_matches("seventeen", "17"));
        assert!(spoken_code_matches("十七", "17"));
        // Reject speaker injection without exact code
        assert!(!spoken_code_matches("确认执行", "47"));
        assert!(!spoken_code_matches("好的继续", "47"));
        assert!(!spoken_code_matches("yes approve confirm", "47"));
        // Reject embedded larger numbers & wrong numbers
        assert!(!spoken_code_matches("147", "47"));
        assert!(!spoken_code_matches("472", "47"));
        assert!(!spoken_code_matches("一百四十七", "47"));
        assert!(!spoken_code_matches("48", "47"));
    }

    #[tokio::test]
    async fn speech_code_approves_once_and_generic_speech_does_not() {
        let gate = SafetyReview::default();
        let (_tx, mut rx) = watch::channel(Mode::Listen);
        let (notify, mut events) = mpsc::unbounded_channel();
        let emit: Emit = Arc::new(move |v| {
            if v["op"] == "safety_review" {
                notify
                    .send((
                        v["id"].as_str().unwrap().to_owned(),
                        v["code"].as_str().unwrap().to_owned(),
                    ))
                    .unwrap();
            }
        });
        let (res, _) = tokio::join!(
            gate.request(&mut rx, &emit, "删除旧工程", "delete", true),
            async {
                let (_id, code) = events.recv().await.unwrap();
                assert!(gate.pending());
                // Generic spoken confirmation must be ignored
                assert!(!gate.respond_speech("确认执行"));
                assert!(gate.pending());
                // Exact code approves once
                assert!(gate.respond_speech(&format!("确认 {code}")));
                assert!(!gate.pending());
            }
        );
        assert!(res.is_ok());
    }

    #[tokio::test]
    async fn non_interactive_mode_fails_closed_immediately() {
        let gate = SafetyReview::default();
        let (_tx, mut rx) = watch::channel(Mode::Listen);
        let emit: Emit = Arc::new(|_| {});
        let res = gate
            .request(&mut rx, &emit, "覆盖保存", "save", false)
            .await;
        assert!(res.is_err());
        assert!(!gate.pending());
    }
}
