//! Graceful human-in-the-loop mouse/keyboard takeover pause & resume gate.
// i18n-allow-file: spoken Chinese/English resume and stop phrase lexicon.
//!
//! When the user physically moves the mouse (or hits Escape in `dcc-cua-sdk`),
//! DCC Buddy immediately yields cursor control instead of fighting the user or
//! aborting the entire session:
//! 1. Hides the DCC Buddy companion cursor so the human's native OS cursor has
//!    exclusive visual ownership.
//! 2. Emits `human_takeover_paused` to show the amber pause Dynamic Island card.
//! 3. Waits up to 5 minutes for the user to finish manual adjustments and either:
//!    - Click **Resume** / press `Tab` (optionally with a follow-up instruction),
//!    - Say `"继续"` / `"resume"` (or speak a new follow-up instruction), or
//!    - Click **Stop** / press `Esc` / say `"停止"` to abort cleanly.
//! 4. On resume, clears the interrupt latch, re-observes the fresh screen so all
//!    manual edits are preserved, and seamlessly continues the task.

use super::{Emit, Mode, running, timing};
use anyhow::{Result, bail, ensure};
use serde_json::json;
#[cfg(any(windows, test))]
use std::time::Instant;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{oneshot, watch};

pub const TAKEOVER_PAUSE_TIMEOUT: Duration = Duration::from_secs(300);
pub const DEFAULT_AUTO_RESUME_IDLE: Duration = Duration::from_millis(3_200);
const AUTO_RESUME_POLL_MS: u64 = 80;
const IDLE_JITTER_PX: i32 = 3;

/// Deterministic cursor + mouse-button stillness tracker for hands-off auto-resume.
/// Resets the idle clock whenever the physical cursor moves beyond `IDLE_JITTER_PX`
/// or any mouse button remains pressed, firing once continuously still for `threshold`.
#[derive(Debug, Default)]
pub struct MouseIdleDetector {
    anchor: Option<[i32; 2]>,
    idle_since: Option<Instant>,
}

impl MouseIdleDetector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(
        &mut self,
        cursor_pos: Option<[i32; 2]>,
        any_button_down: bool,
        now: Instant,
        threshold: Duration,
    ) -> bool {
        if any_button_down {
            self.anchor = cursor_pos.or(self.anchor);
            self.idle_since = None;
            return false;
        }
        if let Some(pos) = cursor_pos {
            match self.anchor {
                Some(prev)
                    if (pos[0] - prev[0]).abs() <= IDLE_JITTER_PX
                        && (pos[1] - prev[1]).abs() <= IDLE_JITTER_PX => {}
                _ => {
                    self.anchor = Some(pos);
                    self.idle_since = Some(now);
                    return false;
                }
            }
        }
        let since = *self.idle_since.get_or_insert(now);
        now.saturating_duration_since(since) >= threshold
    }
}

#[cfg(windows)]
fn physical_mouse_button_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON,
    };
    unsafe {
        ((GetAsyncKeyState(i32::from(VK_LBUTTON)) as u16) & 0x8000 != 0)
            || ((GetAsyncKeyState(i32::from(VK_RBUTTON)) as u16) & 0x8000 != 0)
            || ((GetAsyncKeyState(i32::from(VK_MBUTTON)) as u16) & 0x8000 != 0)
    }
}

#[cfg(not(windows))]
fn physical_mouse_button_down() -> bool {
    false
}

/// Resolve the configured hands-off auto-resume idle window (`3.2 s` default;
/// `DCC_BUDDY_TAKEOVER_AUTO_RESUME_MS=0` disables auto-resume for manual-only mode).
pub fn configured_auto_resume_idle() -> Option<Duration> {
    if super::exchange::enabled() {
        return None;
    }
    match std::env::var("DCC_BUDDY_TAKEOVER_AUTO_RESUME_MS") {
        Ok(raw) => {
            let trimmed = raw.trim();
            if matches!(trimmed, "0" | "false" | "FALSE" | "off" | "OFF") {
                None
            } else {
                trimmed
                    .parse::<u64>()
                    .ok()
                    .map(|ms| Duration::from_millis(ms.clamp(600, 120_000)))
                    .or(Some(DEFAULT_AUTO_RESUME_IDLE))
            }
        }
        Err(_) => Some(DEFAULT_AUTO_RESUME_IDLE),
    }
}
/// Observed in Skydive (`double-tap Esc outside Skydive to stop`): two rising
/// edges of `VK_ESCAPE` within 420 ms trigger an immediate emergency stop even
/// when an external application owns foreground focus.
#[cfg(any(windows, test))]
pub const DOUBLE_ESC_WINDOW: Duration = Duration::from_millis(420);
#[cfg(any(windows, test))]
pub const DOUBLE_ESC_MIN_GAP: Duration = Duration::from_millis(30);
#[cfg(windows)]
const DOUBLE_ESC_POLL_MS: u64 = 25;

