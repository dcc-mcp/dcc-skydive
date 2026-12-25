use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

// The wire format has no paths, scripts, application identifiers, handles,
// authorization flags or auto-approval commands. All coordinates use one frame.
#[derive(Deserialize, Debug)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Step {
    Move {
        point: [u16; 2],
    },
    MiddleClick {
        point: [u16; 2],
    },
    Click {
        point: [u16; 2],
        #[serde(default)]
        modifiers: Vec<String>,
    },
    DoubleClick {
        point: [u16; 2],
    },
    RightClick {
        point: [u16; 2],
    },
    Drag {
        from: [u16; 2],
        to: [u16; 2],
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    Scroll {
        point: [u16; 2],
        lines: i16,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    Press {
        keys: String,
    },
    Type {
        text: String,
    },
    SetField(super::field::Edit),
    NumericFields(super::numbers::Fields),
    ExchangePath {
        part: super::exchange::PathPart,
    },
    Zoom {
        rect: [u16; 4],
    },
    LockRoi {
        rect: [u16; 4],
    },
    ClearRoi,
    Wait,
    Done {
        evidence: String,
    },
    Ask {
        question: String,
    },
    Reply {
        message: String,
        #[serde(default = "default_continue_task")]
        continue_task: bool,
    },
}

fn default_continue_task() -> bool {
    true
}
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct Next {
    #[serde(default)]
    pub requested_app: Option<String>,
    pub purpose: String,
    pub risk: Risk,
    pub step: Step,
    #[serde(default)]
    pub note: Option<String>,
}
#[derive(Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
pub(super) enum Risk {
    Routine,
    Review,
    Blocked,
}

fn modifier_keys(words: &[String]) -> Result<Vec<String>> {
    if words.is_empty() {
        return Ok(vec![]);
    }
    ensure!(
        cfg!(windows)
            && words.len() <= 3
            && words.iter().all(|item| matches!(
                item.to_ascii_lowercase().as_str(),
                "shift" | "alt" | "ctrl" | "control"
            )),
        "{}",
        tr!("computer.input_unsupported_modifier")
    );
    crate::shortcut::modifiers(&words.join(" ")).context(tr!("computer.input_invalid_modifier"))
}

fn pixel(n: u16, len: u32) -> Result<u32> {
    ensure!(
        n < 1000 && len >= 2,
        "{}",
        tr!("computer.input_coord_out_of_range")
    );
    Ok(((n as u64 * len as u64 + 500) / 1000).min(u64::from(len - 1)) as u32)
}

pub(super) fn literal_allowed(text: &str, goal: &str) -> bool {
    let numeric = text.len() <= 48
        && text
            .chars()
            .all(|c| c.is_ascii_digit() || " -+.,".contains(c));
    (numeric || goal.contains(text))
        && !text.trim().is_empty()
        && text.len() <= 512
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || " .,-_+".contains(c))
}

