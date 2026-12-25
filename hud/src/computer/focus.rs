//! A fresh inspection of the same window requires an explicit, one-use choice.
use super::{Emit, Mode, running, timing};
use anyhow::{Result, ensure};
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{oneshot, watch};

struct Pending {
    id: String,
    answer: oneshot::Sender<bool>,
}

#[derive(Default, Clone)]
pub(super) struct Review(Arc<Mutex<Option<Pending>>>);

impl Review {
    pub(super) fn pending(&self) -> bool {
        self.0.lock().unwrap().is_some()
    }

    pub(super) fn respond(&self, id: Option<&str>, allow: bool) -> bool {
        let mut slot = self.0.lock().unwrap();
        if let Some(pending) = slot.as_ref()
            && id.is_none_or(|id| id == pending.id)
        {
            let choice = slot.take().expect("pending review");
            return choice.answer.send(allow).is_ok();
        }
        false
    }

    pub(super) async fn request(
        &self,
        mode: &mut watch::Receiver<Mode>,
        emit: &Emit,
    ) -> Result<()> {
        running(mode)?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let mut slot = self.0.lock().unwrap();
            ensure!(slot.is_none(), "{}", tr!("computer.focus_review_pending"));
            *slot = Some(Pending {
                id: id.clone(),
                answer: tx,
            });
        }
        timing::mark("focus_review_started");
        emit(json!({"op":"focus_review","id":id,"message":tr!("computer.focus_review_prompt")}));
        let approved = tokio::select! {
            biased;
            _=mode.changed()=>false,
            _=tokio::time::sleep(Duration::from_secs(60))=>false,
            decision=rx=>decision.unwrap_or(false),
        };
        self.respond(Some(&id), false);
        emit(json!({"op":"focus_review_ended","id":id}));
        timing::mark(if approved {
            "focus_review_approved"
        } else {
            "focus_review_declined"
        });
        ensure!(approved, "{}", tr!("computer.focus_review_declined"));
        running(mode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;
    #[tokio::test]
    async fn only_one_matching_response_and_stop_takes_precedence() {
        let review = Review::default();
        let (tx, mut rx) = watch::channel(Mode::Listen);
        let (notify, mut events) = mpsc::unbounded_channel();
        let emit: Emit = Arc::new(move |v| {
            if v["op"] == "focus_review" {
                notify.send(v["id"].as_str().unwrap().to_owned()).unwrap()
            }
        });
        let (a, _) = tokio::join!(review.request(&mut rx, &emit), async {
            let id = events.recv().await.unwrap();
            assert!(review.pending());
            assert!(!review.respond(Some("stale"), true));
            assert!(review.respond(Some(&id), true));
            assert!(!review.respond(Some(&id), true));
        });
        assert!(a.is_ok());
        let (b, _) = tokio::join!(review.request(&mut rx, &emit), async {
            let id = events.recv().await.unwrap();
            tx.send(Mode::Stop).unwrap();
            review.respond(Some(&id), true);
        });
        assert!(b.is_err());
        assert!(!review.pending());
    }
}
