//! Stateful dual-lane visual turn prompt builder, live motion sampling,
//! and speculative lookahead pipeline types.

use super::*;

/// Maximum visual steps executed inside one stateful visual session window
/// before performing a Skydive-style 0 ms rollover to the pre-warmed peer lane
/// with a concise working-note checkpoint. Keeps image history bounded across
/// Codex, Claude Code, Antigravity, and Gemini.
pub(super) const VISUAL_WINDOW_TURN_LIMIT: u32 = 24;

/// Build either the one-time Opening prompt (Turn 1 or fresh rolled-over lane)
/// or an ultra-compact Skydive-style delta prompt (Turns 2..N on the same
/// stateful session lane) without repeating `compact::STEPS` or the full
/// `O(N^2)` history array.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_visual_turn_prompt(
    is_opening: bool,
    step_num: usize,
    app_name: &str,
    goal: &str,
    goal_changed: bool,
    delta_history: &[String],
    rollover_checkpoint: Option<&str>,
    custom_instructions: Option<&str>,
    upload_dims: [u32; 2],
    pid: u32,
    hwnd: u64,
    frame_secs: f64,
    now_secs: f64,
    rtt_secs: Option<f64>,
    elapsed_ms: u128,
    live_surface: bool,
    confirmed_actions: usize,
) -> Result<String> {
    build_visual_turn_prompt_with_jpeg_height(
        is_opening,
        step_num,
        app_name,
        goal,
        goal_changed,
        delta_history,
        rollover_checkpoint,
        custom_instructions,
        upload_dims,
        upload_dims[1],
        pid,
        hwnd,
        frame_secs,
        now_secs,
        rtt_secs,
        elapsed_ms,
        live_surface,
        confirmed_actions,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_visual_turn_prompt_with_jpeg_height(
    is_opening: bool,
    step_num: usize,
    app_name: &str,
    goal: &str,
    goal_changed: bool,
    delta_history: &[String],
    rollover_checkpoint: Option<&str>,
    custom_instructions: Option<&str>,
    upload_dims: [u32; 2],
    attached_jpeg_h: u32,
    pid: u32,
    hwnd: u64,
    frame_secs: f64,
    now_secs: f64,
    rtt_secs: Option<f64>,
    elapsed_ms: u128,
    live_surface: bool,
    confirmed_actions: usize,
) -> Result<String> {
    let surface = if live_surface { "live" } else { "static" };
    let max_x = upload_dims[0].saturating_sub(1);
    let max_y = upload_dims[1].saturating_sub(1);
    let jpeg_h = attached_jpeg_h.max(upload_dims[1]);
    let img_desc = if jpeg_h > upload_dims[1] {
        format!(
            "{}x{} px (top live interactive window is x:0..{max_x}, y:0..{max_y}; bottom read-only filmstrip is y:{}..{} — output EXACT image pixels strictly inside x:0..{max_x}, y:0..{max_y})",
            upload_dims[0],
            jpeg_h,
            upload_dims[1],
            jpeg_h.saturating_sub(1),
        )
    } else if is_opening {
        format!(
            "{}x{} px (output EXACT image pixels x:0..{max_x}, y:0..{max_y})",
            upload_dims[0], upload_dims[1],
        )
    } else {
        format!(
            "{}x{} px (x:0..{max_x}, y:0..{max_y})",
            upload_dims[0], upload_dims[1],
        )
    };
    let rtt_part = rtt_secs
        .map(|r| format!(", rtt={r:.2}s"))
        .unwrap_or_default();
    if is_opening {
        let mut out = String::with_capacity(2400);
        out.push_str(compact::STEPS);
        if let Some(custom) = custom_instructions
            && !custom.trim().is_empty()
        {
            out.push('\n');
            out.push_str(custom.trim());
        }
        out.push_str(&format!(
            "\nTurn {step_num}. Application: {}. Complete user goal: {}.",
            serde_json::to_string(app_name)?,
            serde_json::to_string(goal)?,
        ));
        if let Some(cp) = rollover_checkpoint {
            out.push_str(&format!("\nCheckpoint: {cp}"));
        }
        if !delta_history.is_empty() {
            out.push_str(&format!(
                "\nPrior: {}",
                serde_json::to_string(delta_history)?
            ));
        }
        out.push_str(&format!(
            "\nImage: {img_desc}. Telemetry: provider=dcc-cua runtime={} pid={pid} hwnd={hwnd}, frame_t={frame_secs:.2}s, now_t={now_secs:.2}s{rtt_part}, elapsed_ms={elapsed_ms}, surface={surface}, confirmed_actions={confirmed_actions}",
            cua::VERSION,
        ));
        Ok(out)
    } else {
        // Skydive-style compact TurnPrompt (~55-95 tokens): includes exact
        // Frame time, Monotonic time, and measured Round-trip time (`rtt_s`)
        // alongside the active dcc-cua binding line so the model can compensate
        // for latency and never asks to re-verify runtime/PID/HWND.
        let mut out = format!(
            "Turn {step_num}. Image: {img_desc}. Binding: provider=dcc-cua runtime={} pid={pid} hwnd={hwnd}. frame_t={frame_secs:.2}s, now_t={now_secs:.2}s{rtt_part}, surface={surface}, confirmed={confirmed_actions}.",
            cua::VERSION,
        );
        if goal_changed {
            out.push_str(&format!("\nUpdated goal: {}", serde_json::to_string(goal)?));
        }
        if !delta_history.is_empty() {
            out.push_str(&format!(
                "\nLast: {}",
                serde_json::to_string(delta_history)?
            ));
        }
        Ok(out)
    }
}

/// In-flight speculative lookahead VLM call running on the opposite visual lane
/// while the native executor performs the current action/burst. Dropping it
/// aborts the background future immediately (`< 0.1 ms` preemption).
pub(super) struct PendingSpeculation {
    pub(super) goal: String,
    pub(super) base_frame: Frame,
    pub(super) lane: usize,
    pub(super) handle: Option<tokio::task::JoinHandle<Result<String>>>,
}

impl PendingSpeculation {
    pub(super) fn new(
        goal: String,
        base_frame: Frame,
        lane: usize,
        handle: tokio::task::JoinHandle<Result<String>>,
    ) -> Self {
        Self {
            goal,
            base_frame,
            lane,
            handle: Some(handle),
        }
    }

    pub(super) fn into_parts(
        mut self,
    ) -> (
        String,
        Frame,
        usize,
        tokio::task::JoinHandle<Result<String>>,
    ) {
        let handle = self.handle.take().expect("speculative handle present");
        (
            std::mem::take(&mut self.goal),
            self.base_frame.clone(),
            self.lane,
            handle,
        )
    }
}

impl Drop for PendingSpeculation {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

/// Capture a short follow-up native WGC frame (`~90 ms` later) to measure pure
/// autonomous scene motion `(vx, vy)` without contamination from our own strokes.
pub(super) async fn sample_live_motion(
    lease: &mut Lease,
    base: &Frame,
    mode: &watch::Receiver<Mode>,
    probe_ms: u64,
) -> (Frame, motion::MotionTelemetry) {
    let grid_a = base.luma_grid();
    let t0 = Instant::now();
    // Clone the watch receiver so a Stop fired during this 55 ms probe is
    // never marked as seen on the caller's main receiver.
    let mut stop_rx = mode.clone();
    tokio::select! {
        biased;
        _ = stop_rx.changed() => return (base.clone(), motion::MotionTelemetry::default()),
        _ = sleep(Duration::from_millis(probe_ms)) => {}
    }
    let Ok(next) = Frame::read(lease).await else {
        return (base.clone(), motion::MotionTelemetry::default());
    };
    if !base.same_window(&next) {
        return (next, motion::MotionTelemetry::default());
    }
    let dt_ms = t0.elapsed().as_millis().max(40) as u64;
    let grid_b = next.luma_grid();
    let telemetry = motion::estimate(&grid_a, &grid_b, dt_ms);
    (next, telemetry)
}

pub(super) fn should_launch_speculation(burst_steps: &[input::Next]) -> bool {
    burst_steps.len() >= 2
        || burst_steps
            .iter()
            .any(|item| matches!(item.step, Step::Stroke { .. } | Step::Drag { .. }))
}

pub(super) fn speculative_plan_is_actionable(plan: &[input::Next]) -> bool {
    !plan.is_empty()
        && plan.iter().all(|item| {
            item.routine()
                && matches!(
                    item.step,
                    Step::Click { .. }
                        | Step::DoubleClick { .. }
                        | Step::RightClick { .. }
                        | Step::MiddleClick { .. }
                        | Step::Move { .. }
                        | Step::Drag { .. }
                        | Step::Stroke { .. }
                        | Step::Scroll { .. }
                        | Step::Press { .. }
                        | Step::Type { .. }
                )
        })
}
