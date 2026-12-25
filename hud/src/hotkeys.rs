//! Global bindings are opt-in except for reveal and emergency stop. We register
//! only specific combinations, never a keyboard hook or an input recorder.
use anyhow::{Context, Result, bail, ensure};
use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Function {
    Chat,
    NewChat,
    Voice,
    PushToTalk,
    Microphone,
    Speaker,
    Messages,
    Hangup,
    Stop,
    Interrupt,
    Approve,
    Cancel,
    Settings,
}

type Registration = BTreeMap<u32, (Function, HotKey)>;
pub type Bindings = BTreeMap<Function, String>;

fn defaults() -> Bindings {
    use Function::*;
    let mut map: Bindings = [
        Chat, NewChat, Voice, PushToTalk, Microphone, Speaker, Messages, Hangup, Stop, Interrupt,
        Approve, Cancel, Settings,
    ]
    .into_iter()
    .map(|f| (f, String::new()))
    .collect();
    map.insert(Chat, "Ctrl+Alt+Space".into());
    map.insert(Stop, "Ctrl+Alt+Escape".into());
    map
}

fn parse(raw: &str) -> Result<HotKey> {
    let raw = raw.trim();
    ensure!(
        raw.len() <= 64 && !raw.chars().any(char::is_control),
        "{}",
        tr!("app.hotkeys.invalid_format")
    );
    let parts: Vec<_> = raw
        .split('+')
        .map(|s| match s.trim().to_ascii_lowercase().as_str() {
            "win" | "windows" | "command" | "super" | "meta" | "cmd" => "Super",
            "ctrl" | "control" => "Ctrl",
            "alt" | "option" => "Alt",
            "shift" => "Shift",
            _ => s.trim(),
        })
        .collect();
    let shortcut = parts
        .join("+")
        .parse::<HotKey>()
        .map_err(|_| anyhow::anyhow!("{}", tr!("app.hotkeys.unrecognized", raw = raw)))?;
    let modifiers = shortcut.mods;
    let count = modifiers.bits().count_ones() as usize;
    ensure!(
        count + 1 == parts.len(),
        "{}",
        tr!("app.hotkeys.duplicate_modifier")
    );
    let hardware = matches!(
        shortcut.key,
        Code::F13
            | Code::F14
            | Code::F15
            | Code::F16
            | Code::F17
            | Code::F18
            | Code::F19
            | Code::F20
            | Code::F21
            | Code::F22
            | Code::F23
            | Code::F24
    );
    ensure!(
        hardware || count >= 2,
        "{}",
        tr!("app.hotkeys.need_two_modifiers")
    );
    let ctrl_alt = Modifiers::CONTROL | Modifiers::ALT;
    let ctrl_shift = Modifiers::CONTROL | Modifiers::SHIFT;
    ensure!(
        !(matches!(shortcut.key, Code::Delete) && modifiers.contains(ctrl_alt)
            || matches!(shortcut.key, Code::Escape) && modifiers.contains(ctrl_shift)
            || matches!(shortcut.key, Code::Tab | Code::F12)
            || matches!(shortcut.key, Code::KeyS) && modifiers == ctrl_shift
            || modifiers.contains(Modifiers::META | Modifiers::SHIFT)
                && matches!(
                    shortcut.key,
                    Code::KeyS | Code::Digit3 | Code::Digit4 | Code::Digit5
                )),
        "{}",
        tr!("app.hotkeys.reserved_combo", raw = raw)
    );
    Ok(shortcut)
}

fn proposed(bindings: &Bindings) -> Result<Registration> {
    let mut result = Registration::new();
    for (&action, text) in bindings {
        if text.trim().is_empty() {
            continue;
        }
        let key = parse(text)?;
        ensure!(
            result.insert(key.id(), (action, key)).is_none(),
            "{}",
            tr!("app.hotkeys.conflict_assigned", text = text)
        );
    }
    Ok(result)
}

