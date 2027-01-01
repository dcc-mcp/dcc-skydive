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
    /// Skydive-style voice-input-only default (`false`): listen by voice and
    /// reply visually via GuideKit without spoken TTS/audio chatter unless the
    /// user unmutes the speaker button.
    pub voice_reply: bool,
    /// Speaker diarization + voiceprint target-speaker focus policy (`off`,
    /// `adaptive`, or `strict_owner`) to reject background TV / bystander speech.
    pub speaker_focus: crate::voice::SpeakerFocusMode,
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
            voice_reply: false,
            speaker_focus: crate::voice::SpeakerFocusMode::Adaptive,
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
        Self::resolve(saved, choice, locked)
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
        ensure!(
            !self.computer || self.direct,
            "{}",
            tr!("app.prefs.computer_requires_direct")
        );
        ensure!(
            !self.call_control || (self.direct && self.speech == Speech::Codex && !self.computer),
            "{}",
            tr!("app.prefs.call_control_requires_codex")
        );
        dcc_skydive::cuemesh::checked_id(&self.choice.agent)?;
        for s in [&self.choice.model, &self.choice.effort, &self.choice.tier] {
            ensure!(
                s.len() <= 200 && !s.chars().any(char::is_control),
                "{}",
                tr!("app.prefs.invalid_model_params")
            );
        }
        ensure!(
            self.speech != Speech::Helium || crate::helium::selected(&self.choice),
            "{}",
            tr!("app.prefs.helium_required")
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
                    "密码",   // i18n-allow
                    "验证码", // i18n-allow
                    "密钥",   // i18n-allow
                    "支付",   // i18n-allow
                    "购买",   // i18n-allow
                    "确认",   // i18n-allow
                    "删除",   // i18n-allow
                    "发送",   // i18n-allow
                    "共享",   // i18n-allow
                    "发布",   // i18n-allow
                    "授权",   // i18n-allow
                    "管理员", // i18n-allow
                    "终端",   // i18n-allow
                    "命令",   // i18n-allow
                    "脚本",   // i18n-allow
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
    fn fresh_profile_does_not_infer_a_model_from_local_catalog() {
        const CHILD: &str = "DCC_SKYDIVE_MODEL_DEFAULT_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            // Exercise the actual startup entry with an isolated environment.
            let prefs = Preferences::load(None, false);
            assert_eq!(prefs.choice.agent, "codex");
            assert!(prefs.call_control);
            assert!(
                prefs.choice.model.is_empty(),
                "runtime default was overridden: {:?}",
                prefs.choice
            );
            assert!(prefs.choice.effort.is_empty());
            assert!(prefs.choice.run_options().get("model").is_none());
            return;
        }
        let home =
            std::env::temp_dir().join(format!("dcc-skydive-default-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&home).unwrap();
        let catalog = home.join("models_cache.json");
        fs::write(
            &catalog,
            serde_json::json!({"models":[
                {"slug":"gpt-6.1-terra","display_name":"Terra","visibility":"list"},
                {"slug":"arbitrary-next-model","display_name":"Next","visibility":"list"}
            ]})
            .to_string(),
        )
        .unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "preferences::tests::fresh_profile_does_not_infer_a_model_from_local_catalog",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("CODEX_HOME", &home)
            .env("LOCALAPPDATA", &home)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env_remove("DCC_BUDDY_AGENT")
            .env_remove("DCC_BUDDY_MODEL")
            .env_remove("DCC_BUDDY_EFFORT")
            .env_remove("DCC_BUDDY_TIER")
            .env_remove("DCC_BUDDY_SESSION")
            .output()
            .unwrap();
        fs::remove_file(catalog).unwrap();
        fs::remove_dir(home).unwrap();
        assert!(
            result.status.success(),
            "isolated startup failed: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn fresh_and_saved_choices_leave_defaults_to_the_runtime() {
        let missing = || Some(Err(std::io::Error::from(std::io::ErrorKind::NotFound)));
        for choice in [
            Choice {
                agent: "codex".into(),
                ..Default::default()
            },
            Choice {
                agent: "codex".into(),
                effort: "high".into(),
                ..Default::default()
            },
            Choice {
                agent: "codex".into(),
                model: "user-choice".into(),
                ..Default::default()
            },
            Choice {
                agent: "another-runtime".into(),
                model: "explicit-model".into(),
                effort: "custom-effort".into(),
                tier: "custom-tier".into(),
            },
        ] {
            let fresh = Preferences::resolve(missing(), Some(choice.clone()), false);
            assert_eq!(fresh.choice, choice);
            let saved =
                Preferences::resolve(Some(Ok(serde_json::to_vec(&fresh).unwrap())), None, false);
            assert_eq!(saved.choice, choice);
        }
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
