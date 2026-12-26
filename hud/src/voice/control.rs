//! Microphone state survives playback requests, even when the media thread
//! is busy negotiating a call or sending a packet.
use super::Mode;
use tokio::sync::watch;

pub struct Voice {
    mode: watch::Sender<Mode>,
    playback: watch::Sender<u64>,
    push_to_talk: bool,
}

pub(crate) struct Controls {
    pub mode: watch::Receiver<Mode>,
    playback: watch::Receiver<u64>,
    handled_interrupts: u64,
}

impl Voice {
    pub(crate) fn channel(push_to_talk: bool) -> (Self, Controls) {
        let (mode, input) = watch::channel(Mode::Listen);
        let (playback, requests) = watch::channel(0);
        (
            Self {
                mode,
                playback,
                push_to_talk,
            },
            Controls {
                mode: input,
                playback: requests,
                handled_interrupts: 0,
            },
        )
    }

    pub fn signal(&self, command: Mode) {
        match command {
            // Coalesce bursts without letting a later Quiet downgrade a
            // pending cancellation. A Quiet alone just wakes the receiver.
            Mode::Quiet | Mode::Interrupt => self.playback.send_modify(|interrupts| {
                if command == Mode::Interrupt {
                    *interrupts = interrupts.wrapping_add(1);
                }
            }),
            _ => {
                self.mode.send_if_modified(|current| {
                    if matches!(current, Mode::Stop | Mode::Hangup) && command != Mode::Stop {
                        return false;
                    }
                    // Muting a held utterance cancels it, even if key-up arrives
                    // before the recognizer gets a chance to run.
                    *current = if self.push_to_talk && command == Mode::Mute {
                        Mode::Stop
                    } else {
                        command
                    };
                    true
                });
            }
        };
    }
}

impl Controls {
    pub fn ended(&self) -> bool {
        self.mode.has_changed().is_err() || matches!(*self.mode.borrow(), Mode::Stop | Mode::Hangup)
    }

    pub async fn wait_for_end(&mut self) {
        let _ = self
            .mode
            .wait_for(|m| matches!(m, Mode::Stop | Mode::Hangup))
            .await;
    }

    /// Read the latest state even if the handshake already observed its update.
    pub fn initial_mute(&mut self) -> Option<bool> {
        let mode = *self.mode.borrow_and_update();
        self.mode.has_changed().ok()?;
        match mode {
            Mode::Listen => Some(false),
            Mode::Mute => Some(true),
            _ => None,
        }
    }

    pub fn allows_input(&self) -> bool {
        let mode = self.mode.borrow();
        *mode == Mode::Listen && !self.mode.has_changed().unwrap_or(true)
    }

    pub fn allows_transcript(&self) -> bool {
        self.allows_input() && *self.playback.borrow() == self.handled_interrupts
    }

    pub async fn next(&mut self) -> Mode {
        tokio::select! {
            biased;
            update = self.mode.changed() => {
                if update.is_err() { return Mode::Hangup }
                *self.mode.borrow_and_update()
            }
            update = self.playback.changed() => {
                if update.is_err() { return Mode::Hangup }
                let count = *self.playback.borrow_and_update();
                if count == self.handled_interrupts {
                    Mode::Quiet
                } else {
                    self.handled_interrupts = count;
                    Mode::Interrupt
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{Duration, timeout};

    async fn next(controls: &mut Controls) -> Mode {
        timeout(Duration::from_secs(1), controls.next())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn playback_cannot_overwrite_a_pending_mute() {
        for command in [Mode::Quiet, Mode::Interrupt] {
            let (voice, mut controls) = Voice::channel(false);
            voice.signal(Mode::Mute);
            voice.signal(command);
            assert_eq!(*controls.mode.borrow(), Mode::Mute);
            assert!(!controls.allows_input());
            assert_eq!(next(&mut controls).await, Mode::Mute);
            assert_eq!(next(&mut controls).await, command);
            assert!(!controls.allows_input());

            voice.signal(Mode::Listen);
            // Wait for the consumer to clear stale audio before resuming.
            assert!(!controls.allows_input());
            assert_eq!(next(&mut controls).await, Mode::Listen);
            assert!(controls.allows_input());
        }
    }

    #[tokio::test]
    async fn coalesced_controls_keep_cancellation_and_the_latest_mic_state() {
        let (voice, mut controls) = Voice::channel(false);
        for command in [Mode::Mute, Mode::Interrupt, Mode::Quiet, Mode::Listen] {
            voice.signal(command);
        }
        assert!(!controls.allows_input());
        assert_eq!(next(&mut controls).await, Mode::Listen);
        assert!(!controls.allows_transcript());
        assert_eq!(next(&mut controls).await, Mode::Interrupt);
        assert!(controls.allows_transcript());
        voice.signal(Mode::Quiet);
        assert_eq!(next(&mut controls).await, Mode::Quiet);
        assert!(controls.allows_input());
    }

    #[tokio::test]
    async fn ending_a_call_dominates_late_controls_and_held_mute_cancels_release() {
        for terminal in [Mode::Hangup, Mode::Stop] {
            let (voice, mut controls) = Voice::channel(false);
            for command in [Mode::Mute, terminal, Mode::Quiet, Mode::Listen] {
                voice.signal(command);
            }
            assert_eq!(next(&mut controls).await, terminal);
            assert_eq!(controls.initial_mute(), None);
            assert!(!controls.allows_input());
        }
        let (voice, mut controls) = Voice::channel(true);
        voice.signal(Mode::Mute);
        voice.signal(Mode::Release);
        assert_eq!(next(&mut controls).await, Mode::Stop);
        assert!(!controls.allows_input());
    }
}
