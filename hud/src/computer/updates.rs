//! Thread-safe mid-turn `Updates` queue, HUD `InputWindow` yield synchronization,
//! `Pacing` profiles, focus recovery helpers, and step/time budget guards.

use super::*;

pub struct Outcome {
    pub target: Target,
    pub message: String,
    pub observed: bool,
    pub actions: usize,
}

/// Keep added instructions on the in-flight task while the app is starting
/// or the model is inspecting an image. Never attach them to another task.
#[derive(Clone)]
pub struct Updates {
    words: Arc<Mutex<Option<Vec<String>>>>,
    awaiting: Arc<watch::Sender<bool>>,
    pub(super) review: focus::Review,
    safety: safety::SafetyReview,
    takeover: takeover::TakeoverPause,
    tts_speaking: Arc<std::sync::atomic::AtomicBool>,
    yield_seq: Arc<AtomicU64>,
    pub(super) yield_done: Arc<AtomicU64>,
    yield_demoted: Arc<std::sync::atomic::AtomicBool>,
    yield_notify: Arc<Notify>,
}
impl Default for Updates {
    fn default() -> Self {
        Self::with_tts_speaking(Arc::new(std::sync::atomic::AtomicBool::new(false)))
    }
}
impl Updates {
    pub fn with_tts_speaking(tts_speaking: Arc<std::sync::atomic::AtomicBool>) -> Self {
        Self {
            words: Arc::new(Mutex::new(Some(Vec::new()))),
            awaiting: Arc::new(watch::channel(false).0),
            review: focus::Review::default(),
            safety: safety::SafetyReview::default(),
            takeover: takeover::TakeoverPause::default(),
            tts_speaking,
            yield_seq: Arc::new(AtomicU64::new(0)),
            yield_done: Arc::new(AtomicU64::new(0)),
            yield_demoted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            yield_notify: Arc::new(Notify::new()),
        }
    }
    pub fn tts_speaking(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.tts_speaking)
    }
    pub fn pending_safety(&self) -> bool {
        self.safety.pending()
    }
    pub fn answer_safety_ui(&self, id: Option<&str>, approve: bool) -> bool {
        self.safety.respond_ui(id, approve)
    }
    pub fn answer_safety_speech(&self, transcript: &str) -> bool {
        self.safety.respond_speech(transcript)
    }
    pub fn pending_takeover(&self) -> bool {
        self.takeover.pending()
    }
    pub fn answer_takeover_ui(
        &self,
        id: Option<&str>,
        resume: bool,
        instruction: Option<String>,
    ) -> bool {
        self.takeover.respond_ui(id, resume, instruction)
    }
    pub fn answer_takeover_speech(&self, transcript: &str) -> bool {
        self.takeover.respond_speech(transcript)
    }
    pub(super) async fn request_takeover(
        &self,
        mode: &mut watch::Receiver<Mode>,
        emit: &Emit,
        app_name: &str,
        step_purpose: &str,
        interactive: bool,
    ) -> Result<takeover::TakeoverDecision> {
        let auto_resume = takeover::configured_auto_resume_idle();
        self.takeover
            .request_with_auto_resume(mode, emit, app_name, step_purpose, interactive, auto_resume)
            .await
    }
    pub(super) async fn request_safety(
        &self,
        mode: &mut watch::Receiver<Mode>,
        emit: &Emit,
        purpose: &str,
        action_summary: &str,
        interactive: bool,
    ) -> Result<()> {
        self.safety
            .request(mode, emit, purpose, action_summary, interactive)
            .await
    }
    pub fn next_yield_seq(&self) -> u64 {
        self.yield_seq.fetch_add(1, Ordering::AcqRel) + 1
    }
    pub fn acknowledge_yield(&self, seq: u64, did_demote: bool) {
        self.yield_demoted.store(did_demote, Ordering::Release);
        self.yield_done.fetch_max(seq, Ordering::AcqRel);
        self.yield_notify.notify_waiters();
    }
    pub(super) async fn wait_yield_ack(
        &self,
        seq: u64,
        allow_graceful_timeout: bool,
    ) -> Result<bool> {
        let waited = tokio::time::timeout(Duration::from_millis(900), async {
            while self.yield_done.load(Ordering::Acquire) < seq {
                let notified = self.yield_notify.notified();
                if self.yield_done.load(Ordering::Acquire) >= seq {
                    break;
                }
                notified.await;
            }
        })
        .await;
        if waited.is_err() {
            crate::timing::mark("yield_ack_timeout");
            crate::diag::record(
                "computer.yield_ack_timeout",
                json!({"seq": seq, "graceful": allow_graceful_timeout}),
            );
            if allow_graceful_timeout {
                return Ok(true);
            }
            bail!("{}", tr!("computer.yield_ack_timeout"));
        }
        Ok(self.yield_demoted.load(Ordering::Acquire))
    }
    pub fn pending_focus(&self) -> bool {
        self.review.pending()
    }
    pub fn answer_focus(&self, id: Option<&str>, approve: bool) -> bool {
        self.review.respond(id, approve)
    }
    pub fn hold(&self) {
        if self.words.lock().unwrap().is_some() {
            self.awaiting.send_replace(true);
        }
    }
    pub fn held(&self) -> bool {
        *self.awaiting.borrow()
    }
    pub fn has_pending(&self) -> bool {
        self.held()
            || self
                .words
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|q| !q.is_empty())
    }
    pub fn accept(&self, words: &str) -> Result<()> {
        self.add(words)?;
        self.awaiting.send_replace(false);
        Ok(())
    }
    /// Let the running task continue without merging anything.
    pub fn release(&self) {
        self.awaiting.send_replace(false);
    }
    pub(super) async fn wait(&self, mode: &mut watch::Receiver<Mode>) -> Result<()> {
        if !self.held() {
            return Ok(());
        }
        let mut updates = self.awaiting.subscribe();
        tokio::select! {
            biased;
            _=mode.changed()=>bail!("{}", tr!("computer.update_stop_wait")),
            result=tokio::time::timeout(Duration::from_secs(90),updates.wait_for(|v|!*v))=>{
                result.context(tr!("computer.update_unconfirmed"))??;
                Ok(())
            }
        }
    }
    pub fn add(&self, words: &str) -> Result<()> {
        let mut state = self.words.lock().unwrap();
        let queue = state
            .as_mut()
            .context(tr!("computer.update_already_done"))?;
        let words = words.trim();
        ensure!(
            queue.len() < 4 && !words.is_empty() && words.len() <= 4096,
            "{}",
            tr!("computer.update_busy")
        );
        if queue.last().is_none_or(|s| s != words) {
            queue.push(words.to_owned());
        }
        Ok(())
    }
    pub(super) fn merge(&self, goal: &mut String) -> bool {
        if self.held() {
            return true;
        }
        let mut state = self.words.lock().unwrap();
        let Some(queue) = state.as_mut() else {
            return false;
        };
        if queue.is_empty() {
            return false;
        }
        for part in queue.drain(..) {
            if goal.lines().last() == Some(part.as_str()) {
                continue;
            }
            goal.push('\n');
            goal.push_str(&part);
        }
        true
    }
    /// Linearize completion with admission. No update acknowledged between the
    /// last image check and task teardown can disappear into the previous turn.
    pub fn seal_if_idle(&self) -> bool {
        let mut state = self.words.lock().unwrap();
        if self.held() || state.as_ref().is_some_and(|q| !q.is_empty()) {
            return false;
        }
        *state = None;
        true
    }
}