/// Deterministic rising-edge state machine for global double-tap `Esc` detection.
#[cfg(any(windows, test))]
#[derive(Debug, Default)]
pub struct DoubleEscDetector {
    prev_down: bool,
    last_tap: Option<Instant>,
}

#[cfg(any(windows, test))]
impl DoubleEscDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed the current physical `Esc` key state at `now`.
    /// Returns `true` exactly on the second distinct press within
    /// `[DOUBLE_ESC_MIN_GAP, DOUBLE_ESC_WINDOW]`. Holding `Esc` down never triggers.
    pub fn update(&mut self, esc_down: bool, now: Instant) -> bool {
        let rising_edge = esc_down && !self.prev_down;
        self.prev_down = esc_down;
        if !rising_edge {
            return false;
        }
        if let Some(prev) = self.last_tap {
            let gap = now.saturating_duration_since(prev);
            if gap >= DOUBLE_ESC_MIN_GAP && gap <= DOUBLE_ESC_WINDOW {
                self.last_tap = None;
                return true;
            }
        }
        self.last_tap = Some(now);
        false
    }
}

/// Scoped RAII global double-tap `Esc` emergency stop watcher.
///
/// Uses read-only `GetAsyncKeyState(VK_ESCAPE)` polling every 25 ms strictly
/// while a visual CUA task is running (zero global keyboard hooks, zero CPU
/// when idle, cleanly stopped on drop).
pub struct DoubleEscWatcher {
    stop: Arc<AtomicBool>,
}

impl DoubleEscWatcher {
    pub fn start<F>(mode_tx: watch::Sender<Mode>, on_trigger: F) -> Self
    where
        F: FnOnce() + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let disabled = std::env::var("DCC_BUDDY_DISABLE_DOUBLE_ESC")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"));
        if !disabled {
            Self::spawn_poller(Arc::clone(&stop), mode_tx, on_trigger);
        }
        Self { stop }
    }

    #[cfg(windows)]
    fn spawn_poller<F>(stop: Arc<AtomicBool>, mode_tx: watch::Sender<Mode>, on_trigger: F)
    where
        F: FnOnce() + Send + 'static,
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};

        let _ = std::thread::Builder::new()
            .name("skydive-double-esc".into())
            .spawn(move || {
                let mut detector = DoubleEscDetector::new();
                // Seed initial key state so a pre-held Esc key does not count as tap 1.
                // SAFETY: GetAsyncKeyState is a read-only Win32 key state query.
                let initial_down =
                    unsafe { (GetAsyncKeyState(i32::from(VK_ESCAPE)) as u16) & 0x8000 != 0 };
                detector.prev_down = initial_down;

                while !stop.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(DOUBLE_ESC_POLL_MS));
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    // SAFETY: GetAsyncKeyState is a read-only Win32 key state query.
                    let down =
                        unsafe { (GetAsyncKeyState(i32::from(VK_ESCAPE)) as u16) & 0x8000 != 0 };
                    if detector.update(down, Instant::now()) {
                        timing::mark("double_esc_emergency_stop");
                        crate::diag::record("computer.double_esc_stop", json!({}));
                        let _ = mode_tx.send(Mode::Stop);
                        on_trigger();
                        break;
                    }
                }
            });
    }

    #[cfg(not(windows))]
    fn spawn_poller<F>(_stop: Arc<AtomicBool>, _mode_tx: watch::Sender<Mode>, _on_trigger: F)
    where
        F: FnOnce() + Send + 'static,
    {
    }
}

impl Drop for DoubleEscWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TakeoverDecision {
    Resume(Option<String>),
    Stop,
}

