//! Preheat an independent, observation-only DCC-CUA task for one field.
//! No action or requested replacement value ever crosses this channel.
use super::{Action, Lease, Scope, Target, field_read, preview};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::oneshot;

pub(super) struct Readback {
    baseline: oneshot::Receiver<Value>,
    reader: Ready,
}
pub(super) struct Ready(oneshot::Sender<oneshot::Sender<Result<Value>>>);

pub(crate) struct Standby {
    select: oneshot::Sender<String>,
    readback: Readback,
}

impl Standby {
    pub fn begin(target: Target) -> Self {
        let (select, selected) = oneshot::channel();
        let readback = Readback::spawn(target, Field::AfterSpeech(selected));
        Self { select, readback }
    }

    pub(super) fn select(self, name: String) -> Option<Readback> {
        self.select.send(name).ok().map(|_| self.readback)
    }
}

enum Field {
    Known(String),
    AfterSpeech(oneshot::Receiver<String>),
}

/// Initialize the task's accessibility worker. Discard all contents and
/// tokens. Neither the original value nor the action can come from this read.
pub(crate) async fn warm(lease: &mut Lease) -> Result<()> {
    drop(snapshot(lease, None).await?);
    Ok(())
}

impl Readback {
    pub fn start(target: Target, name: String) -> Self {
        Self::spawn(target, Field::Known(name))
    }

    fn spawn(target: Target, field: Field) -> Self {
        let (publish, baseline) = oneshot::channel();
        let (request, mut proceed) = oneshot::channel::<oneshot::Sender<Result<Value>>>();
        tokio::spawn(async move {
            let Ok(mut observer) = Lease::start(target, Scope::Guide).await else {
                return;
            };
            let read = async {
                if publish.is_closed() {
                    return Ok(());
                }
                let name = match field {
                    Field::Known(name) => name,
                    Field::AfterSpeech(selected) => {
                        warm(&mut observer).await?;
                        let Ok(Ok(name)) =
                            tokio::time::timeout(Duration::from_secs(30), selected).await
                        else {
                            return Ok(());
                        };
                        name
                    }
                };
                let action = Action::Fill(name, String::new());
                let initial = snapshot(&mut observer, None).await?;
                field_read::validate(&action, &initial, observer.target.pid)?;
                let identity = preview(&action, &initial, None)?;
                let id = initial["observation_id"]
                    .as_str()
                    .context("缺少独立观察编号")?
                    .to_owned();
                drop(initial);
                if publish.send(identity).is_err() {
                    return Ok(());
                }
                crate::timing::mark("independent_reader_ready");
                // Only a successful action receipt unlocks a new observation.
                if let Ok(Ok(reply)) =
                    tokio::time::timeout(Duration::from_secs(25), &mut proceed).await
                {
                    let _ = reply.send(snapshot(&mut observer, Some(&id)).await);
                }
                Ok::<_, anyhow::Error>(())
            }
            .await;
            if read.is_err() {
                crate::timing::mark("independent_reader_unavailable")
            }
            if observer.stop().await.is_err() {
                crate::timing::mark("reader_release_unconfirmed")
            }
        });
        Self {
            baseline,
            reader: Ready(request),
        }
    }

    pub fn claim(mut self, before: &Value) -> Result<Option<Ready>> {
        let Ok(observed) = self.baseline.try_recv() else {
            // Never wait for a speculative helper. The existing session
            // still takes a fresh read after the action.
            return Ok(None);
        };
        ensure!(observed == *before, "两次观察的字段或原值不同，未覆盖内容");
        Ok(Some(self.reader))
    }
}
impl Ready {
    pub async fn observe(self) -> Result<Value> {
        let (send, receive) = oneshot::channel();
        self.0
            .send(send)
            .map_err(|_| anyhow::anyhow!("独立回读窗口已释放"))?;
        crate::timing::mark("independent_read_requested");
        receive.await?
    }
}

async fn snapshot(lease: &mut Lease, prior: Option<&str>) -> Result<Value> {
    let tree = lease
        .call("accessibility_snapshot", json!({"disable_diff":true}))
        .await?;
    ensure!(
        lease.target.matches(&tree["target"])
            && tree["target"]["window_title"] == lease.target.title
            && tree["observation_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && Some(id) != prior),
        "独立观察未能核实窗口或返回了旧内容"
    );
    Ok(tree)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn readback_needs_a_matching_baseline_and_explicit_post_ack_trigger() {
        let (tx, baseline) = oneshot::channel();
        let (kick, mut requested) = oneshot::channel();
        let pending = Readback {
            baseline,
            reader: Ready(kick),
        };
        tx.send(json!(["field", "old"])).unwrap();
        let ready = pending.claim(&json!(["field", "old"])).unwrap().unwrap();
        assert!(matches!(
            requested.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        let probe = tokio::spawn(ready.observe());
        requested
            .await
            .unwrap()
            .send(Ok(json!("fresh read")))
            .unwrap();
        assert_eq!(probe.await.unwrap().unwrap(), "fresh read");
    }
    #[test]
    fn changing_the_field_blocks_dispatch_and_a_slow_reader_is_optional() {
        let (tx, baseline) = oneshot::channel();
        let (kick, mut requested) = oneshot::channel();
        tx.send(json!("other")).unwrap();
        assert!(
            Readback {
                baseline,
                reader: Ready(kick)
            }
            .claim(&json!("field"))
            .is_err()
        );
        assert!(matches!(
            requested.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        let (_tx, baseline) = oneshot::channel();
        let (kick, _rx) = oneshot::channel();
        assert!(
            Readback {
                baseline,
                reader: Ready(kick)
            }
            .claim(&json!("field"))
            .unwrap()
            .is_none()
        );
    }
}