pub(super) fn parse<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T> {
    let cleaned = compact::strip_think_and_fence(raw)?;
    let slice = match (cleaned.find('{'), cleaned.rfind('}')) {
        (Some(s), Some(e)) if e >= s => &cleaned[s..=e],
        _ => cleaned.as_str(),
    };
    serde_json::from_str(slice).context(tr!("computer.parse_invalid_step"))
}
pub(super) fn running(mode: &watch::Receiver<Mode>) -> Result<()> {
    ensure!(
        !mode.has_changed().unwrap_or(true),
        "{}",
        tr!("computer.stopped")
    );
    Ok(())
}
pub(super) fn status(emit: &Emit, text: &str) {
    emit(json!({"op":"computer_status","message":text}));
}

pub(super) type HudStepMeta = (
    String,
    Option<[u16; 2]>,
    Option<[u16; 2]>,
    Option<[u16; 2]>,
    Option<String>,
);

pub(super) fn hud_step_action_id(step: &Step) -> &'static str {
    match step {
        Step::Click { .. } | Step::MiddleClick { .. } | Step::ClickElement { .. } => "click",
        Step::DoubleClick { .. } => "double_click",
        Step::RightClick { .. } => "right_click",
        Step::Move { .. }
        | Step::Zoom { .. }
        | Step::LockRoi { .. }
        | Step::ClearRoi
        | Step::WebSearch { .. }
        | Step::DccSearch { .. } => "observe",
        Step::Scroll { .. } => "scroll",
        Step::Drag { .. } | Step::Stroke { .. } | Step::TrackHold { .. } => "drag",
        Step::TrackFollow { .. } => "click",
        Step::Press { .. }
        | Step::HoldUntil { .. }
        | Step::WatchTriggers { .. }
        | Step::WatchLanes { .. }
        | Step::AudioWatch { .. }
        | Step::WatchSpeech { .. } => "key",
        Step::Type { .. }
        | Step::TypeElement { .. }
        | Step::SetField(_)
        | Step::NumericFields(_)
        | Step::Answer { .. }
        | Step::Handwrite { .. } => "text",
        Step::OpenUrl { .. } => "navigate",
        Step::ExchangePath { .. } => "transfer",
        Step::DccCall { .. } | Step::OpenApp { .. } | Step::CloseApp { .. } => "app",
        _ => "app",
    }
}