struct PendingTakeover {
    id: String,
    answer: oneshot::Sender<TakeoverDecision>,
}

#[derive(Default, Clone)]
pub struct TakeoverPause(Arc<Mutex<Option<PendingTakeover>>>);

impl TakeoverPause {
    pub fn pending(&self) -> bool {
        self.0.lock().unwrap().is_some()
    }

    /// Resolve a pending human-takeover pause from the HUD card or hotkey (`Tab`/`Esc`).
    pub fn respond_ui(&self, id: Option<&str>, resume: bool, instruction: Option<String>) -> bool {
        let mut slot = self.0.lock().unwrap();
        if let Some(pending) = slot.as_ref()
            && id.is_none_or(|wanted| wanted == pending.id)
        {
            let choice = slot.take().expect("pending takeover");
            let decision = if resume {
                let cleaned = instruction
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                TakeoverDecision::Resume(cleaned)
            } else {
                TakeoverDecision::Stop
            };
            return choice.answer.send(decision).is_ok();
        }
        false
    }

    /// Resolve a pending human-takeover pause via live microphone speech.
    /// Recognizes explicit stop phrases, pure resume phrases, or spoken
    /// follow-up instructions that steer the resumed run.
    pub fn respond_speech(&self, transcript: &str) -> bool {
        let trimmed = transcript.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(decision) = parse_takeover_speech(trimmed) else {
            return false;
        };
        let mut slot = self.0.lock().unwrap();
        let Some(choice) = slot.take() else {
            return false;
        };
        choice.answer.send(decision).is_ok()
    }

    /// Pause execution gracefully after human cursor takeover.
    /// Fails closed immediately when `interactive` is `false` (headless fixture runs).
    #[allow(dead_code)]
    pub async fn request(
        &self,
        mode: &mut watch::Receiver<Mode>,
        emit: &Emit,
        app_name: &str,
        step_purpose: &str,
        interactive: bool,
    ) -> Result<TakeoverDecision> {
        self.request_with_auto_resume(mode, emit, app_name, step_purpose, interactive, None)
            .await
    }

