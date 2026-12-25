//! Overlap a pre-authorized exact window's native capture with speech.
//! The driver retains its newest frame. No image is requested from it, sent
//! to a model, or persisted until a complete goal is admitted. No activation,
//! keyboard, mouse or semantic input occurs on this preparatory path.
use super::{Scope, cua, decision};
use crate::{
    Emit,
    cua::{Binding, Lease, Target},
    intent::{Action, Intent},
    session::FieldRead,
    timing,
};
use anyhow::{Result, ensure};
use serde_json::json;
use std::time::Duration;
use tokio::{sync::oneshot, task::JoinHandle, time::timeout};

pub struct Preview {
    binding: Binding,
    strict: bool,
    transfer: oneshot::Sender<()>,
    task: JoinHandle<Result<Option<Prepared>>>,
}
enum Prepared {
    Pixels(Box<Lease>),
    Field(Box<FieldRead>),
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
            Self::Field(field) => &mut field.lease,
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
        Self::start_inner(binding, true, emit)
    }
    /// Speculatively warm the foreground window's live capture feed while the
    /// user speaks. If the final command targets a different window, the warm
    /// lease is cleanly discarded without error.
    pub fn begin_speculative(binding: Binding, emit: Emit) -> Self {
        Self::start_inner(binding, false, emit)
    }
    fn start_inner(binding: Binding, strict: bool, emit: Emit) -> Self {
        let (transfer, mut request) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut windows = cua::matching_windows(Some(binding)).await?;
            let target = windows
                .pop()
                .ok_or_else(|| anyhow::anyhow!("{}", tr!("computer.preview_window_invisible")))?;
            decision::allowed_application(&target.app_name)?;
            let Some(ready) = claimed(&mut request) else {
                return Ok(None);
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
            if ready || matches!(timeout(Duration::from_secs(60), request).await, Ok(Ok(()))) {
                timing::mark("preview_transferred");
                return Ok(Some(Prepared::Pixels(Box::new(lease))));
            }
            lease.stop().await?;
            timing::mark("preview_released");
            Ok(None)
        });
        Self {
            binding,
            strict,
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
        let strict = self.strict;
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
            let mut read = FieldRead::read(lease, action).await?;
            timing::mark("field_prepared_locally");
            if ready {
                return Ok(Some(Prepared::Field(Box::new(read))));
            }
            let accepted = timeout(Duration::from_secs(20), request).await;
            if matches!(accepted, Ok(Ok(()))) {
                return Ok(Some(Prepared::Field(Box::new(read))));
            }
            read.lease.stop().await?;
            timing::mark("field_preview_released");
            ensure!(accepted.is_ok(), "{}", tr!("computer.preview_expired"));
            Ok(None)
        });
        Self {
            binding,
            strict,
            transfer,
            task,
        }
    }

    async fn finish(self) -> Result<Option<Prepared>> {
        let _ = self.transfer.send(());
        self.task.await?
    }
    async fn checked(self, target: &Target) -> Result<Option<Prepared>> {
        if self.binding != (target.pid, target.window_id) {
            if !self.strict {
                drop(self.transfer);
                if let Ok(Ok(Some(mut prepared))) = self.task.await {
                    let _ = prepared.lease().stop().await;
                }
                return Ok(None);
            }
            anyhow::bail!("{}", tr!("computer.preview_mismatch"));
        }
        let strict = self.strict;
        let Some(mut prepared) = (match self.finish().await {
            Ok(v) => v,
            Err(_) if !strict => return Ok(None),
            Err(e) => return Err(e),
        }) else {
            return Ok(None);
        };
        if !prepared.lease().target.same_window(target) {
            let _ = prepared.lease().stop().await;
            if !strict {
                return Ok(None);
            }
            anyhow::bail!("{}", tr!("computer.preview_target_changed"));
        }
        Ok(Some(prepared))
    }
    pub async fn take(self, target: &Target) -> Result<Option<Lease>> {
        match self.checked(target).await? {
            Some(Prepared::Pixels(lease)) => Ok(Some(*lease)),
            Some(Prepared::Field(mut field)) => {
                field.lease.stop().await?;
                Ok(None)
            }
            None => Ok(None),
        }
    }
    pub async fn field(self, target: &Target) -> Result<Option<Box<FieldRead>>> {
        match self.checked(target).await? {
            Some(Prepared::Field(read)) => Ok(Some(read)),
            Some(Prepared::Pixels(mut lease)) => {
                lease.stop().await?;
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
                let query = crate::decision::Goal::VisualCall { text, route };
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
