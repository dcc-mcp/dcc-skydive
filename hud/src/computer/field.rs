//! A value edit is one bounded Computer Use operation. The model supplies
//! visible text only. OS control identity, authority and readback stay local.
use super::{Turn, frame::Frame, running};
use crate::{
    cua::{Lease, Scope, Target},
    intent::{Action, Intent},
    preferences, session, timing,
};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    label: String,
    before: String,
    value: String,
}

pub(super) enum ResultState {
    Changed,
    Unavailable,
    ChangedGoal,
}

impl Edit {
    pub(super) fn new(label: String, before: String, value: String) -> Self {
        Self {
            label,
            before,
            value,
        }
    }
    fn action(&self, goal: &str) -> Result<Action> {
        ensure!(
            self.label.chars().count() <= 96
                && !self.label.trim().is_empty()
                && self.before.len() <= 512
                && self.before != self.value
                && !self.label.chars().any(char::is_control),
            "{}",
            tr!("computer.field_ambiguous")
        );
        // Strict literal-only check for structured form-field overwrites (never freeform prose).
        ensure!(
            cfg!(windows) && super::input::literal_allowed(&self.value, goal),
            "{}",
            tr!("computer.input_literal_only")
        );
        let action = Action::Fill(self.label.clone(), self.value.clone());
        ensure!(
            preferences::direct(&Intent::Act(action.clone()), true, false, false),
            "{}",
            tr!("computer.field_not_direct")
        );
        Ok(action)
    }
    fn check(&self, element: &Value, pid: u32) -> Result<()> {
        ensure!(
            element["role"] == "Edit"
                && element["process_id"] == pid
                && element["bounds_coordinate_mismatch"] == false
                && element["is_password"] == false
                && element["policy_tier"] == "task_grant"
                && element["value_pattern_available"] == true,
            "{}",
            tr!("computer.field_scope_unverified")
        );
        ensure!(
            element["value"]
                .as_str()
                .is_some_and(|s| s.trim() == self.before.trim()),
            "{}",
            tr!("computer.field_content_mismatch")
        );
        Ok(())
    }
    pub(super) async fn apply(
        &self,
        turn: &mut Turn<'_>,
        target: Target,
        visual: &mut Lease,
        frame: &Frame,
    ) -> Result<ResultState> {
        if !cfg!(windows) {
            return Ok(ResultState::Unavailable);
        }
        let action = self.action(&turn.goal)?;
        running(turn.mode)?;
        let current = frame.refresh(visual).await?;
        running(turn.mode)?;
        if turn.updates.merge(&mut turn.goal) || !frame.same_surface(&current) {
            return Ok(ResultState::ChangedGoal);
        }
        // A second lease on the same HWND can block on its predecessor.
        // End the pixel task before asking for the narrower set_text grant.
        visual.stop().await?;
        timing::mark("pixel_lease_released");
        running(turn.mode)?;
        let mut field = Lease::start(target.clone(), Scope::Field).await?;
        timing::mark("field_lease_bound");
        let result = async {
            let state = field.call("get_window_state", json!({})).await?;
            ensure!(
                state["state"]["foreground"] == true,
                "{}",
                tr!("computer.field_focus_left")
            );
            let before = field
                .call("accessibility_snapshot", json!({"disable_diff":true}))
                .await?;
            timing::mark("field_observed");
            let Ok(item) = session::pick(&before, &self.label) else {
                return Ok(ResultState::Unavailable);
            };
            self.check(item, field.target.pid)?;
            let body = session::field_parameters(&action, &before)?;
            running(turn.mode)?;
            if turn.updates.merge(&mut turn.goal) {
                return Ok(ResultState::ChangedGoal);
            }
            turn.input_attempted = true;
            (turn.emit)(json!({"op":"computer_dispatch"}));
            timing::mark("dispatch_requested");
            let reply = field.call("execute_action", body).await?;
            ensure!(
                reply["success"] == true && reply["status"] == "succeeded",
                "{}",
                tr!("computer.field_unconfirmed")
            );
            timing::mark("dispatch_ack");
            let after = field
                .call("accessibility_snapshot", json!({"disable_diff":true}))
                .await?;
            ensure!(
                session::verify(&action, &before, &after)?.0,
                "{}",
                tr!("computer.field_readback_mismatch")
            );
            timing::mark("field_verified");
            Ok(ResultState::Changed)
        }
        .await;
        field.stop().await?;
        if result.is_ok() {
            running(turn.mode)?;
            let mut windows =
                crate::cua::matching_windows(Some((target.pid, target.window_id))).await?;
            let observed = windows
                .pop()
                .ok_or_else(|| anyhow::anyhow!("{}", tr!("computer.field_window_closed")))?;
            ensure!(
                observed.app_name == target.app_name && observed.class_name == target.class_name,
                "{}",
                tr!("computer.field_changed_dispatch")
            );
            *visual = Lease::start(observed, Scope::Computer).await?;
            visual.start_feed().await?;
            timing::mark("pixel_lease_resumed");
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::super::input::Step;
    use super::*;

    #[test]
    fn visual_field_proposals_cannot_choose_authority_or_overwrite_unexpected_content() {
        let edit: Edit =
            serde_json::from_value(json!({"label":"标题","before":"晴天","value":"蓝天"})).unwrap();
        let mut field = json!({"role":"Edit","process_id":12,"policy_tier":"task_grant","value_pattern_available":true,
            "bounds_coordinate_mismatch":false,"is_password":false,"value":"晴天"});
        assert!(edit.check(&field, 12).is_ok());
        assert!(edit.check(&field, 13).is_err());
        field["value"] = json!("别人正在改");
        assert!(edit.check(&field, 12).is_err());
        field["value"] = json!("晴天");
        field["is_password"] = json!(true);
        assert!(edit.check(&field, 12).is_err());
        assert!(edit.action("任意未提及值").is_err());
        assert!(
            Edit {
                label: "终端命令".into(),
                ..edit
            }
            .action("蓝天")
            .is_err()
        );
        assert!(
            serde_json::from_str::<Step>(
                r#"{"action":"set_field","label":"标题","before":"A","value":"B","pid":12}"#
            )
            .is_err()
        );
    }
}