pub(super) fn norm_point_from_space(pt: [u16; 2], [sw, sh]: [u32; 2]) -> [u16; 2] {
    let sw = sw.max(1);
    let sh = sh.max(1);
    let nx = ((u32::from(pt[0]).min(sw.saturating_sub(1)) * 1000 + sw / 2) / sw).min(999) as u16;
    let ny = ((u32::from(pt[1]).min(sh.saturating_sub(1)) * 1000 + sh / 2) / sh).min(999) as u16;
    [nx, ny]
}

pub(super) fn hud_step_meta(step: &Step, space: [u32; 2]) -> HudStepMeta {
    let map = |p: [u16; 2]| norm_point_from_space(p, space);
    match step {
        Step::Click { point, modifiers } => (
            if modifiers.is_empty() {
                tr!("computer.badge_click")
            } else {
                tr!("computer.badge_combo_click")
            },
            Some(map(*point)),
            None,
            None,
            (!modifiers.is_empty()).then(|| modifiers.join("+")),
        ),
        Step::DoubleClick { point } => (
            tr!("computer.badge_double_click"),
            Some(map(*point)),
            None,
            None,
            None,
        ),
        Step::RightClick { point } => (
            tr!("computer.badge_right_click"),
            Some(map(*point)),
            None,
            None,
            None,
        ),
        Step::MiddleClick { point } => (
            tr!("computer.badge_middle_click"),
            Some(map(*point)),
            None,
            None,
            None,
        ),
        Step::Move { point } => (
            tr!("computer.badge_move"),
            Some(map(*point)),
            None,
            None,
            None,
        ),
        Step::Scroll { point, lines, .. } => (
            if *lines >= 0 {
                tr!("computer.badge_scroll_up")
            } else {
                tr!("computer.badge_scroll_down")
            },
            Some(map(*point)),
            None,
            None,
            None,
        ),
        Step::Drag { from, to, .. } => (
            tr!("computer.badge_drag"),
            None,
            Some(map(*from)),
            Some(map(*to)),
            None,
        ),
        Step::Stroke { points, .. } => (
            tr!("computer.badge_stroke"),
            None,
            points.first().copied().map(map),
            points.last().copied().map(map),
            None,
        ),
        Step::Press { keys, .. } => (
            tr!("computer.badge_key"),
            None,
            None,
            None,
            Some(keys.clone()),
        ),
        Step::TrackFollow { point, .. } => (
            tr!("computer.badge_move"),
            Some(map(*point)),
            None,
            None,
            None,
        ),
        Step::TrackHold { point, .. } => (
            tr!("computer.badge_drag"),
            Some(map(*point)),
            None,
            None,
            None,
        ),
        Step::HoldUntil { key, .. } | Step::AudioWatch { key, .. } => (
            tr!("computer.badge_key"),
            None,
            None,
            None,
            Some(key.clone()),
        ),
        Step::WatchTriggers { .. } | Step::WatchLanes { .. } => {
            (tr!("computer.badge_key"), None, None, None, None)
        }
        Step::Type { text } => {
            let short: String = text.chars().take(24).collect();
            let preview = if text.chars().count() > 24 {
                format!("{short}…")
            } else {
                short
            };
            (tr!("computer.badge_type"), None, None, None, Some(preview))
        }
        Step::SetField(_) => (tr!("computer.badge_field"), None, None, None, None),
        Step::NumericFields(_) => (tr!("computer.badge_numbers"), None, None, None, None),
        Step::ExchangePath { .. } => (tr!("computer.badge_path"), None, None, None, None),
        Step::Zoom { .. } | Step::LockRoi { .. } | Step::ClearRoi => {
            (tr!("computer.badge_zoom"), None, None, None, None)
        }
        _ => (tr!("computer.badge_step"), None, None, None, None),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pacing {
    Fast,
    Balanced,
    Deliberate,
}

impl Pacing {
    pub(super) fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "balanced" => Self::Balanced,
            "deliberate" | "slow" => Self::Deliberate,
            _ => Self::Fast,
        }
    }
    pub(super) fn current() -> Self {
        std::env::var("DCC_BUDDY_PACING")
            .ok()
            .map(|v| Self::parse(&v))
            .unwrap_or(Self::Fast)
    }
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balanced => "balanced",
            Self::Deliberate => "deliberate",
        }
    }
    pub(super) fn preview_hold(self, sub_idx: usize) -> Duration {
        match self {
            Self::Fast => Duration::ZERO,
            Self::Balanced => Duration::from_millis(if sub_idx == 0 { 60 } else { 30 }),
            Self::Deliberate => Duration::from_millis(if sub_idx == 0 { 160 } else { 90 }),
        }
    }
}