    /// Pause execution gracefully on human takeover, displaying a clear on-screen
    /// GuideKit note and optionally auto-resuming once physical mouse motion and
    /// mouse buttons stay completely idle for `auto_resume_idle`.
    pub async fn request_with_auto_resume(
        &self,
        mode: &mut watch::Receiver<Mode>,
        emit: &Emit,
        app_name: &str,
        step_purpose: &str,
        interactive: bool,
        auto_resume_idle: Option<Duration>,
    ) -> Result<TakeoverDecision> {
        running(mode)?;
        if !interactive && auto_resume_idle.is_none() {
            timing::mark("human_takeover_non_interactive_stopped");
            bail!("{}", tr!("computer.human_takeover"));
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let mut slot = self.0.lock().unwrap();
            ensure!(slot.is_none(), "{}", tr!("computer.focus_review_pending"));
            *slot = Some(PendingTakeover {
                id: id.clone(),
                answer: tx,
            });
        }
        let pause_message = if let Some(idle_dur) = auto_resume_idle {
            let secs = (idle_dur.as_secs_f32()).round().max(1.0) as u64;
            tr!("computer.human_takeover_auto_resume_note", secs = secs)
        } else {
            tr!("computer.human_takeover")
        };
        crate::guide_overlay::write_action_note(&tr!("ui.guide.reply_paused"), &pause_message);
        timing::mark("human_takeover_paused");
        crate::diag::record(
            "computer.human_takeover_paused",
            json!({
                "id": id,
                "app": app_name,
                "step": crate::diag::preview(step_purpose, 120),
                "timeout_secs": TAKEOVER_PAUSE_TIMEOUT.as_secs(),
                "auto_resume_ms": auto_resume_idle.map(|d| d.as_millis() as u64),
            }),
        );
        emit(json!({
            "op": "human_takeover_paused",
            "id": id,
            "app": app_name,
            "step": step_purpose,
            "message": pause_message,
            "auto_resume_ms": auto_resume_idle.map(|d| d.as_millis() as u64),
        }));
        let mut mode_stopped = false;
        let mut auto_resumed = false;
        let idle_fut = async {
            let Some(threshold) = auto_resume_idle else {
                std::future::pending::<()>().await;
                return;
            };
            let mut det = MouseIdleDetector::new();
            let _ = det.update(
                crate::platform::cursor_position().map(|(x, y)| [x, y]),
                physical_mouse_button_down(),
                Instant::now(),
                threshold,
            );
            loop {
                tokio::time::sleep(Duration::from_millis(AUTO_RESUME_POLL_MS)).await;
                if det.update(
                    crate::platform::cursor_position().map(|(x, y)| [x, y]),
                    physical_mouse_button_down(),
                    Instant::now(),
                    threshold,
                ) {
                    return;
                }
            }
        };
        let decision = tokio::select! {
            biased;
            _ = mode.changed() => {
                mode_stopped = true;
                TakeoverDecision::Stop
            }
            _ = tokio::time::sleep(TAKEOVER_PAUSE_TIMEOUT) => TakeoverDecision::Stop,
            decision = rx => decision.unwrap_or(TakeoverDecision::Stop),
            () = idle_fut => {
                auto_resumed = true;
                TakeoverDecision::Resume(None)
            }
        };
        self.respond_ui(Some(&id), false, None);
        crate::guide_overlay::clear_action_note();
        let resumed = !mode_stopped && matches!(decision, TakeoverDecision::Resume(_));
        let followup = match &decision {
            TakeoverDecision::Resume(extra) if !mode_stopped => extra.clone(),
            _ => None,
        };
        emit(json!({
            "op": "human_takeover_resumed",
            "id": id,
            "resumed": resumed,
            "auto_resumed": auto_resumed,
            "instruction": followup,
            "message": if resumed {
                tr!("computer.human_takeover_resumed")
            } else {
                tr!("computer.human_takeover")
            },
        }));
        timing::mark(if auto_resumed {
            "human_takeover_auto_resumed"
        } else if resumed {
            "human_takeover_resumed"
        } else {
            "human_takeover_stopped"
        });
        crate::diag::record(
            "computer.human_takeover_resolved",
            json!({
                "id": id,
                "resumed": resumed,
                "auto_resumed": auto_resumed,
                "has_instruction": followup.is_some(),
            }),
        );
        ensure!(!mode_stopped, "{}", tr!("computer.stopped"));
        running(mode)?;
        Ok(decision)
    }
}

fn matches_stop_keyword(lower: &str, kw: &str) -> bool {
    if lower == kw {
        return true;
    }
    if kw.is_ascii() {
        lower.match_indices(kw).any(|(start, _)| {
            let before_ok = lower[..start]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphanumeric());
            let after_ok = lower[start + kw.len()..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_alphanumeric());
            before_ok && after_ok
        })
    } else {
        lower.contains(kw)
    }
}

fn parse_takeover_speech(transcript: &str) -> Option<TakeoverDecision> {
    let clean = transcript
        .trim()
        .trim_matches(|c: char| matches!(c, '。' | '，' | ',' | '.' | '!' | '！' | '?' | '？'));
    if clean.is_empty() {
        return None;
    }
    let lower = clean.to_ascii_lowercase();

    // 1. Explicit stop phrases take precedence (regardless of utterance length),
    // excluding negated stop cues such as "don't stop" / "不要停止".
    const STOP_WORDS: &[&str] = &[
        "停止",
        "取消",
        "别做了",
        "算了",
        "不用了",
        "结束了",
        "不用继续",
        "stop",
        "cancel",
        "abort",
        "quit",
        "never mind",
    ];
    let negated_stop = ["don't ", "do not ", "不要", "别停"]
        .iter()
        .any(|neg| lower.contains(neg));
    if !negated_stop && STOP_WORDS.iter().any(|kw| matches_stop_keyword(&lower, kw)) {
        return Some(TakeoverDecision::Stop);
    }

    // 2. Pure resume phrases (no additional instruction).
    const RESUME_EXACT: &[&str] = &[
        "继续",
        "继续吧",
        "继续执行",
        "恢复",
        "好了",
        "可以了",
        "接着做",
        "接着来",
        "交给你了",
        "你来吧",
        "resume",
        "continue",
        "go ahead",
        "carry on",
        "done",
        "ready",
        "keep going",
    ];
    if RESUME_EXACT.iter().any(|kw| lower == *kw) {
        return Some(TakeoverDecision::Resume(None));
    }

    // 3. Resume prefix + follow-up instruction (e.g. "继续，把标题改成蓝色" / "continue, click save").
    const RESUME_PREFIXES: &[&str] = &[
        "继续执行",
        "继续吧",
        "继续",
        "恢复执行",
        "恢复",
        "好了",
        "可以了",
        "接着",
        "continue",
        "resume",
        "go ahead",
        "ok ",
        "okay ",
    ];
    for prefix in RESUME_PREFIXES {
        if let Some(rest) = strip_prefix_case_insensitive(clean, prefix) {
            let trimmed = rest.trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, '，' | ',' | '。' | '.' | '、' | ':' | '：')
            });
            if trimmed.is_empty() {
                return Some(TakeoverDecision::Resume(None));
            }
            return Some(TakeoverDecision::Resume(Some(trimmed.to_owned())));
        }
    }

    // 4. Any meaningful spoken instruction (>= 2 chars) while paused resumes with that follow-up.
    if clean.chars().count() >= 2 {
        return Some(TakeoverDecision::Resume(Some(clean.to_owned())));
    }
    None
}

