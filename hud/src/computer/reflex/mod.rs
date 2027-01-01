//! Real-time 60–120 Hz closed-loop visual & audio reflex controllers running
//! directly in-process over `dcc-cua-sdk`'s persistent WGC frame pool, raw
//! streaming pointer/key primitives, and `AppAudioListener`'s real-time pitch/ASR
//! pipeline.
//!
//! All controllers are 100% general-purpose computer-use primitives with zero
//! application-specific logic or hardcoded coordinates, guaranteed RAII release
//! of held buttons/keys, and immediate `< 16 ms` yield on human takeover, focus
//! loss, or stop signals.

use crate::{
    audio_signal::MotifMatcher, cua::Lease, loopback_audio::AppAudioListener, voice::Mode,
};
use anyhow::{Result, bail, ensure};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::watch;

mod audio;
mod follow;
mod hold;
mod lanes;
#[cfg(test)]
mod tests;
mod triggers;
mod vision;

pub(crate) use {audio::*, follow::*, hold::*, lanes::*, triggers::*, vision::*};

/// One `(rect, key, condition)` specification for `watch_triggers`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) struct TriggerSpec {
    pub rect: [u16; 4],
    pub key: String,
    pub cond: String,
}

/// One labeled moving target for voice-switched multi-object `track_hold`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) struct VoiceHoldTarget {
    pub label: String,
    pub point: [u16; 2],
}

/// Compact summary returned by every reflex controller for the VLM history log.
#[derive(Clone, Debug)]
pub(crate) struct ReflexOutcome {
    pub summary: String,
    pub actions_fired: usize,
    pub final_point: Option<[u32; 2]>,
}

/// Validate a single key or shortcut string with the exact same security
/// boundary as `Step::Press` (never Win / Alt+F4 / Ctrl+P / Ctrl+Q / Ctrl+V / PrintScreen).
pub(crate) fn validate_safe_key(raw: &str) -> Result<Vec<String>> {
    let chord = crate::shortcut::chord(raw)
        .ok_or_else(|| anyhow::anyhow!("unsupported reflex key `{raw}`"))?;
    let main = chord
        .last()
        .ok_or_else(|| anyhow::anyhow!("empty reflex key"))?;
    let ctrl = chord
        .iter()
        .any(|k| k.to_lowercase().contains("ctrl") || k == "Cmd");
    let alt = chord.iter().any(|k| k.eq_ignore_ascii_case("Alt"));
    let shift = chord.iter().any(|k| k.eq_ignore_ascii_case("Shift"));
    ensure!(
        !chord
            .iter()
            .any(|k| k.ends_with("Win") || matches!(k.as_str(), "PrintScreen"))
            && !(alt && main.eq_ignore_ascii_case("F4"))
            && !(shift && main.eq_ignore_ascii_case("Delete"))
            && !(ctrl && alt && main.eq_ignore_ascii_case("Delete"))
            && !(ctrl && !shift && main.as_str() == "P")
            && !(ctrl && matches!(main.as_str(), "Q" | "V")),
        "risky key `{raw}` rejected in reflex controller"
    );
    Ok(chord)
}

pub(super) fn map_coord(n: u16, space_len: u32, target_len: u32) -> i32 {
    let s = space_len.max(2);
    let t = target_len.max(2);
    let clamped = u32::from(n).min(s - 1);
    (((u64::from(clamped) * u64::from(t) + u64::from(s / 2)) / u64::from(s)).min(u64::from(t - 1)))
        as i32
}

/// Spawn a tiny background listener bridging `watch::Receiver<Mode>` stop signals
/// into an `AtomicBool` polled at `< 5 ns` inside 60–120 Hz native blocking loops.
pub(super) fn spawn_mode_cancel_bridge(
    mode: &watch::Receiver<Mode>,
) -> (Arc<AtomicBool>, tokio::task::JoinHandle<()>) {
    let stop = Arc::new(AtomicBool::new(mode.has_changed().unwrap_or(true)));
    let flag = Arc::clone(&stop);
    let mut rx = mode.clone();
    let handle = tokio::spawn(async move {
        let _ = rx.changed().await;
        flag.store(true, Ordering::Release);
    });
    (stop, handle)
}