pub(crate) fn settings_dir() -> Result<PathBuf> {
    #[cfg(windows)]
    let base = PathBuf::from(
        std::env::var_os("LOCALAPPDATA").context(tr!("app.hotkeys.app_data_missing"))?,
    );
    #[cfg(target_os = "macos")]
    let base = PathBuf::from(std::env::var_os("HOME").context(tr!("app.hotkeys.home_missing"))?)
        .join("Library/Application Support");
    #[cfg(target_os = "linux")]
    let base = crate::host::xdg_home("XDG_CONFIG_HOME", ".config")?;
    Ok(base.join("DccBuddy/Voice/Settings"))
}
fn file() -> Result<PathBuf> {
    Ok(settings_dir()?.join("hotkeys.json"))
}
fn write(settings: &Bindings) -> Result<()> {
    let path = file()?;
    let folder = path
        .parent()
        .context(tr!("app.hotkeys.settings_dir_missing"))?;
    std::fs::create_dir_all(folder)?;
    let tmp = folder.join(format!("keys-{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(settings)?)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(tmp);
        return Err(e.into());
    }
    Ok(())
}

pub struct Hotkeys {
    manager: Option<GlobalHotKeyManager>,
    desired: Bindings,
    active: Registration,
    warning: String,
}

impl Hotkeys {
    pub fn setup(callback: impl Fn(u32, bool) + Send + Sync + 'static) -> Self {
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            callback(event.id, event.state == HotKeyState::Pressed);
        }));
        let manager = GlobalHotKeyManager::new().ok();
        let mut desired = defaults();
        let mut warning = String::new();
        if let Ok(path) = file()
            && path.exists()
        {
            match std::fs::read(path)
                .ok()
                .and_then(|b| serde_json::from_slice::<Bindings>(&b).ok())
            {
                Some(saved) => desired.extend(saved),
                None => warning = tr!("app.hotkeys.corrupt_defaults"),
            }
        }
        let mut active = Registration::new();
        if let Some(native) = &manager {
            match proposed(&desired) {
                Ok(list) => {
                    for (id, (action, key)) in list {
                        if native.register(key).is_ok() {
                            active.insert(id, (action, key));
                        } else {
                            #[cfg(target_os = "macos")]
                            let _ = native.unregister(key);
                            warning
                                .push_str(&tr!("app.hotkeys.in_use_prefix", key = desired[&action]))
                        }
                    }
                }
                Err(e) => warning = e.to_string(),
            }
        } else {
            warning = tr!("app.hotkeys.unavailable");
        }
        Self {
            manager,
            desired,
            active,
            warning,
        }
    }
    pub fn action(&self, id: u32) -> Option<Function> {
        self.active.get(&id).map(|pair| pair.0)
    }
    pub fn info(&self) -> Value {
        json!({"bindings":self.desired,"warning":self.warning,"available":self.manager.is_some(),"active":self.active.values().map(|(f,_)|*f).collect::<Vec<_>>()})
    }
    pub fn save(&mut self, bindings: Bindings) -> Result<()> {
        let native = self
            .manager
            .as_ref()
            .context(tr!("app.hotkeys.unavailable"))?;
        ensure!(
            bindings.keys().eq(defaults().keys()),
            "{}",
            tr!("app.hotkeys.incomplete_list")
        );
        let proposed = proposed(&bindings)?;
        let mut acquired = Vec::new();
        // Reserve new keys before releasing any of the user's working shortcuts.
        for (id, (action, key)) in &proposed {
            if !self.active.contains_key(id) {
                if native.register(*key).is_err() {
                    #[cfg(target_os = "macos")]
                    let _ = native.unregister(*key);
                    for k in acquired {
                        let _ = native.unregister(k);
                    }
                    bail!("{}", tr!("app.hotkeys.in_use_kept", key = bindings[action]))
                }
                acquired.push(*key);
            }
        }
        if let Err(e) = write(&bindings) {
            for k in acquired {
                let _ = native.unregister(k);
            }
            return Err(e).context(tr!("app.hotkeys.save_failed_kept"));
        }
        self.warning.clear();
        for (id, (_, key)) in &self.active {
            if !proposed.contains_key(id) && native.unregister(*key).is_err() {
                self.warning = tr!("app.hotkeys.unregister_failed");
            }
        }
        self.desired = bindings;
        self.active = proposed;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keys_are_explicit_with_no_default_capture() {
        let registered = proposed(&defaults()).unwrap();
        assert_eq!(registered.len(), 2);
        assert!(
            registered
                .values()
                .all(|(f, _)| matches!(f, Function::Chat | Function::Stop))
        );
        for reserved in [
            "w",
            "space",
            "Alt+Tab",
            "ctrl+s",
            "Shift+W",
            "ctrl+alt+delete",
            "CTRL+Shift+Esc",
            "ctrl+control+K",
            "ctrl+shift+s",
            "Win+Shift+S",
        ] {
            assert!(parse(reserved).is_err(), "{reserved}");
        }
        for accepted in [
            "F13",
            "F24",
            "Ctrl+Alt+Space",
            "Ctrl+Shift+Alt+Win+F24",
            "Command+Option+K",
        ] {
            assert!(parse(accepted).is_ok(), "{accepted}");
        }
    }
    #[test]
    fn keys_cannot_be_double_assigned_even_with_aliases() {
        let mut settings = defaults();
        settings.insert(Function::Voice, "alt+control+space".into());
        assert!(proposed(&settings).is_err());
        settings.insert(Function::Voice, "".into());
        assert!(proposed(&settings).is_ok());
        assert_eq!(
            serde_json::from_value::<Bindings>(json!(&settings)).unwrap(),
            settings
        );
    }
}
