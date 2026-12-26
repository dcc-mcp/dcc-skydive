//! Bind speculative control work to one Windows process lifetime and HWND.
//! The session also checks the current title on the final control snapshot.
use super::{Lease, Target};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::num::{NonZeroU32, NonZeroU64};

#[derive(Deserialize, Eq, PartialEq)]
pub(super) struct Instance {
    process_creation_time_100ns: NonZeroU64,
    window_thread_id: NonZeroU32,
    window_class_hash: NonZeroU64,
    owner_window_handle: u64,
}

fn instance(target: &Target, state: &Value) -> Result<Instance> {
    ensure!(
        target.matches(state)
            && state["backend"] == "windows-exact-native-state"
            && state["exists"] == true
            && state["visible"] == true
            && state["minimized"] == false,
        "授权窗口不可见或目标发生变化，未执行"
    );
    serde_json::from_value(state["native_instance"].clone()).context("窗口实例信息不完整，未执行")
}

impl Lease {
    pub(crate) fn has_speech_identity(&self) -> bool {
        self.prepared_identity.is_some()
    }

    async fn current_instance(&mut self) -> Result<Instance> {
        let reply = self.call("get_window_state", json!({})).await?;
        instance(&self.target, &reply["state"])
    }

    pub(crate) async fn pin_for_speech(&mut self) -> Result<()> {
        ensure!(self.prepared_identity.is_none(), "重复准备窗口，未执行");
        self.prepared_identity = Some(self.current_instance().await?);
        Ok(())
    }

    pub(crate) async fn revalidate_prepared(&mut self) -> Result<()> {
        let expected = self
            .prepared_identity
            .take()
            .context("缺少本轮窗口身份，未执行")?;
        ensure!(
            expected == self.current_instance().await?,
            "原窗口已更换，未执行"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_incomplete_hidden_reparented_or_replaced_windows() {
        let target: Target = serde_json::from_value(json!({
            "pid":13,"window_id":27,"title":"表单","app_name":"Editor"
        }))
        .unwrap();
        let initial = json!({
            "backend":"windows-exact-native-state","exists":true,"visible":true,
            "minimized":false,"process_id":13,"window_handle":27,
            "native_instance":{"process_creation_time_100ns":531,"window_thread_id":7,
                "window_class_hash":39,"owner_window_handle":0}
        });
        let expected = instance(&target, &initial).unwrap();
        for (key, value) in [
            ("visible", json!(false)),
            ("minimized", json!(true)),
            ("process_id", json!(77)),
            ("window_handle", json!(72)),
            ("backend", Value::Null),
            ("native_instance", Value::Null),
        ] {
            let mut invalid = initial.clone();
            invalid[key] = value;
            assert!(instance(&target, &invalid).is_err(), "{key}");
        }
        for key in [
            "process_creation_time_100ns",
            "window_thread_id",
            "window_class_hash",
            "owner_window_handle",
        ] {
            let mut changed = initial.clone();
            changed["native_instance"][key] = json!(1000);
            assert!(expected != instance(&target, &changed).unwrap(), "{key}");
            changed["native_instance"][key] = Value::Null;
            assert!(instance(&target, &changed).is_err(), "{key}");
        }
    }
}
