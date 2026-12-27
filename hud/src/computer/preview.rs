//! Overlap a pre-authorized exact window's preparation with speech.
//! The driver retains its newest frame. No image is requested from it, sent
//! to a model, or persisted until a complete goal is admitted. No activation,
//! keyboard, mouse or semantic input occurs on this preparatory path.
use super::{Scope, cua, decision};
use crate::{
    Emit,
    cua::{Binding, Lease, Target},
    intent::{Action, Intent},
    session::{self, FieldRead},
    timing,
};
use anyhow::{Result, ensure};
use serde_json::json;
use std::time::Duration;
use tokio::{sync::oneshot, task::JoinHandle, time::timeout};

pub struct Preview {
    binding: Binding,
    transfer: oneshot::Sender<()>,
    task: JoinHandle<Result<Option<Prepared>>>,
}
enum Prepared {
    Pixels(Box<Lease>),
    Semantic(session::Prepared),
}

// A dropped sender means the voice session stopped or was superseded.
fn claimed(request: &mut oneshot::Receiver<()>) -> Option<bool> {
    match request.try_recv() {
        Ok(()) => Some(true),
        Err(oneshot::error::TryRecvError::Empty) => Some(false),
        Err(oneshot::error::TryRecvError::Closed) => None,
    }
}
impl Prepared {
    fn lease(&mut self) -> &mut Lease {
        match self {
            Self::Pixels(lease) => lease,
            Self::Semantic(ready) => ready.lease(),
        }
    }
}

// This is a speculative read hint, never a decision. The model still has
// to supply a complete literal edit from the matching live run.
fn field_hint(words: &str) -> Option<Action> {
    let (app, intent, _) = crate::mandarin::controls(words)?;
    if !app.is_empty() || !crate::preferences::direct(&intent, true, false, false) {
        return None;
    }
    let Intent::Act(Action::Fill(label, value)) = intent else {
        return None;
    };
    let literal = super::unquote_hint(&value);
    // Use the same literal check as the live agent decision. Ambiguous
    // punctuation should never create a baseline for a different value.
    super::literal_prefix(words, literal)?;
    if !super::input::literal_allowed(literal, words) {
        return None;
    }
    Some(Action::Fill(label, literal.into()))
}
impl Preview {
    pub fn begin(binding: Binding, emit: Emit) -> Self {
        Self::open(binding, emit, Scope::Computer)
    }

    /// Only an explicitly bound, authorized local utterance may preheat
    /// accessibility. No values or single-use tokens survive the warm-up.
    pub fn controls(binding: Binding, emit: Emit) -> Self {
        Self::open(binding, emit, Scope::Controls)
    }