#[cfg(windows)]
pub(super) const FOREGROUND_POLL_MS: u64 = 15;
pub(super) const WAIT_POLL_MS: [u64; 8] = [90, 110, 140, 200, 300, 450, 700, 1100];

pub(super) async fn wait_target_foreground(
    target_hwnd: u64,
    mode: &watch::Receiver<Mode>,
    max_wait: Duration,
) -> Result<bool> {
    let mut rx = mode.clone();
    #[cfg(windows)]
    {
        let deadline = Instant::now() + max_wait;
        loop {
            running(&rx)?;
            if crate::platform::foreground_hwnd() == Some(target_hwnd) {
                return Ok(true);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(false);
            }
            let step = remaining.min(Duration::from_millis(FOREGROUND_POLL_MS));
            tokio::select! {
                biased;
                _ = rx.changed() => bail!("{}", tr!("computer.stopped")),
                _ = sleep(step) => {}
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = target_hwnd;
        tokio::select! {
            biased;
            _ = rx.changed() => bail!("{}", tr!("computer.stopped")),
            _ = sleep(max_wait.min(Duration::from_millis(140))) => {}
        }
        Ok(false)
    }
}

pub(super) fn action_screen_point(
    step: &Step,
    space: [u32; 2],
    rect: [i32; 4],
) -> Option<[i32; 2]> {
    if rect[2] <= 0 || rect[3] <= 0 {
        return None;
    }
    let pt = match step {
        Step::Click { point, .. }
        | Step::DoubleClick { point }
        | Step::RightClick { point }
        | Step::MiddleClick { point }
        | Step::Move { point }
        | Step::Scroll { point, .. } => *point,
        Step::Drag { from, .. } => *from,
        Step::Stroke { points, .. } => *points.first()?,
        Step::TrackFollow { point, .. } | Step::TrackHold { point, .. } => *point,
        _ => return None,
    };
    let [sw, sh] = [space[0].max(1), space[1].max(1)];
    let cx = i64::from(u32::from(pt[0]).min(sw - 1));
    let cy = i64::from(u32::from(pt[1]).min(sh - 1));
    let x = rect[0] + ((cx * i64::from(rect[2]) + i64::from(sw / 2)) / i64::from(sw)) as i32;
    let y = rect[1] + ((cy * i64::from(rect[3]) + i64::from(sh / 2)) / i64::from(sh)) as i32;
    Some([x, y])
}

pub(super) struct InputWindow<'a>(pub(super) &'a Emit);
impl<'a> InputWindow<'a> {
    /// Demote DCC Buddy's own floating window synchronously before reading a
    /// pre-input frame or dispatching mouse/keyboard input to `target_rect`.
    /// When the top-center execution island does not overlap `action_point`
    /// (and is capture-excluded), skip the post-demote DWM sleep completely.
    pub(super) async fn acquire(
        emit: &'a Emit,
        updates: &Updates,
        target_rect: Option<[i32; 4]>,
        action_point: Option<[i32; 2]>,
        allow_graceful_timeout: bool,
    ) -> Result<Self> {
        let seq = updates.next_yield_seq();
        let guard = Self(emit);
        emit(
            json!({"op":"computer_yield","active":true,"seq":seq,"rect":target_rect,"point":action_point}),
        );
        let did_demote = updates.wait_yield_ack(seq, allow_graceful_timeout).await?;
        #[cfg(windows)]
        if did_demote {
            sleep(Duration::from_millis(16)).await;
        }
        #[cfg(not(windows))]
        let _ = did_demote;
        Ok(guard)
    }
}
impl Drop for InputWindow<'_> {
    fn drop(&mut self) {
        (self.0)(json!({"op":"computer_yield","active":false}));
    }
}

