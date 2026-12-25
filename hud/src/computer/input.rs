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
        "不支持这组修饰键"
    );
    crate::shortcut::modifiers(&words.join(" ")).context("无效修饰键")
}

fn pixel(n: u16, len: u32) -> Result<u32> {
    ensure!(n < 1000 && len >= 2, "模型返回越界位置，已拒绝");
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
                "终端",
                "脚本",
                "命令行",
                "凭据",
                "密码",
                "删除",
                "付款",
                "支付",
                "购买",
                "发送邮件",
                "发布",
                "上传",
                "下载",
                "安装",
                "设置权限",
                "授权登录",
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
            "不要点击",
            "不要单击",
            "不要按下",
            "只悬停",
            "别点击",
            "只移动鼠标",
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
                ensure!(cfg!(windows), "当前平台无法核实中键点击");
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
                ensure!(cfg!(windows), "此平台当前不能验证该鼠标操作");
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
                    "无效拖动"
                );
                let mut a = json!({"action":"drag","button":button,"path":[pt(from)?,pt(to)?],"duration_ms":380});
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
                    "请缩小滚动范围"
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
                let chord = crate::shortcut::chord(keys).context("无法在当前窗口执行这个快捷键")?;
                let main = chord.last().context("缺少按键")?;
                let ctrl = chord
                    .iter()
                    .any(|k| k.to_lowercase().contains("ctrl") || k == "Cmd");
                ensure!(
                    !chord.iter().any(|k| k.ends_with("Win")
                        || matches!(k.as_str(), "Delete" | "PrintScreen" | "Escape"))
                        && !(ctrl
                            && matches!(
                                main.as_str(),
                                "O" | "N" | "S" | "P" | "W" | "Q" | "X" | "V" | "L" | "R"
                            )),
                    "此键可能离开窗口或产生不可逆操作，请手动确认"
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
                    "仅允许输入目标原文或普通数字，不输入代码"
                );
                json!({"action":"type","text":text})
            }
            _ => bail!("该步骤不能转为键鼠动作"),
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
    let goal = goal.trim_end_matches(['。', '！', '!', '.']);
    let Some((positive, negative)) = goal.split_once(['，', ',', '；', ';']) else {
        return false;
    };
    let Some(want) = positive
        .strip_prefix("点击")
        .or_else(|| positive.strip_prefix("请点击"))
    else {
        return false;
    };
    let Some(excluded) = negative
        .strip_prefix("不要点击")
        .or_else(|| negative.strip_prefix("别点击"))
    else {
        return false;
    };
    let label = |s: &str| {
        !s.is_empty()
            && s.chars().count() <= 32
            && s.chars().all(char::is_alphanumeric)
            && ![
                "点击", "单击", "悬停", "任何", "所有", "其他", "鼠标", "一下", "它",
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
