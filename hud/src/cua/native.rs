//! Contract for the exact-window pixels route in the pinned DCC-CUA build.
//! Capabilities available through other upstream transports do not grant
//! permission here. Use the same profile for planning and dispatch.
use super::{Scope, VERSION};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Native {
    Windows,
    Mac,
    X11,
}
pub(crate) const NATIVE: Native = if cfg!(windows) {
    Native::Windows
} else if cfg!(target_os = "macos") {
    Native::Mac
} else {
    Native::X11
};

const BASIC: &[&str] = &["move", "click", "drag", "key_sequence"];
const WINDOWS: &[&str] = &[
    "move",
    "click",
    "right_click",
    "double_click",
    "drag",
    "scroll",
    "keypress",
    "keyboard_shortcut",
    "key_sequence",
    "type",
];

impl Native {
    pub(crate) fn actions(self) -> &'static [&'static str] {
        if self == Self::Windows {
            WINDOWS
        } else {
            BASIC
        }
    }

    pub(crate) fn can_activate(self) -> bool {
        self == Self::Windows
    }

    pub(crate) fn live_frames(self) -> bool {
        // Mac's exact-window route rejects live_observation_start. Its
        // snapshot still provides a new observation for each guarded input.
        self != Self::Mac
    }

    pub(super) fn methods(self, scope: Scope) -> Vec<&'static str> {
        let mut methods = vec!["get_window_state"];
        if scope == Scope::Document {
            return methods;
        }
        let pixel = matches!(scope, Scope::Pointer | Scope::Computer);
        methods.push(if pixel {
            "snapshot"
        } else {
            "accessibility_snapshot"
        });
        if scope != Scope::Guide {
            methods.push("execute_action");
        }
        if pixel && self.can_activate() {
            methods.push("change_window_state");
        }
        if scope == Scope::Computer && self.live_frames() {
            methods.extend([
                "live_observation_start",
                "live_observation_state",
                "live_observation_stop",
            ]);
        }
        methods
    }

    /// The public vocabulary names punctuation. The two Unix backends
    /// expect the literal US keys and a smaller set of modifier families.
    pub(crate) fn wire_chord(self, keys: &[String]) -> Result<String> {
        let (base, mods) = keys.split_last().context("缺少按键")?;
        if self == Self::Windows {
            return Ok(keys.join("+"));
        }
        for (i, modifier) in mods.iter().enumerate() {
            ensure!(
                !mods[..i].contains(modifier)
                    && (matches!(modifier.as_str(), "Ctrl" | "Alt" | "Shift")
                        || (modifier == "Cmd" && self == Self::Mac)),
                "此平台不能发送该修饰键"
            );
        }
        let key = match base.as_str() {
            "Period" => ".",
            "Minus" => "-",
            s if (s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric())
                || matches!(
                    s,
                    "Enter"
                        | "Tab"
                        | "Space"
                        | "Home"
                        | "End"
                        | "Left"
                        | "Right"
                        | "Up"
                        | "Down"
                        | "Backspace"
                        | "Delete"
                )
                || s.strip_prefix('F')
                    .and_then(|n| n.parse::<u8>().ok())
                    .is_some_and(|n| {
                        (1..=if self == Self::Mac { 12 } else { 24 }).contains(&n)
                    }) =>
            {
                s
            }
            _ => anyhow::bail!("当前平台的精确窗口模式不支持这个键"),
        };
        Ok(mods
            .iter()
            .map(String::as_str)
            .chain([key])
            .collect::<Vec<_>>()
            .join("+"))
    }

    pub(crate) fn validate_raw(self, action: &Value) -> Result<()> {
        ensure!(
            action["action"]
                .as_str()
                .is_some_and(|a| self.actions().contains(&a)),
            "当前平台的精确窗口模式不支持此操作"
        );
        if self != Self::Windows {
            ensure!(
                action.get("modifiers").is_none()
                    && action.get("button").is_none_or(|b| b == "left"),
                "当前平台只能使用无修饰键的鼠标主键"
            );
        }
        Ok(())
    }

    fn validate(self, manifest: &Value, arch: &str) -> Result<()> {
        let (os, availability) = match self {
            Self::Windows => ("windows", "windows"),
            Self::Mac => ("macos", "macos_on_screen_application_window"),
            Self::X11 => ("linux", "linux_local_x11_non_composited"),
        };
        let route = &manifest["runtime"]["exact_window_pixels"];
        let sequence = &route["key_sequence"];
        ensure!(
            manifest["name"] == "dcc-cua"
                && manifest["version"] == VERSION
                && manifest["target"]["os"] == os
                && manifest["target"]["arch"] == arch
                && route["availability"] == availability
                && route["whole_desktop_fallback"] == false
                && route["required_selectors"] == json!(["--pid", "--window-id"])
                && sequence["capability"] == "guarded_key_sequence_v1"
                && sequence["action_scope"] == "raw_input/key_sequence"
                && sequence["delivery_mode"] == "foreground"
                && sequence["requires_visible_execution_frame"] == true
                && sequence["max_steps"] == 64,
            "DCC-CUA 平台或单窗口能力与客户端不匹配"
        );
        if self == Self::Windows {
            ensure!(
                route["activation_scope"] == "same_exact_pid_hwnd_session",
                "未核实窗口激活范围"
            );
            // Older 1.35.0 packages expose the sequence descriptor but
            // reject this client's full Windows input scope at start_task.
            let keyboard = &manifest["runtime"]["keyboard"];
            ensure!(
                keyboard["schema"] == "dcc-cua/windows-keyboard/v1"
                    && keyboard["scope"] == "foreground_exact_window"
                    && keyboard["sequence_max_modifiers"] == 4
                    && keyboard["keys"]
                        .as_array()
                        .is_some_and(|keys| { keys.iter().any(|key| key["name"] == "F24") }),
                "DCC-CUA 缺少 Windows 单窗口键盘能力，请核对随包驱动"
            );
        } else {
            ensure!(
                route["input_available"] == true
                    && route["activation_available"] == false
                    && route["input_actions"] == json!(BASIC),
                "精确窗口输入能力已变化"
            );
        }
        if self == Self::X11 {
            ensure!(
                route["wayland_supported"] == false,
                "请重新核对显示服务支持范围"
            );
        }
        Ok(())
    }
}

/// Offline package check. Runs only the verified companion's manifest
/// command. No microphone, application enumeration or desktop access.
pub(crate) fn check_driver() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let result = super::timeout(
                std::time::Duration::from_secs(10),
                super::command()?.arg("manifest").output(),
            )
            .await??;
            ensure!(
                result.status.success() && result.stdout.len() < 4 * 1024 * 1024,
                "无法读取 DCC-CUA 能力清单"
            );
            NATIVE.validate(
                &serde_json::from_slice(&result.stdout)?,
                std::env::consts::ARCH,
            )
        })
}

#[cfg(test)]
mod tests;