/// Return OS focus to the authorized target window whenever DCC Buddy's own
/// floating HUD (including its WebView2 surface) or Windows Shell/Taskbar holds
/// focus, OR before any physical input has been sent in this turn (`pre_input`).
/// Once physical input has begun, never steals focus away from another real
/// user application.
pub(super) async fn reclaim_self_focus(
    lease: &mut Lease,
    mode: &watch::Receiver<Mode>,
    pre_input: bool,
) -> Result<()> {
    if crate::platform::foreground_hwnd() == Some(lease.target.window_id) {
        return Ok(());
    }
    let reason = if crate::platform::foreground_is_self() {
        Some("self")
    } else if crate::platform::foreground_is_shell() {
        Some("shell")
    } else if pre_input {
        match lease.call("get_window_state", json!({})).await {
            Ok(st)
                if st["state"]["exists"] == true
                    && st["state"]["minimized"] != true
                    && st["state"]["foreground"] != true =>
            {
                Some("pre_input")
            }
            _ => None,
        }
    } else {
        None
    };
    let Some(reason) = reason else {
        return Ok(());
    };
    running(mode)?;
    match lease
        .call("change_window_state", json!({"operation":"activate"}))
        .await
    {
        Ok(res) if res["success"] != false => {
            let _ =
                wait_target_foreground(lease.target.window_id, mode, Duration::from_millis(140))
                    .await?;
            crate::timing::mark("self_focus_returned");
            crate::diag::record("focus.self_returned", json!({"reason": reason}));
        }
        Ok(res) => {
            crate::diag::record(
                "focus.self_return_failed",
                json!({"reason": reason, "success": res["success"], "status": res["status"]}),
            );
        }
        Err(err) => {
            crate::diag::record(
                "focus.self_return_failed",
                json!({"reason": reason, "error": crate::diag::preview(&err.to_string(), 160)}),
            );
        }
    }
    Ok(())
}