fn strip_prefix_case_insensitive<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let plen = prefix.len();
    if text.len() < plen || !text.is_char_boundary(plen) {
        return None;
    }
    if text[..plen].eq_ignore_ascii_case(prefix) {
        Some(&text[plen..])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn ui_resume_with_and_without_instruction_and_stale_id_rejected() {
        let pause = TakeoverPause::default();
        let (_tx, mut rx) = watch::channel(Mode::Listen);
        let (notify, mut events) = mpsc::unbounded_channel();
        let emit: Emit = Arc::new(move |v| {
            if v["op"] == "human_takeover_paused" {
                notify.send(v["id"].as_str().unwrap().to_owned()).unwrap();
            }
        });

        let (res, _) = tokio::join!(
            pause.request(&mut rx, &emit, "Notepad", "type summary", true),
            async {
                let id = events.recv().await.unwrap();
                assert!(pause.pending());
                assert!(!pause.respond_ui(Some("stale"), true, None));
                assert!(pause.respond_ui(
                    Some(&id),
                    true,
                    Some("  add a timestamp at the bottom  ".into())
                ));
                assert!(!pause.respond_ui(Some(&id), true, None));
            }
        );
        assert_eq!(
            res.unwrap(),
            TakeoverDecision::Resume(Some("add a timestamp at the bottom".into()))
        );
        assert!(!pause.pending());

        let (res2, _) = tokio::join!(
            pause.request(&mut rx, &emit, "Notepad", "save file", true),
            async {
                let id = events.recv().await.unwrap();
                assert!(pause.respond_ui(Some(&id), true, Some("   ".into())));
            }
        );
        assert_eq!(res2.unwrap(), TakeoverDecision::Resume(None));
    }

    #[test]
    fn speech_resume_stop_and_followup_instruction_parsing() {
        assert_eq!(
            parse_takeover_speech("继续"),
            Some(TakeoverDecision::Resume(None))
        );
        assert_eq!(
            parse_takeover_speech("好了！"),
            Some(TakeoverDecision::Resume(None))
        );
        assert_eq!(
            parse_takeover_speech("Resume."),
            Some(TakeoverDecision::Resume(None))
        );
        assert_eq!(
            parse_takeover_speech("继续，把颜色改成蓝色"),
            Some(TakeoverDecision::Resume(Some("把颜色改成蓝色".into())))
        );
        assert_eq!(
            parse_takeover_speech("continue, click submit"),
            Some(TakeoverDecision::Resume(Some("click submit".into())))
        );
        assert_eq!(
            parse_takeover_speech("把字体放大一点"),
            Some(TakeoverDecision::Resume(Some("把字体放大一点".into())))
        );
        assert_eq!(parse_takeover_speech("停止"), Some(TakeoverDecision::Stop));
        assert_eq!(
            parse_takeover_speech("cancel"),
            Some(TakeoverDecision::Stop)
        );
    }

    #[tokio::test]
    async fn mode_stop_cancels_takeover_pause() {
        let pause = TakeoverPause::default();
        let (tx, mut rx) = watch::channel(Mode::Listen);
        let (notify, mut events) = mpsc::unbounded_channel();
        let emit: Emit = Arc::new(move |v| {
            if v["op"] == "human_takeover_paused" {
                notify.send(v["id"].as_str().unwrap().to_owned()).unwrap();
            }
        });
        let (res, _) = tokio::join!(
            pause.request(&mut rx, &emit, "Chrome", "draw bridge", true),
            async {
                let _id = events.recv().await.unwrap();
                tx.send(Mode::Stop).unwrap();
            }
        );
        assert!(res.is_err());
        assert!(!pause.pending());
    }

    #[tokio::test]
    async fn non_interactive_fails_closed() {
        let pause = TakeoverPause::default();
        let (_tx, mut rx) = watch::channel(Mode::Listen);
        let emit: Emit = Arc::new(|_| {});
        let res = pause
            .request(&mut rx, &emit, "Chrome", "click button", false)
            .await;
        assert!(res.is_err());
        assert!(!pause.pending());
    }

    #[test]
    fn double_esc_detector_triggers_only_on_two_distinct_taps_within_window() {
        let mut det = DoubleEscDetector::new();
        let t0 = Instant::now();

        // Tap 1 press & hold must never trigger.
        assert!(!det.update(true, t0));
        assert!(!det.update(true, t0 + Duration::from_millis(80)));
        assert!(!det.update(true, t0 + Duration::from_millis(160)));
        assert!(!det.update(false, t0 + Duration::from_millis(180)));

        // Too-fast switch bounce (< 30 ms from tap 1) does not trigger.
        let mut bounce = DoubleEscDetector::new();
        assert!(!bounce.update(true, t0));
        assert!(!bounce.update(false, t0 + Duration::from_millis(10)));
        assert!(!bounce.update(true, t0 + Duration::from_millis(20)));

        // Tap 2 within 420 ms triggers cleanly.
        assert!(det.update(true, t0 + Duration::from_millis(260)));
        assert!(!det.update(false, t0 + Duration::from_millis(300)));

        // A third tap immediately after reset starts a new pair instead of re-triggering.
        assert!(!det.update(true, t0 + Duration::from_millis(360)));
        assert!(!det.update(false, t0 + Duration::from_millis(400)));

        // Slow tap (> 420 ms later) does not trigger.
        assert!(!det.update(true, t0 + Duration::from_millis(900)));
    }

    #[test]
    fn longer_stop_requests_stop_without_matching_substrings_or_negations() {
        assert_eq!(
            parse_takeover_speech("Please stop now"),
            Some(TakeoverDecision::Stop)
        );
        assert_eq!(
            parse_takeover_speech("请立即停止当前所有操作"),
            Some(TakeoverDecision::Stop)
        );
        assert_ne!(
            parse_takeover_speech("don't stop, continue"),
            Some(TakeoverDecision::Stop)
        );
        assert_ne!(
            parse_takeover_speech("open desktop panel"),
            Some(TakeoverDecision::Stop)
        );
    }

    #[test]
    fn mouse_idle_detector_resets_on_motion_or_held_buttons_and_fires_after_stillness() {
        let mut det = MouseIdleDetector::new();
        let t0 = Instant::now();
        let need = Duration::from_millis(3_200);

        assert!(!det.update(Some([100, 100]), false, t0, need));
        // Tiny <= 3px sensor jitter does NOT reset stillness.
        assert!(!det.update(
            Some([102, 99]),
            false,
            t0 + Duration::from_millis(1_500),
            need
        ));
        // Real cursor movement resets idle timer.
        assert!(!det.update(
            Some([240, 180]),
            false,
            t0 + Duration::from_millis(2_800),
            need
        ));
        assert!(!det.update(
            Some([240, 180]),
            false,
            t0 + Duration::from_millis(5_000),
            need
        ));
        // Held mouse button keeps resetting idle timer.
        assert!(!det.update(
            Some([240, 180]),
            true,
            t0 + Duration::from_millis(5_500),
            need
        ));
        // 3.2s of genuine stillness after button release triggers auto-resume!
        assert!(!det.update(
            Some([240, 180]),
            false,
            t0 + Duration::from_millis(5_600),
            need
        ));
        assert!(det.update(
            Some([241, 180]),
            false,
            t0 + Duration::from_millis(8_850),
            need
        ));
    }
}
