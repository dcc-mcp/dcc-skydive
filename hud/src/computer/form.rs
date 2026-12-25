//! A live agent can propose a complete set of desired control states in one
//! turn. Local evidence may narrow or reject the proposal, never extend it.
use super::{Destination, input::literal_allowed, unquote_hint};
use crate::{
    intent::{Action, Intent, normalize},
    preferences,
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Change {
    Fill { label: String, value: String },
    Check { label: String, checked: bool },
}

impl Change {
    fn matches(&self, actual: &Action) -> bool {
        match (self, actual) {
            (Self::Fill { label, value }, Action::Fill(field, text)) => {
                label == field && value.trim_matches(' ') == text
            }
            (Self::Check { label, checked }, Action::Check(field, state)) => {
                label == field && checked == state
            }
            _ => false,
        }
    }
}

fn ordered_edits(words: &str) -> Option<(String, Action)> {
    // Speech punctuation around a clause separator must not become a field
    // value. Do not normalize the actual replacement text or drop a clause.
    let normalized = words.replace("然后，", "然后").replace("然后,", "然后"); // i18n-allow
    let (app, Intent::Act(Action::Batch(mut steps)), _) = crate::mandarin::controls(&normalized)?
    else {
        return None;
    };
    for step in &mut steps {
        match step {
            Action::Fill(_, value) => {
                let raw = unquote_hint(value);
                if !literal_allowed(raw, words) {
                    return None;
                }
                *value = raw.to_owned();
            }
            Action::Check(_, _) => {}
            _ => return None,
        }
    }
    let action = Action::Batch(steps);
    preferences::direct(&Intent::Act(action.clone()), true, false, false).then_some((app, action))
}

pub(super) fn hint(words: &str) -> Option<Action> {
    let (app, action) = ordered_edits(words)?;
    app.is_empty().then_some(action)
}

pub(super) fn agreed(dest: Destination, text: &str) -> Option<(String, Intent, String)> {
    if !cfg!(windows)
        || dest.launch
        || !dest.ask.is_empty()
        || dest.edit.is_some()
        || !(2..=8).contains(&dest.controls.len())
    {
        return None;
    }
    let (app, action) = ordered_edits(text)?;
    let Action::Batch(steps) = &action else {
        return None;
    };
    let (stated_app, stated) = ordered_edits(&dest.goal)?;
    if normalize(&app) != normalize(&dest.app)
        || normalize(&app) != normalize(&stated_app)
        || action != stated
        || steps.len() != dest.controls.len()
        || !dest
            .controls
            .iter()
            .zip(steps)
            .all(|(proposal, actual)| proposal.matches(actual))
    {
        return None;
    }
    Some((app, Intent::Act(action), text.trim().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn balanced_speech_quotes_do_not_turn_padding_into_a_second_edit() {
        for (utterance, expected) in [
            ("把标题填成‘蓝天 ’,然后打开网格。", "蓝天"),
            ("把标题填成“ Blue  Sky ”然后打开网格", "Blue  Sky"),
        ] {
            let action = hint(utterance).unwrap();
            assert_eq!(
                action,
                Action::Batch(vec![
                    Action::Fill("标题".into(), expected.into()),
                    Action::Check("网格".into(), true)
                ])
            );
            let proposal = json!({"app":"","goal":utterance,"controls":[
                {"kind":"fill","label":"标题","value":format!("{expected} ")},
                {"kind":"check","label":"网格","checked":true}
            ]});
            let result = agreed(serde_json::from_value(proposal).unwrap(), utterance);
            if cfg!(windows) {
                assert_eq!(result.unwrap().1, Intent::Act(action));
            }
        }
    }

    #[test]
    fn a_transcript_can_prepare_reads_but_only_a_complete_ordered_decision_can_write() {
        let text = "把标题填成“蓝天”，然后打开网格。";
        assert_eq!(
            hint(text),
            Some(Action::Batch(vec![
                Action::Fill("标题".into(), "蓝天".into()),
                Action::Check("网格".into(), true)
            ]))
        );
        let route = json!({"goal":"把标题填成蓝天然后打开网格","controls":[
            {"kind":"fill","label":"标题","value":"蓝天"},
            {"kind":"check","label":"网格","checked":true}
        ]});
        let admit = |v| agreed(serde_json::from_value(v).unwrap(), text).is_some();
        assert_eq!(admit(route.clone()), cfg!(windows));
        for (pointer, value) in [
            ("/controls/0/value", json!("错字")),
            ("/controls/1/checked", json!(false)),
            ("/controls/1/label", json!("另一个")),
            ("/goal", json!("把标题填成蓝天")),
            (
                "/controls",
                json!([route["controls"][1], route["controls"][0]]),
            ),
            ("/controls", json!([route["controls"][0]])),
        ] {
            let mut invalid = route.clone();
            *invalid.pointer_mut(pointer).unwrap() = value;
            assert!(!admit(invalid));
        }
        for key in ["app", "ask"] {
            let mut invalid = route.clone();
            invalid[key] = json!("另一个目标");
            assert!(!admit(invalid));
        }
    }

    #[test]
    fn decline_unsafe_fields_and_dont_discard_later_clauses() {
        for text in [
            "把密码填成蓝天然后打开网格",
            "把标题填成蓝天然后打开网格然后发送",
            "把标题填成蓝天然后关闭标题",
            "把标题填成蓝天然后打开网格吗？",
            "在别的窗口里把标题填成蓝天然后打开网格",
            "把标题填成“蓝天」然后打开网格",
            "把标题填成蓝天然后打开网格然后输入停止",
        ] {
            assert!(hint(text).is_none(), "{text}");
        }
    }
}