impl Next {
    pub(super) fn new(
        requested_app: Option<String>,
        purpose: String,
        risk: Risk,
        step: Step,
    ) -> Self {
        Self {
            requested_app,
            purpose,
            risk,
            step,
            note: None,
        }
    }
    pub(super) fn with_note(mut self, note: Option<String>) -> Self {
        self.note = note.filter(|s| !s.trim().is_empty());
        self
    }
    pub fn routine(&self) -> bool {
        matches!(self.risk, Risk::Routine)
            && !self.purpose.trim().is_empty()
            && self.purpose.chars().count() <= 140
            && ![
                "终端",     // i18n-allow
                "脚本",     // i18n-allow
                "命令行",   // i18n-allow
                "凭据",     // i18n-allow
                "密码",     // i18n-allow
                "删除",     // i18n-allow
                "付款",     // i18n-allow
                "支付",     // i18n-allow
                "购买",     // i18n-allow
                "发送邮件", // i18n-allow
                "发布",     // i18n-allow
                "上传",     // i18n-allow
                "下载",     // i18n-allow
                "安装",     // i18n-allow
                "设置权限", // i18n-allow
                "授权登录", // i18n-allow
                "shell",
                "terminal",
                "command line",
                "script",
                "password",
                "buy ",
                "purchase",
                "payment",
                "delete",
                "publish",
                "credential",
                "sign in",
                "execute code",
                "install ",
            ]
            .iter()
            .any(|k| self.purpose.to_lowercase().contains(k))
    }
}
impl Step {
    /// A negative constraint can only reduce the planner's authority.
    /// It never supplies a target or selects an action.
    pub fn respects_user_limit(&self, goal: &str, purpose: &str) -> bool {
        let words = crate::intent::normalize(goal);
        if matches!(self, Self::Click { .. }) && named_click_exception(&words, purpose) {
            return true;
        }
        let hover_only = [
            "不要点击",   // i18n-allow
            "不要单击",   // i18n-allow
            "不要按下",   // i18n-allow
            "只悬停",     // i18n-allow
            "别点击",     // i18n-allow
            "只移动鼠标", // i18n-allow
            "withoutclicking",
            "donotclick",
            "don'tclick",
            "hoveronly",
        ]
        .iter()
        .any(|phrase| words.contains(phrase));
        !hover_only || matches!(self, Self::Move { .. })
    }
    pub fn input(&self, [w, h]: [u32; 2], goal: &str) -> Result<Value> {
        let pt =
            |p: &[u16; 2]| -> Result<Value> { Ok(json!({"x":pixel(p[0],w)?,"y":pixel(p[1],h)?})) };
        let mut a = match self {
            Self::Move { point } => {
                let mut body = pt(point)?;
                body["action"] = json!("move");
                body
            }
            Self::MiddleClick { point } => {
                ensure!(
                    cfg!(windows),
                    "{}",
                    tr!("computer.input_middle_click_unsupported")
                );
                let mut body = pt(point)?;
                body["action"] = json!("click");
                body["button"] = json!("middle");
                body
            }
            Self::Click { point, modifiers } => {
                let mut body = pt(point)?;
                body["action"] = json!("click");
                body["button"] = json!("left");
                if !modifiers.is_empty() {
                    body["modifiers"] = json!(modifier_keys(modifiers)?)
                }
                body
            }
            Self::DoubleClick { point } | Self::RightClick { point } => {
                ensure!(cfg!(windows), "{}", tr!("computer.input_mouse_unsupported"));
                let mut body = pt(point)?;
                let right = matches!(self, Self::RightClick { .. });
                body["action"] = json!(if right { "right_click" } else { "double_click" });
                body["button"] = json!(if right { "right" } else { "left" });
                body
            }
            Self::Drag {
                from,
                to,
                button,
                modifiers,
            } => {
                let button = button.as_deref().unwrap_or("left");
                ensure!(
                    matches!(button, "left" | "middle" | "right") && from != to,
                    "{}",
                    tr!("computer.input_invalid_drag")
                );
                let mut a = json!({"action":"drag","button":button,"path":[pt(from)?,pt(to)?],"duration_ms":220});
                if !modifiers.is_empty() {
                    a["modifiers"] = json!(modifier_keys(modifiers)?);
                }
                a
            }
            Self::Scroll {
                point,
                lines,
                modifiers,
            } => {
                ensure!(
                    cfg!(windows) && (-12..=12).contains(lines) && *lines != 0,
                    "{}",
                    tr!("computer.input_scroll_range")
                );
                let mut body = pt(point)?;
                body["action"] = json!("scroll");
                body["scroll_y"] = json!(lines);
                body["scroll_by"] = json!("line");
                if !modifiers.is_empty() {
                    body["modifiers"] = json!(modifier_keys(modifiers)?);
                }
                body
            }
            Self::Press { keys } => {
                let chord = crate::shortcut::chord(keys)
                    .context(tr!("computer.input_shortcut_unsupported"))?;
                let main = chord.last().context(tr!("computer.input_key_missing"))?;
                let ctrl = chord
                    .iter()
                    .any(|k| k.to_lowercase().contains("ctrl") || k == "Cmd");
                let alt = chord.iter().any(|k| k.eq_ignore_ascii_case("Alt"));
                ensure!(
                    !chord.iter().any(|k| k.ends_with("Win")
                        || matches!(k.as_str(), "Delete" | "PrintScreen" | "Escape"))
                        && !(alt && main.eq_ignore_ascii_case("F4"))
                        && !(ctrl
                            && matches!(
                                main.as_str(),
                                "O" | "N" | "S" | "P" | "W" | "Q" | "X" | "V" | "L" | "R"
                            )),
                    "{}",
                    tr!("computer.input_key_risky")
                );
                if !cfg!(windows) {
                    json!({"action":"key_sequence","keys":[chord.join("+")]})
                } else {
                    json!({"action":if chord.len()==1{"keypress"}else{"keyboard_shortcut"},"keys":chord})
                }
            }
            Self::Type { text } => {
                ensure!(
                    cfg!(windows) && literal_allowed(text, goal),
                    "{}",
                    tr!("computer.input_literal_only")
                );
                json!({"action":"type","text":text})
            }
            _ => bail!("{}", tr!("computer.input_action_not_allowed")),
        };
        a["input_kind"] = json!("raw_input");
        a["delivery_mode"] = json!("foreground");
        a["intent"] = json!("DCC Buddy user-delegated visual action in an exact window");
        Ok(a)
    }
}

