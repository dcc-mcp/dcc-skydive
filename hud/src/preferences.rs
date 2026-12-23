//! Preferences belong to this launcher, never the user's global agent or device.
use crate::{
    host::Choice,
    intent::{Action, Intent, normalize},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

#[derive(Default, Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Speech {
    #[default]
    Local,
    Codex,
    Helium,
}

#[derive(Default, Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Media {
    #[default]
    Desktop,
    Rust,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    pub speech: Speech,
    pub media: Media,
    pub direct: bool,
    pub computer: bool,
    pub share_text: bool,
    pub sounds: bool,
    pub choice: Choice,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            speech: Speech::Local,
            media: Media::Desktop,
            direct: true,
            computer: false,
            share_text: false,
            sounds: true,
            choice: Choice::initial(),
        }
    }
}
impl Preferences {
    fn path() -> Result<PathBuf> {
        Ok(crate::hotkeys::settings_dir()?.join("voice.json"))
    }
    pub fn load(desktop: Option<&crate::host::Desktop>, locked: bool) -> Self {
        let mut prefs = Self::path()
            .ok()
            .and_then(|p| fs::read(p).ok())
            .filter(|v| v.len() < 8192)
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .filter(|v| v.validate().is_ok())
            .unwrap_or_default();
        if let Some(ctx) = desktop {
            if prefs.choice.agent != ctx.choice.agent {
                prefs.computer = false;
                prefs.share_text = false;
            }
            prefs.choice = ctx.choice.clone();
            if prefs.speech == Speech::Helium && !crate::helium::selected(&prefs.choice) {
                prefs.speech = Speech::Local;
            }
        } else if std::env::var_os("DCC_BUDDY_AGENT").is_some() {
            if prefs.choice.agent != Choice::initial().agent {
                prefs.computer = false;
                prefs.share_text = false;
            }
            prefs.choice = Choice::initial();
            if prefs.speech == Speech::Helium && !crate::helium::selected(&prefs.choice) {
                prefs.speech = Speech::Local;
            }
        }
        if locked {
            prefs.speech = Speech::Local;
            prefs.share_text = false;
            prefs.computer = false;
        }
        prefs
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(!self.computer || self.direct, "电脑操作需要开启直接执行");
        dcc_skydive::cuemesh::checked_id(&self.choice.agent)?;
        for s in [&self.choice.model, &self.choice.effort, &self.choice.tier] {
            ensure!(
                s.len() <= 200 && !s.chars().any(char::is_control),
                "模型参数无效"
            );
        }
        ensure!(
            self.speech != Speech::Helium || crate::helium::selected(&self.choice),
            "原声指令需要选择 Antigravity 的 Gemini Helium"
        );
        if crate::helium::selected(&self.choice) {
            crate::helium::validate(&self.choice)?;
        }
        Ok(())
    }
    pub fn store(&self) -> Result<()> {
        self.validate()?;
        let path = Self::path()?;
        fs::create_dir_all(crate::hotkeys::settings_dir()?)?;
        let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        if let Err(error) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(tmp);
            return Err(error.into());
        }
        Ok(())
    }
}

// Only operations with an explicit postcondition and a fresh host readback
// are eligible. A model cannot promote a click or a shortcut into this set.
fn direct_action(a: &Action) -> bool {
    match a {
        Action::Batch(actions) => {
            (2..=8).contains(&actions.len())
                && actions
                    .iter()
                    .all(|a| matches!(a, Action::Fill(..) | Action::Check(..)) && direct_action(a))
        }
        Action::Document(op) => op.validate().is_ok(),
        Action::Fill(name, _) | Action::Check(name, _) => {
            let name = normalize(name);
            !name.is_empty()
                && ![
                    "密码",
                    "验证码",
                    "密钥",
                    "支付",
                    "购买",
                    "确认",
                    "删除",
                    "发送",
                    "共享",
                    "发布",
                    "授权",
                    "管理员",
                    "终端",
                    "命令",
                    "脚本",
                    "password",
                    "secret",
                    "pin",
                    "token",
                    "apikey",
                    "delete",
                    "submit",
                    "publish",
                    "upload",
                    "purchase",
                    "checkout",
                    "send",
                    "consent",
                    "permission",
                    "approve",
                    "admin",
                    "terminal",
                    "command",
                    "script",
                ]
                .iter()
                .any(|word| name.contains(word))
        }
        _ => false,
    }
}
pub fn direct(intent: &Intent, enabled: bool, recorded: bool, fixture_authorized: bool) -> bool {
    enabled
        && (!recorded || fixture_authorized)
        && matches!(intent,Intent::Act(a) if direct_action(a))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_verifiable_operations_can_run_without_an_extra_click() {
        let edit = Intent::Act(Action::Fill("标题".into(), "蓝天".into()));
        assert!(direct(&edit, true, false, false));
        assert!(!direct(&edit, false, false, false));
        assert!(!direct(&edit, true, true, false));
        assert!(direct(&edit, true, true, true));
        for action in [
            Action::Click("Send".into()),
            Action::Fill("账号密码".into(), "x".into()),
            Action::Check("允许授权".into(), true),
            Action::Keys(vec!["Win".into(), "R".into()]),
            Action::Toggle("grid".into()),
            Action::Batch(vec![
                Action::Check("Grid".into(), true),
                Action::Click("Apply".into()),
            ]),
        ] {
            assert!(!direct(&Intent::Act(action), true, false, false))
        }
    }
}
