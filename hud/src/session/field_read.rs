//! Overlap an exact-window field read with an in-flight voice decision.
//! This module never dispatches input. No accessibility tree, control token
//! or previous field value is sent to the model or the WebView.
use super::{Action, Intent, Lease, Pending, Scope, Target, pick, preview};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(crate) struct FieldRead {
    pub(crate) lease: Lease,
    evidence: Evidence,
}

pub(super) struct Evidence {
    action: Action,
    before: Value,
    at: Instant,
    verifier: Option<super::verifier::Readback>,
}

pub(super) fn validate(action: &Action, tree: &Value, pid: u32) -> Result<()> {
    let (label, role) = match action {
        Action::Batch(steps) => {
            FieldRead::scope(action)?;
            let mut names = std::collections::HashSet::new();
            let mut identities = std::collections::HashSet::new();
            for step in steps {
                let label = step.label().ok_or_else(|| {
                    anyhow::anyhow!("{}", tr!("computer.field_read_control_missing"))
                })?;
                validate(step, tree, pid)?;
                let id = pick(tree, label)?["element_identity"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        anyhow::anyhow!("{}", tr!("computer.field_read_control_unverified"))
                    })?;
                ensure!(
                    names.insert(super::normalize(label)) && identities.insert(id),
                    "{}",
                    tr!("computer.field_read_control_dup")
                );
            }
            return Ok(());
        }
        Action::Fill(label, _) => (label, "Edit"),
        Action::Check(label, _) => (label, "CheckBox"),
        _ => anyhow::bail!("{}", tr!("computer.field_read_only_text_or_check")),
    };
    let field = pick(tree, label)?;
    ensure!(
        field["role"] == role
            && field["process_id"] == pid
            && field["policy_tier"] == "task_grant"
            && field["bounds_coordinate_mismatch"] == false,
        "{}",
        tr!("computer.field_read_unverified")
    );
    Ok(())
}

impl Evidence {
    fn observe(action: Action, tree: &Value, pid: u32) -> Result<Self> {
        validate(&action, tree, pid)?;
        Ok(Self {
            before: preview(&action, tree, None)?,
            action,
            at: Instant::now(),
            verifier: None,
        })
    }

    pub(super) fn admit(self, cmd: Intent, caption: &str) -> Result<Pending> {
        ensure!(
            matches!(cmd, Intent::Act(ref a) if a == &self.action)
                && self.at.elapsed() < Duration::from_secs(20),
            "{}",
            tr!("computer.field_read_stale")
        );
        Ok(Pending {
            action: self.action,
            before: self.before,
            at: self.at,
            caption: caption.to_owned(),
            verifier: self.verifier,
        })
    }
}

impl FieldRead {
    pub(crate) fn scope(action: &Action) -> Result<Scope> {
        match action {
            Action::Fill(..) => Ok(Scope::Field),
            Action::Batch(steps)
                if (2..=8).contains(&steps.len())
                    && steps
                        .iter()
                        .all(|step| matches!(step, Action::Fill(..) | Action::Check(..))) =>
            {
                Ok(Scope::Form)
            }
            _ => anyhow::bail!("{}", tr!("computer.field_read_scope_mismatch")),
        }
    }

    pub(crate) async fn read(mut lease: Lease, action: Action) -> Result<Self> {
        // The read-only observer sees the target and field label, never
        // the requested text, input token or input permission.
        let verifier = action
            .label()
            .map(|name| super::verifier::Readback::start(lease.target.clone(), name.to_owned()));
        let result = lease
            .call("accessibility_snapshot", json!({"disable_diff":true}))
            .await
            .and_then(|tree| Evidence::observe(action, &tree, lease.target.pid));
        match result {
            Ok(mut evidence) => {
                evidence.verifier = verifier;
                Ok(Self { lease, evidence })
            }
            Err(e) => {
                lease.stop().await?;
                Err(e)
            }
        }
    }