    fn open(binding: Binding, emit: Emit, scope: Scope) -> Self {
        let (transfer, mut request) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut windows = cua::matching_windows(Some(binding)).await?;
            let target = windows
                .pop()
                .ok_or_else(|| anyhow::anyhow!("已限定的窗口不可见"))?;
            decision::allowed_application(&target.app_name)?;
            let Some(mut ready) = claimed(&mut request) else {
                return Ok(None);
            };
            let identity = format!(
                "provider=dcc-cua runtime={} pid={} hwnd={}",
                cua::VERSION,
                binding.0,
                binding.1
            );
            emit(json!({"op":"preview_binding","binding":identity}));
            let mut lease = Lease::start(target, scope).await?;
            let mut prepared = if scope == Scope::Controls {
                if !ready {
                    let Some(claim) = claimed(&mut request) else {
                        lease.stop().await?;
                        return Ok(None);
                    };
                    ready = claim;
                }
                if let Err(err) = lease.pin_for_speech().await {
                    lease.stop().await?;
                    return Err(err);
                }
                let reader = session::Standby::begin(lease.target.clone());
                if let Err(err) = session::warm(&mut lease).await {
                    lease.stop().await?;
                    return Err(err);
                }
                timing::mark("controls_ready_locally");
                Prepared::Semantic(session::Prepared::Controls(Box::new(lease), reader))
            } else {
                if let Err(e) = lease.start_feed().await {
                    lease.stop().await?;
                    return Err(e);
                }
                timing::mark("preview_ready_locally");
                Prepared::Pixels(Box::new(lease))
            };
            if ready || matches!(timeout(Duration::from_secs(60), request).await, Ok(Ok(()))) {
                timing::mark("preview_transferred");
                return Ok(Some(prepared));
            }
            prepared.lease().stop().await?;
            timing::mark("preview_released");
            Ok(None)
        });
        Self {
            binding,
            transfer,
            task,
        }
    }
    /// Only called for an already scoped live call after a final transcript.
    /// Release the pixel task before requesting the narrower field lease.
    pub fn prepare_field(self, words: &str) -> Self {
        let Some(action) = field_hint(words)
            .or_else(|| super::form::hint(words))
            .filter(|_| cfg!(windows))
        else {
            return self;
        };
        let binding = self.binding;
        let (transfer, mut request) = oneshot::channel();
        let task = tokio::spawn(async move {
            let Some(mut initial) = self.finish().await? else {
                return Ok(None);
            };
            let target = initial.lease().target.clone();
            initial.lease().stop().await?;
            let Some(mut ready) = claimed(&mut request) else {
                return Ok(None);
            };
            timing::mark("field_preparing");
            let mut lease = Lease::start(target, FieldRead::scope(&action)?).await?;
            if !ready {
                let Some(claim) = claimed(&mut request) else {
                    lease.stop().await?;
                    return Ok(None);
                };
                ready = claim;
            }
            if let Err(err) = lease.pin_for_speech().await {
                lease.stop().await?;
                return Err(err);
            }
            let mut read = FieldRead::read(lease, action).await?;
            timing::mark("field_prepared_locally");
            if ready {
                return Ok(Some(Prepared::Semantic(session::Prepared::Field(
                    Box::new(read),
                ))));
            }
            let accepted = timeout(Duration::from_secs(20), request).await;
            if matches!(accepted, Ok(Ok(()))) {
                return Ok(Some(Prepared::Semantic(session::Prepared::Field(
                    Box::new(read),
                ))));
            }
            read.lease.stop().await?;
            timing::mark("field_preview_released");
            ensure!(accepted.is_ok(), "字段预读已过期，未执行");
            Ok(None)
        });
        Self {
            binding,
            transfer,
            task,
        }
    }

    async fn finish(self) -> Result<Option<Prepared>> {
        let _ = self.transfer.send(());
        self.task.await?
    }
    async fn checked(self, target: &Target) -> Result<Option<Prepared>> {
        ensure!(
            self.binding == (target.pid, target.window_id),
            "窗口预读与授权目标不同"
        );
        let Some(mut prepared) = self.finish().await? else {
            return Ok(None);
        };
        if !prepared.lease().target.same_window(target) {
            prepared.lease().stop().await?;
            anyhow::bail!("预读期间窗口已变化，未发送画面或操作");
        }
        Ok(Some(prepared))
    }
    pub async fn take(self, target: &Target) -> Result<Option<Lease>> {
        match self.checked(target).await? {
            Some(Prepared::Pixels(lease)) => Ok(Some(*lease)),
            Some(mut other) => {
                other.lease().stop().await?;
                Ok(None)
            }
            None => Ok(None),
        }
    }
    // Hand off only to the original explicit binding. The active session
    // rechecks its native instance and the control before dispatch.
    pub async fn semantic(self, binding: Binding) -> Result<Option<session::Prepared>> {
        ensure!(self.binding == binding, "预读窗口与当前授权不符");
        match self.finish().await? {
            Some(Prepared::Semantic(ready)) => Ok(Some(ready)),
            Some(mut other) => {
                other.lease().stop().await?;
                Ok(None)
            }
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcription_quotes_and_the_agent_agree_on_one_literal() {
        assert_eq!(
            field_hint("把标题填成‘蓝天 ’。"),
            Some(Action::Fill("标题".into(), "蓝天".into()))
        );
        assert!(super::super::literal_prefix("把标题填成‘蓝天", "蓝天").is_none());
        for (open, close) in super::super::SPOKEN_QUOTES {
            let text = format!("把标题填成{open}白云{close}。");
            let hint = field_hint(&text).unwrap();
            assert_eq!(hint, Action::Fill("标题".into(), "白云".into()));
            if cfg!(windows) {
                let route=json!({"app":"","goal":"把标题填成白云","edit":{"label":"标题","value":"白云","complete":true}}).to_string();
                let query = crate::decision::Goal::VisualCall {
                    text,
                    route,
                    live_envelope_id: None,
                };
                let (_, decision, _) = super::super::spoken_edit(&query).unwrap();
                assert_eq!(decision, Intent::Act(hint));
            }
        }
        assert!(field_hint("把标题填成“白云」").is_none());
        assert!(field_hint("把标题填成“白云”然后打开网格").is_none());
    }

    #[test]
    fn a_stopped_caller_cannot_claim_prepared_state() {
        let (tx, mut rx) = oneshot::channel();
        assert_eq!(claimed(&mut rx), Some(false));
        drop(tx);
        assert_eq!(claimed(&mut rx), None);
        let (tx, mut rx) = oneshot::channel();
        tx.send(()).unwrap();
        assert_eq!(claimed(&mut rx), Some(true));
    }

    #[test]
    fn read_hint_does_not_admit_a_target_switch_question_or_batch() {
        assert_eq!(
            field_hint("把标题填成白云。"),
            Some(Action::Fill("标题".into(), "白云".into()))
        );
        for text in [
            "打开画布",
            "把标题填成白云，然后打开网格",
            "改为高山",
            "把密码填成白云",
            "把标题改为白云吗",
            "在另一个窗口里把标题填成白云",
            "把标题填成白云\n继续",
            "输入停止",
            "不要了，改成别的",
        ] {
            assert_eq!(field_hint(text), None, "{text}");
        }
    }
}
