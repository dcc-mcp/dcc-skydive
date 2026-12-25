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
    /// Direct Computer Use during an explicitly started Codex call only.
    /// Never extend a voice choice to local dictation or typed text.
    pub call_control: bool,
    pub share_text: bool,
    pub sounds: bool,
    /// UI language: "auto" follows the OS, otherwise a supported locale tag.
    pub language: String,
    pub choice: Choice,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            speech: Speech::Local,
            media: Media::Desktop,
            direct: true,
            computer: false,
            call_control: false,
            share_text: false,
            sounds: true,
            language: "auto".into(),
            choice: Choice::initial(),
        }
    }
}
impl Preferences {
    fn path() -> Result<PathBuf> {
        Ok(crate::hotkeys::settings_dir()?.join("voice.json"))
    }
    /// Read only the saved UI language, before the full preferences load.
    pub fn stored_language() -> Option<String> {
        let raw = fs::read(Self::path().ok()?).ok()?;
        let value: serde_json::Value = serde_json::from_slice(&raw).ok()?;
        value["language"].as_str().map(str::to_owned)
    }
    pub fn load(desktop: Option<&crate::host::Desktop>, locked: bool) -> Self {
        let choice = desktop.map(|ctx| ctx.choice.clone()).or_else(|| {
            std::env::var("DCC_BUDDY_AGENT")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(|_| Choice::initial())
        });
        let saved = Self::path().ok().map(fs::read);
        let standalone = choice.is_none() && std::env::var_os("DCC_BUDDY_SESSION").is_none();
        let fresh = matches!(&saved, Some(Err(e)) if e.kind()==std::io::ErrorKind::NotFound);
        let mut prefs = Self::resolve(saved, choice, locked);
        if fresh && standalone && prefs.call_control && prefs.choice.model.is_empty() {
            let models = crate::host::local_models();
            prefs.prefer_terra(&models);
        }
        prefs
    }
    fn prefer_terra(&mut self, models: &[crate::host::Model]) {
        apply_default_codex_model(&mut self.choice, models);
    }

    fn resolve(
        saved: Option<std::io::Result<Vec<u8>>>,
        choice: Option<Choice>,
        locked: bool,
    ) -> Self {
        // An unreadable, malformed or older local preference must never
        // become a network opt-in. Only a genuinely new profile starts here.
        let fresh = matches!(&saved, Some(Err(e)) if e.kind()==std::io::ErrorKind::NotFound);
        let mut prefs = saved
            .and_then(Result::ok)
            .filter(|v| v.len() < 8192)
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .filter(|v| v.validate().is_ok())
            .unwrap_or_default();
        if let Some(choice) = choice {
            prefs.select_context(choice);
        }
        if fresh && !locked && prefs.choice.agent == "codex" {
            prefs.speech = Speech::Codex;
            prefs.call_control = true;
            if cfg!(target_os = "linux") {
                prefs.media = Media::Rust;
            }
        }
        if locked {
            prefs.speech = Speech::Local;
            prefs.share_text = false;
            prefs.computer = false;
            prefs.call_control = false;
        }
        prefs
    }
    pub fn select_context(&mut self, choice: Choice) {
        if self.choice.agent != choice.agent {
            self.computer = false;
            self.share_text = false;
            if self.call_control {
                self.call_control = false;
                self.speech = Speech::Local;
            }
        }
        self.choice = choice;
        if self.speech == Speech::Helium && !crate::helium::selected(&self.choice) {
            self.speech = Speech::Local;
        }
    }
    pub fn controls_call(&self) -> bool {
        self.computer || (self.call_control && self.speech == Speech::Codex && self.direct)
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.language == "auto" || crate::i18n::SUPPORTED.contains(&self.language.as_str()),
            "unsupported language {}",
            self.language
        );
        ensure!(!self.computer || self.direct, "电脑操作需要开启直接执行");
        ensure!(
            !self.call_control || (self.direct && self.speech == Speech::Codex && !self.computer),
            "通话直接操作需要选择 Codex 通话"
        );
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

pub(crate) fn apply_default_codex_model(choice: &mut Choice, models: &[crate::host::Model]) {
    const TERRA: &str = "gpt-6.1-terra";
    if choice.agent == "codex"
        && choice.model.is_empty()
        && models.iter().any(|item| item.value == TERRA)
    {
        choice.model = TERRA.into();
        if choice.effort.is_empty() {
            choice.effort = "low".into();
        }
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
    fn terra_default_requires_a_catalog_entry_and_preserves_explicit_models() {
        let mut p = Preferences {
            choice: Choice {
                agent: "codex".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        p.prefer_terra(&[]);
        assert!(p.choice.model.is_empty());
        let catalog = [crate::host::Model {
            value: "gpt-6.1-terra".into(),
            label: "Terra".into(),
        }];
        p.prefer_terra(&catalog);
        assert_eq!(p.choice.model, "gpt-6.1-terra");
        assert_eq!(p.choice.effort, "low");
        p.choice.model = "explicit".into();
        p.prefer_terra(&catalog);
        assert_eq!(p.choice.model, "explicit");
    }
    #[test]
    fn native_first_use_is_call_only_and_keeps_the_selected_model() {
        let missing = || Some(Err(std::io::Error::from(std::io::ErrorKind::NotFound)));
        let choice = Choice {
            agent: "codex".into(),
            model: "gpt-6.1-terra".into(),
            effort: "low".into(),
            tier: String::new(),
        };
        let mut p = Preferences::resolve(missing(), Some(choice.clone()), false);
        assert_eq!(p.speech, Speech::Codex);
        assert_eq!(p.choice, choice);
        assert!(p.direct && p.controls_call());
        assert!(!p.computer && !p.share_text);
        assert!(p.validate().is_ok());
        p.select_context(Choice {
            agent: "another".into(),
            ..Default::default()
        });
        assert!(!p.controls_call());
        assert_eq!(p.speech, Speech::Local);
        let locked = Preferences::resolve(missing(), Some(choice), true);
        assert!(!locked.controls_call());
        assert_eq!(locked.speech, Speech::Local);
    }
    #[test]
    fn local_saved_or_unreadable_settings_never_enable_native_calls() {
        let choice = Choice {
            agent: "codex".into(),
            ..Default::default()
        };
        for source in [
            None,
            Some(Ok(Vec::new())),
            Some(Ok(b"{}".to_vec())),
            Some(Ok(
                br#"{"speech":"local","direct":true,"computer":false}"#.to_vec()
            )),
            Some(Err(std::io::Error::from(
                std::io::ErrorKind::PermissionDenied,
            ))),
        ] {
            let p = Preferences::resolve(source, Some(choice.clone()), false);
            assert_eq!(p.speech, Speech::Local);
            assert!(!p.controls_call() && !p.share_text);
        }
    }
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