    pub(super) async fn bind(
        mut self,
        target: &Target,
        scope: Scope,
    ) -> Result<(Lease, Option<Evidence>)> {
        if Self::scope(&self.evidence.action)? != scope || !self.lease.target.same_window(target) {
            self.lease.stop().await?;
            anyhow::bail!("{}", tr!("computer.field_read_grant_mismatch"))
        }
        Ok((self.lease, Some(self.evidence)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_need_distinct_same_process_controls_and_never_grant_click() {
        let action = Action::Batch(vec![
            Action::Fill("标题".into(), "蓝天".into()),
            Action::Check("网格".into(), true),
        ]);
        let mut before = tree("白云");
        before["root"]["elements"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "name":"网格","role":"CheckBox","process_id":9,"enabled":true,
                "offscreen":false,"is_password":false,"checked":false,
                "bounds_coordinate_mismatch":false,"policy_tier":"task_grant",
                "element_identity":"grid-id","element_token":"grid-current"
            }));
        assert!(validate(&action, &before, 9).is_ok());
        assert_eq!(FieldRead::scope(&action).unwrap(), Scope::Form);
        assert!(!Scope::Form.actions().to_string().contains("click"));
        for (key, value) in [
            ("element_identity", json!("id")),
            ("process_id", json!(10)),
            ("role", json!("Button")),
            ("is_password", json!(true)),
            ("bounds_coordinate_mismatch", json!(true)),
        ] {
            let mut bad = before.clone();
            bad["root"]["elements"][1][key] = value;
            assert!(validate(&action, &bad, 9).is_err());
        }
        assert!(
            FieldRead::scope(&Action::Batch(vec![
                Action::Fill("标题".into(), "蓝天".into()),
                Action::Click("提交".into())
            ]))
            .is_err()
        );
    }

    fn tree(value: &str) -> Value {
        json!({"root":{"accessibility_available":true,"elements":[{
            "name":"标题","role":"Edit","process_id":9,"enabled":true,
            "offscreen":false,"is_password":false,"value_pattern_available":true,
            "bounds_coordinate_mismatch":false,"policy_tier":"task_grant",
            "element_identity":"id","element_token":"single-use","value":value
        }]}})
    }

    #[test]
    fn pre_read_needs_the_same_decision_and_new_observation() {
        let action = Action::Fill("标题".into(), "白云".into());
        let read = || Evidence::observe(action.clone(), &tree("蓝天"), 9).unwrap();
        assert!(read().admit(Intent::Confirm, "").is_err());
        for other in [
            Action::Fill("标题".into(), "别的文字".into()),
            Action::Fill("另一个字段".into(), "白云".into()),
            Action::Click("标题".into()),
        ] {
            assert!(read().admit(Intent::Act(other), "").is_err());
        }
        let mut old = read();
        old.at -= Duration::from_secs(21);
        assert!(old.admit(Intent::Act(action.clone()), "").is_err());
        let pending = read().admit(Intent::Act(action.clone()), "edit").unwrap();
        assert_ne!(
            preview(&action, &tree("用户已修改"), None).unwrap(),
            pending.before
        );
        let mut fresh = tree("蓝天");
        fresh["root"]["elements"][0]["element_token"] = json!("new-token");
        assert_eq!(preview(&action, &fresh, None).unwrap(), pending.before);
        assert!(!pending.before.to_string().contains("single-use"));
        fresh["root"]["elements"][0]["element_identity"] = json!("different");
        assert_ne!(preview(&action, &fresh, None).unwrap(), pending.before);
    }

    #[test]
    fn local_observation_rejects_cross_process_or_sensitive_fields() {
        let edit = Action::Fill("标题".into(), "白云".into());
        assert!(Evidence::observe(edit.clone(), &tree(""), 8).is_err());
        for (key, bad) in [
            ("role", json!("Button")),
            ("is_password", json!(true)),
            ("enabled", json!(false)),
            ("bounds_coordinate_mismatch", json!(true)),
            ("policy_tier", json!("review")),
            ("value_pattern_available", json!(false)),
        ] {
            let mut probe = tree("");
            probe["root"]["elements"][0][key] = bad;
            assert!(Evidence::observe(edit.clone(), &probe, 9).is_err(), "{key}");
        }
    }
}
