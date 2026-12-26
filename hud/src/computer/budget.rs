//! Owned by the entire turn. A focus review or file-dialog handoff must
//! never renew the lifetime or grant another set of steps.
use anyhow::{Result, ensure};
use std::time::{Duration, Instant};

pub(super) struct Budget {
    deadline: Instant,
    steps: usize,
    inputs: usize,
}

impl Budget {
    pub(super) fn new(exchange: bool) -> Self {
        let (seconds, steps, inputs) = if exchange {
            // Two existing 80-step editor stages. An observed numeric edit
            // uses a field click and at most two inputs per component.
            (1200, 160, 160 * 9)
        } else {
            (360, 30, 30)
        };
        Self {
            deadline: Instant::now() + Duration::from_secs(seconds),
            steps,
            inputs,
        }
    }
    pub(super) fn check(&self) -> Result<()> {
        ensure!(
            Instant::now() < self.deadline,
            "已达到本轮时间上限，停止后续输入"
        );
        Ok(())
    }
    pub(super) fn step(&mut self) -> Result<()> {
        self.check()?;
        ensure!(self.steps > 0, "已达到本轮步骤上限，结果待核实");
        self.steps -= 1;
        Ok(())
    }
    pub(super) fn input(&mut self) -> Result<()> {
        self.check()?;
        ensure!(self.inputs > 0, "已达到本轮输入上限，结果待核实");
        self.inputs -= 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reentry_does_not_restore_spent_work_or_allow_late_dispatch() {
        let mut b = Budget::new(false);
        for _ in 0..3 {
            for _ in 0..10 {
                b.step().unwrap();
                b.input().unwrap();
            }
        }
        assert!(b.step().is_err() && b.input().is_err());
        let mut b = Budget::new(true);
        b.step().unwrap();
        b.deadline = Instant::now();
        assert!(b.input().is_err());
    }
}