pub(super) const HUMAN_CURSOR_TAKEOVER_PX: i32 = 42;
/// Consecutive focus losses the agent may absorb by refocusing and re-observing
/// before handing control back to the user.
pub(super) const MAX_FOCUS_RECOVERIES: u8 = 6;

pub(super) fn focus_recovery_note(input_maybe_sent: bool) -> &'static str {
    if input_maybe_sent {
        "Focus left the target window during input; the last action may or may not have landed. Focus was restored. Re-verify on the new frame before repeating it."
    } else {
        "Focus left the target window before input; nothing was sent. Focus was restored. Inspect the new frame and continue."
    }
}

pub(super) fn takeover_pause_interactive() -> bool {
    if exchange::enabled() {
        return false;
    }
    if std::env::var("DCC_BUDDY_TAKEOVER_PAUSE")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "0" | "false" | "FALSE"))
    {
        return false;
    }
    !timing::enabled()
        || takeover::configured_auto_resume_idle().is_some()
        || std::env::var("DCC_BUDDY_TAKEOVER_PAUSE")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
}

pub(super) fn ensure_cursor_not_taken_over(
    anchor: Option<(i32, i32)>,
    step: usize,
    sub: usize,
) -> Result<()> {
    if cursor_moved_by_user(anchor) {
        timing::mark("human_cursor_takeover");
        crate::diag::record("computer.human_takeover", json!({"step": step, "sub": sub}));
        return Err(cua::HumanTakeover.into());
    }
    Ok(())
}

pub(super) fn stale_view_reason(
    changed_goal: bool,
    same_window: bool,
    same_surface: bool,
    cur_is_post_step: bool,
) -> Option<&'static str> {
    if changed_goal {
        Some("stale_goal")
    } else if !same_window {
        Some("stale_window")
    } else if cur_is_post_step && !same_surface {
        Some("stale_pixels")
    } else {
        None
    }
}

pub(super) fn configured_step_limit(is_exchange: bool) -> usize {
    if is_exchange {
        return 80;
    }
    std::env::var("DCC_BUDDY_MAX_STEPS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(10, 400))
        .unwrap_or(45)
}

pub(super) fn configured_time_limit_secs(is_exchange: bool) -> u64 {
    if is_exchange {
        return 1200;
    }
    std::env::var("DCC_BUDDY_MAX_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|n| n.clamp(60, 1200))
        .unwrap_or(780)
}

pub(super) fn env_live_surface() -> bool {
    std::env::var("DCC_BUDDY_LIVE_SURFACE")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
}

pub(super) fn cursor_moved_by_user(anchor: Option<(i32, i32)>) -> bool {
    if !takeover_pause_interactive() {
        return false;
    }
    let (Some((ax, ay)), Some((bx, by))) = (anchor, crate::platform::cursor_position()) else {
        return false;
    };
    let dx = bx.saturating_sub(ax);
    let dy = by.saturating_sub(ay);
    dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy))
        >= HUMAN_CURSOR_TAKEOVER_PX * HUMAN_CURSOR_TAKEOVER_PX
}

pub(super) fn observe_only_blocks_step(observe_only: bool, step: &Step) -> bool {
    observe_only
        && !matches!(
            step,
            Step::Wait { .. }
                | Step::Done { .. }
                | Step::Ask { .. }
                | Step::Reply { .. }
                | Step::Zoom { .. }
                | Step::LockRoi { .. }
                | Step::ClearRoi
        )
}
