//! Client-side scheduling contract. Actual target binding, authorization,
//! input fencing and cancellation remain the responsibility of the host.

pub mod cuemesh;
pub mod keyboard;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Guide,
    Control,
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observation {
    pub generation: u64,
    pub sequence: u64,
}

/// Single-owner local gate. A host must serialize its use and perform native
/// authorization and target/freshness checks immediately before dispatch.
#[derive(Debug)]
pub struct SessionGate {
    mode: Mode,
    generation: u64,
    latest: Option<Observation>,
    consumed: bool,
}

impl Default for SessionGate {
    fn default() -> Self {
        Self {
            mode: Mode::Guide,
            generation: 0,
            latest: None,
            consumed: false,
        }
    }
}

impl SessionGate {
    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The owning client calls this only after receiving an explicit host grant.
    /// Changing mode invalidates observations from the previous generation.
    pub fn enter_control(&mut self) {
        self.mode = Mode::Control;
        self.generation += 1;
        self.latest = None;
        self.consumed = false;
    }

    /// Called on explicit Stop or takeover. Host cancellation must still be
    /// requested and observed separately.
    pub fn interrupt(&mut self) {
        self.mode = Mode::Paused;
        self.generation += 1;
        self.latest = None;
        self.consumed = false;
    }

    /// Resume in guidance mode, not in the old control mode.
    pub fn resume_guidance(&mut self) {
        self.mode = Mode::Guide;
        self.generation += 1;
        self.latest = None;
        self.consumed = false;
    }

    /// Ingest a host-proven observation for this generation.
    pub fn observe(&mut self, observation: Observation) -> bool {
        if self.mode == Mode::Paused
            || observation.generation != self.generation
            || self
                .latest
                .is_some_and(|old| old.sequence >= observation.sequence)
        {
            return false;
        }
        self.latest = Some(observation);
        self.consumed = false;
        true
    }

    /// Admit at most one scheduling decision for current evidence, without
    /// granting input authority. Uncertain or unverified dispatch is not retried.
    pub fn admit(&mut self, observation: Observation) -> bool {
        if self.mode != Mode::Control || self.consumed || self.latest != Some(observation) {
            return false;
        }
        self.consumed = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::{fixture, rstest};

    #[fixture]
    fn control_gate() -> SessionGate {
        let mut gate = SessionGate::default();
        gate.enter_control();
        gate
    }

    fn sample(gate: &SessionGate, sequence: u64) -> Observation {
        Observation {
            generation: gate.generation(),
            sequence,
        }
    }

    #[test]
    fn guidance_never_admits_input() {
        let mut gate = SessionGate::default();
        let observed = sample(&gate, 1);
        assert!(gate.observe(observed));
        assert!(!gate.admit(observed));
    }

    #[rstest]
    #[case::monotonic_progress(1, 2, true)]
    #[case::equal_sequence_rejected(2, 2, false)]
    #[case::stale_sequence_rejected(3, 1, false)]
    fn session_gate_enforces_strict_sequence_ordering(
        mut control_gate: SessionGate,
        #[case] first_seq: u64,
        #[case] second_seq: u64,
        #[case] expect_second_accepted: bool,
    ) {
        let first = sample(&control_gate, first_seq);
        assert!(control_gate.observe(first));
        assert!(control_gate.admit(first));
        let second = sample(&control_gate, second_seq);
        assert_eq!(control_gate.observe(second), expect_second_accepted);
        assert_eq!(control_gate.admit(second), expect_second_accepted);
    }

    #[test]
    fn control_needs_fresh_evidence_and_consumes_it_once() {
        let mut gate = SessionGate::default();
        let guide = sample(&gate, 1);
        assert!(gate.observe(guide));
        gate.enter_control();
        assert!(!gate.admit(guide));
        let observed = sample(&gate, 1);
        assert!(gate.observe(observed));
        assert!(gate.admit(observed));
        assert!(!gate.admit(observed));
        let next = sample(&gate, 2);
        assert!(gate.observe(next));
        assert!(gate.admit(next));
    }

    #[test]
    fn interrupt_rejects_late_observations_and_requires_new_control() {
        let mut gate = SessionGate::default();
        gate.enter_control();
        let prior = sample(&gate, 1);
        assert!(gate.observe(prior));
        gate.interrupt();
        assert_eq!(gate.mode(), Mode::Paused);
        assert!(!gate.admit(prior));
        assert!(!gate.observe(prior));
        assert!(!gate.observe(sample(&gate, 2)));
        gate.resume_guidance();
        let guide = sample(&gate, 1);
        assert!(gate.observe(guide));
        assert!(!gate.admit(guide));
        gate.enter_control();
        assert!(!gate.observe(guide));
        let fresh = sample(&gate, 1);
        assert!(gate.observe(fresh));
        assert!(gate.admit(fresh));
    }

    #[test]
    fn older_and_duplicate_observations_do_not_reopen_admission() {
        let mut gate = SessionGate::default();
        gate.enter_control();
        let latest = sample(&gate, 2);
        assert!(gate.observe(latest));
        assert!(gate.admit(latest));
        assert!(!gate.observe(sample(&gate, 1)));
        assert!(!gate.observe(latest));
        assert!(!gate.admit(latest));
    }
}
