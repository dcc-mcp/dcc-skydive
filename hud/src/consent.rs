//! Consent is a single-use capability for the exact captured text, conversation
//! and target. No resume command can replace the text or approve a mutation.
use crate::{cua::Binding, decision::Routing, host::Choice};
use anyhow::{Result, ensure};
use std::time::{Duration, Instant};

pub const TTL: Duration = Duration::from_secs(90);

#[derive(Default)]
pub struct Gate {
    local_only: bool,
    waiting: Option<Draft>,
}

struct Draft {
    id: u64,
    target: Option<Binding>,
    window_epoch: u64,
    choice: Choice,
    text: String,
    routing: Routing,
    expires: Instant,
}

pub enum Prompt {
    Locked,
    Ask,
}

impl Gate {
    pub fn new(local_only: bool) -> Self {
        Self {
            local_only,
            waiting: None,
        }
    }
    pub fn locked(&self) -> bool {
        self.local_only
    }
    pub fn waiting(&self) -> bool {
        self.waiting.is_some()
    }
    pub fn expires(&self) -> Option<Instant> {
        self.waiting.as_ref().map(|d| d.expires)
    }
    pub fn clear(&mut self) -> bool {
        self.waiting.take().is_some()
    }
    pub fn require_network(&self) -> Result<()> {
        ensure!(!self.local_only, "{}", tr!("app.consent.local_only"));
        Ok(())
    }
    pub fn offer(
        &mut self,
        id: u64,
        text: &str,
        routing: Routing,
        window_epoch: u64,
        choice: &Choice,
    ) -> Prompt {
        if self.local_only {
            self.clear();
            return Prompt::Locked;
        }
        self.waiting = Some(Draft {
            id,
            target: routing.only.or(routing.known),
            window_epoch,
            choice: choice.clone(),
            text: text.into(),
            routing,
            expires: Instant::now() + TTL,
        });
        Prompt::Ask
    }
    pub fn take(
        &mut self,
        id: u64,
        target: Option<Binding>,
        window_epoch: u64,
        choice: &Choice,
    ) -> Result<(String, Routing)> {
        self.require_network()?;
        ensure!(
            self.waiting.as_ref().is_some_and(|d| d.id == id),
            "{}",
            tr!("app.consent.stale")
        );
        let Some(d) = self.waiting.take() else {
            unreachable!()
        };
        ensure!(
            d.expires > Instant::now()
                && d.window_epoch == window_epoch
                && d.target == target
                && &d.choice == choice,
            "{}",
            tr!("app.consent.expired_or_changed")
        );
        Ok((
            d.text,
            Routing {
                allow_model: true,
                ..d.routing
            },
        ))
    }
    pub fn dismiss(&mut self, id: u64) -> bool {
        if self.waiting.as_ref().is_some_and(|d| d.id == id) {
            self.clear()
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(g: &mut Gate, id: u64) {
        let req = Routing {
            only: Some((8, 9)),
            from_file: true,
            ..Default::default()
        };
        g.offer(id, "请问能否换个字体", req, 1, &Choice::default());
    }
    #[test]
    fn local_only_never_retains_or_releases_a_remote_request() {
        let mut gate = Gate::new(true);
        sample(&mut gate, 1);
        assert!(!gate.waiting() && gate.require_network().is_err());
        assert!(gate.take(1, Some((8, 9)), 1, &Choice::default()).is_err());
    }
    #[test]
    fn one_confirmation_cannot_replay_a_different_turn_or_upgrade_file_authority() {
        let mut g = Gate::default();
        sample(&mut g, 1);
        sample(&mut g, 2);
        assert!(!g.dismiss(1));
        let take = |g: &mut Gate, id| g.take(id, Some((8, 9)), 1, &Choice::default());
        assert!(take(&mut g, 1).is_err());
        let (text, scope) = take(&mut g, 2).unwrap();
        assert_eq!(text, "请问能否换个字体");
        assert!(scope.allow_model && scope.from_file);
        assert_eq!(scope.only, Some((8, 9)));
        assert!(take(&mut g, 2).is_err());
    }
    #[test]
    fn stop_timeout_session_target_and_model_changes_invalidate_permission() {
        for variant in 0..6 {
            let mut g = Gate::default();
            sample(&mut g, 17);
            let mut target = (8, 9);
            let mut generation = 1;
            let mut choice = Choice::default();
            match variant {
                0 => {
                    g.clear();
                }
                1 => g.waiting.as_mut().unwrap().expires = Instant::now(),
                2 => generation += 1,
                3 => target.0 += 1,
                4 => target.1 += 1,
                _ => choice.agent = "another".into(),
            }
            assert!(g.take(17, Some(target), generation, &choice).is_err());
            assert!(!g.waiting());
        }
    }
}
