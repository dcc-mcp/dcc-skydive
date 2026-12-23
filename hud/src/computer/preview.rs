//! Overlap a pre-authorized exact window's native capture with speech.
//! The driver retains its newest frame. No image is requested from it, sent
//! to a model, or persisted until a complete goal is admitted. No activation,
//! keyboard, mouse or semantic input occurs on this preparatory path.
use super::{Scope, cua, decision};
use crate::{
    Emit,
    cua::{Binding, Lease, Target},
    timing,
};
use anyhow::{Result, ensure};
use serde_json::json;
use std::time::Duration;
use tokio::{sync::oneshot, task::JoinHandle, time::timeout};

pub struct Preview {
    binding: Binding,
    transfer: oneshot::Sender<bool>,
    task: JoinHandle<Result<Option<Lease>>>,
}
impl Preview {
    pub fn begin(binding: Binding, emit: Emit) -> Self {
        let (transfer, mut request) = oneshot::channel::<bool>();
        let task = tokio::spawn(async move {
            let mut windows = cua::matching_windows(Some(binding)).await?;
            let target = windows
                .pop()
                .ok_or_else(|| anyhow::anyhow!("已限定的窗口不可见"))?;
            decision::allowed_application(&target.app_name)?;
            let ready = match request.try_recv() {
                Ok(false) | Err(oneshot::error::TryRecvError::Closed) => return Ok(None),
                Ok(true) => true,
                Err(oneshot::error::TryRecvError::Empty) => false,
            };
            let identity = format!(
                "provider=dcc-cua runtime={} pid={} hwnd={}",
                cua::VERSION,
                binding.0,
                binding.1
            );
            emit(json!({"op":"preview_binding","binding":identity}));
            let mut lease = Lease::start(target, Scope::Computer).await?;
            let prepare = lease.start_feed().await;
            if let Err(e) = prepare {
                lease.stop().await?;
                return Err(e);
            }
            timing::mark("preview_ready_locally");
            if ready
                || matches!(
                    timeout(Duration::from_secs(60), request).await,
                    Ok(Ok(true))
                )
            {
                timing::mark("preview_transferred");
                return Ok(Some(lease));
            }
            lease.stop().await?;
            timing::mark("preview_released");
            Ok(None)
        });
        Self {
            binding,
            transfer,
            task,
        }
    }
    pub async fn take(self, target: &Target) -> Result<Option<Lease>> {
        ensure!(
            self.binding == (target.pid, target.window_id),
            "窗口预读与授权目标不同"
        );
        let _ = self.transfer.send(true);
        let Some(mut lease) = self.task.await?? else {
            return Ok(None);
        };
        if lease.target.title != target.title
            || lease.target.app_name != target.app_name
            || lease.target.class_name != target.class_name
        {
            lease.stop().await?;
            anyhow::bail!("预读期间窗口已变化，未发送画面或操作");
        }
        Ok(Some(lease))
    }
    pub async fn release(self) -> Result<()> {
        let _ = self.transfer.send(false);
        if let Some(mut lease) = self.task.await?? {
            lease.stop().await?
        }
        Ok(())
    }
}