// A narrow exception for two explicit, distinct names. A global ban, a
// missing label or a proposed purpose naming the excluded control still
// blocks the click. This cannot authorize typing or other input.
fn named_click_exception(goal: &str, purpose: &str) -> bool {
    let goal = goal.trim_end_matches(['。', '！', '!', '.']); // i18n-allow
    let Some((positive, negative)) = goal.split_once([
        '，', /* i18n-allow */
        ',', '；', /* i18n-allow */
        ';',
    ]) else {
        return false;
    };
    let Some(want) = positive
        .strip_prefix("点击") // i18n-allow
        .or_else(|| positive.strip_prefix("请点击" /* i18n-allow */))
    else {
        return false;
    };
    let Some(excluded) = negative
        .strip_prefix("不要点击") // i18n-allow
        .or_else(|| negative.strip_prefix("别点击" /* i18n-allow */))
    else {
        return false;
    };
    let label = |s: &str| {
        !s.is_empty()
            && s.chars().count() <= 32
            && s.chars().all(char::is_alphanumeric)
            && ![
                "点击", // i18n-allow
                "单击", // i18n-allow
                "悬停", // i18n-allow
                "任何", // i18n-allow
                "所有", // i18n-allow
                "其他", // i18n-allow
                "鼠标", // i18n-allow
                "一下", // i18n-allow
                "它",   // i18n-allow
            ]
            .iter()
            .any(|w| s.contains(w))
    };
    let purpose = crate::intent::normalize(purpose);
    label(want)
        && label(excluded)
        && !want.contains(excluded)
        && !excluded.contains(want)
        && purpose.contains(want)
        && !purpose.contains(excluded)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_named_exclusion_is_not_a_global_click_prohibition() {
        let goal = "点击确定，不要点击取消";
        let click = Step::Click {
            point: [1, 2],
            modifiers: vec![],
        };
        assert!(click.respects_user_limit(goal, "点击确定按钮"));
        assert!(!click.respects_user_limit(goal, "点击取消按钮"));
        assert!(!click.respects_user_limit(goal, "选择按钮"));
        assert!(!click.respects_user_limit("点击确定，不要点击任何位置", "点击确定"));
        assert!(!click.respects_user_limit("点击确定，不要点击", "点击确定"));
        assert!(
            !Step::Press {
                keys: "Enter".into()
            }
            .respects_user_limit(goal, "点击确定")
        );
    }
    #[test]
    #[cfg(windows)]
    fn visual_scroll_preserves_explicit_modifiers_without_inventing_keys() {
        let scroll = |keys: &[&str]| {
            serde_json::from_value::<Step>(
                json!({"action":"scroll","point":[400,500],"lines":-3,"modifiers":keys}),
            )
            .unwrap()
            .input([800, 600], "")
        };
        let zoom = scroll(&["Ctrl"]).unwrap();
        assert_eq!(zoom["modifiers"], json!(["Ctrl"]));
        assert_eq!(zoom["scroll_y"], -3);
        assert!(scroll(&[]).unwrap().get("modifiers").is_none());
        assert!(scroll(&["Win"]).is_err());
        assert!(scroll(&["Shift", "Shift"]).is_err());
    }
    #[test]
    fn a_hover_never_includes_a_button_or_modifier() {
        let input = Step::Move { point: [220, 310] }
            .input([1000, 1000], "")
            .unwrap();
        assert_eq!(input["action"], "move");
        assert!(input.get("button").is_none() && input.get("modifiers").is_none());
        for goal in [
            "请悬停在此处，不要点击",
            "Hover only",
            "Move without clicking",
        ] {
            assert!(Step::Move { point: [1, 2] }.respects_user_limit(goal, "移动"));
            assert!(
                !Step::Click {
                    point: [1, 2],
                    modifiers: vec![]
                }
                .respects_user_limit(goal, "点击")
            );
            assert!(
                !Step::Press {
                    keys: "Enter".into()
                }
                .respects_user_limit(goal, "按键")
            );
        }
        assert!(
            serde_json::from_str::<Step>(r#"{"action":"move","point":[2,3],"button":"left"}"#)
                .is_err()
        );
    }
    #[test]
    fn coordinate_mapping_is_relative_to_captured_window() {
        let a = Step::Click {
            point: [500, 250],
            modifiers: vec![],
        }
        .input([3840, 2088], "")
        .unwrap();
        assert_eq!(a["x"], 1920);
        assert_eq!(a["y"], 522);
        assert!(pixel(1000, 800).is_err());
        assert!(
            serde_json::from_str::<Step>(r#"{"action":"click","point":[1,2],"pid":11}"#).is_err()
        );
    }
    #[test]
    fn drag_uses_responsive_default_duration() {
        let drag = Step::Drag {
            from: [100, 200],
            to: [400, 200],
            button: None,
            modifiers: vec![],
        }
        .input([1000, 1000], "")
        .unwrap();
        assert_eq!(drag["action"], "drag");
        assert_eq!(drag["duration_ms"], 220);
    }
    #[test]
    fn reject_commands_even_from_a_model() {
        for keys in ["Win+R", "Ctrl+V", "Alt+F4", "Ctrl+S", "Shift+Delete"] {
            assert!(
                Step::Press { keys: keys.into() }
                    .input([100, 100], "")
                    .is_err(),
                "{keys}"
            );
        }
        assert!(
            Step::Type {
                text: "run()".into()
            }
            .input([100, 100], "run()")
            .is_err()
        );
        assert!(
            Step::Type {
                text: "unrequested".into()
            }
            .input([100, 100], "")
            .is_err()
        );
        assert!(serde_json::from_str::<Step>(r#"{"action":"script","text":"x"}"#).is_err());
    }
}
