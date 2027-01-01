//! An observed, single-window desktop turn. App-specific skills, shell commands
//! and generated macros never cross this boundary. A launch is one observation,
//! not evidence that the rest of a user's goal was completed.
pub(crate) mod compact;
pub(crate) mod exchange;
mod field;
mod focus;
mod form;
pub(crate) mod frame;
mod input;
mod menu;
pub(crate) mod motion;
mod numbers;
mod preview;
pub(crate) mod reflex;
pub(crate) mod safety;
pub(crate) mod takeover;
use crate::{
    Emit,
    cua::{self, Lease, Scope, Target},
    decision::{self, Goal, Routing},
    live_call::Conversation,
    timing,
    voice::Mode,
};
use anyhow::{Context, Result, bail, ensure};
use frame::Frame;
use input::Step;
pub use preview::Preview;
use serde::Deserialize;
use serde_json::json;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{Notify, watch},
    time::sleep,
};

mod prompt;
mod routing;
mod select;
mod updates;

pub use routing::{
    CALL_SETUP, Interjection, accepts_update, acknowledged, interjection, spoken_edit,
};
pub use updates::{Outcome, Updates};
use {prompt::*, routing::*, updates::*};

struct Turn<'a> {
    pub(super) agent: &'a Conversation,
    pub(super) emit: &'a Emit,
    pub(super) mode: &'a mut watch::Receiver<Mode>,
    pub(super) updates: Updates,
    pub(super) audio: bool,
    pub(super) opening_wave: Option<String>,
    pub(super) input_attempted: bool,
    /// Consecutive automatic focus recoveries; reset after a confirmed input.
    pub(super) focus_recoveries: u8,
    pub(super) observe_only: bool,
    pub(super) goal: String,
    pub(super) exchange: Option<exchange::Stage>,
    /// Parent windows pushed when automatically following a same-app child dialog
    /// (e.g. WeChat `设置`, Blender `Preferences`, or an owned OS file picker), so
    /// closing the sub-window seamlessly returns the lease to the parent window.
    pub(super) parent_targets: Vec<Target>,
}

/// Settling delay inserted between consecutive steps inside a single-line burst
/// so Qt / Duilib / Chromium search inputs mount before `TypeText` fires, and
/// asynchronous IM contact / browser autocomplete lists populate before `Enter`.
fn burst_inter_step_settle(prev: Option<&Step>, curr: &Step) -> Duration {
    let Some(prev_step) = prev else {
        return Duration::ZERO;
    };
    if matches!(curr, Step::Type { .. } | Step::TypeElement { .. }) {
        // Keyboard shortcuts that open a Command Palette / Settings / Find bar
        // (e.g. `Ctrl+Shift+P`, `Ctrl+,`, `Ctrl+H`, `Ctrl+L`, `F1`) need a bit
        // more time for Electron/Chromium inputs to mount & take focus so text
        // never leaks into the underlying editor buffer.
        if let Step::Press { keys, .. } = prev_step {
            let kl = keys.to_ascii_lowercase();
            let opens_palette_or_bar =
                kl.contains('+') || matches!(kl.as_str(), "f1" | "f3" | "f6");
            return Duration::from_millis(if opens_palette_or_bar { 240 } else { 90 });
        }
        if matches!(
            prev_step,
            Step::Click { .. } | Step::ClickElement { .. } | Step::DoubleClick { .. }
        ) {
            return Duration::from_millis(90);
        }
    }
    let prev_typed = matches!(prev_step, Step::Type { .. } | Step::TypeElement { .. });
    if prev_typed
        && let Step::Press { keys, .. } = curr
        && matches!(
            keys.trim().to_ascii_lowercase().as_str(),
            "enter" | "return" | "ctrl+enter" | "control+enter"
        )
    {
        return Duration::from_millis(220);
    }
    Duration::ZERO
}

impl Turn<'_> {
    /// Rebind `lease` in-place to `new_target` and notify the UI of the updated target bounds.
    async fn rebind_lease_to_target(&self, lease: &mut Lease, new_target: Target) -> Result<bool> {
        let _ = cua::activate(&new_target).await;
        let Ok(mut new_lease) = Lease::start(new_target, Scope::Computer).await else {
            return Ok(false);
        };
        let _ = new_lease.start_feed().await;
        let _ = lease.stop().await;
        *lease = new_lease;
        (self.emit)(json!({
            "op": "computer_bound",
            "pid": lease.target.pid,
            "window": lease.target.window_id,
            "app": lease.target.app_name,
            "bounds": lease.target.bounds,
        }));
        Ok(true)
    }

    /// Follow newly opened same-app sub-windows / modal settings dialogs / owned
    /// file pickers (e.g. WeChat `设置`, Qidian settings, Blender `Preferences`),
    /// and automatically pop back to the parent window when the sub-window closes.
    async fn try_follow_related_window(
        &mut self,
        lease: &mut Lease,
        history: &mut compact::HistoryLog,
    ) -> Result<bool> {
        if self.exchange.is_some() {
            return Ok(false);
        }
        running(self.mode)?;
        // 1. If we are currently inside a sub-window and it closed/minimized,
        // return cleanly to the most recent live parent window.
        if !self.parent_targets.is_empty() {
            let still_open = lease
                .call("get_window_state", json!({}))
                .await
                .ok()
                .is_some_and(|st| {
                    st["state"]["exists"] == true && st["state"]["minimized"] != true
                });
            if !still_open {
                while let Some(parent) = self.parent_targets.pop() {
                    if self.rebind_lease_to_target(lease, parent).await? {
                        crate::diag::record(
                            "window.subwindow_returned_parent",
                            json!({
                                "app": lease.target.app_name,
                                "hwnd": lease.target.window_id,
                                "title": crate::diag::preview(&lease.target.title, 64),
                            }),
                        );
                        history.push(format!(
                            "Sub-window closed; returned active view to parent window \"{}\" ({}).",
                            lease.target.title, lease.target.app_name
                        ));
                        return Ok(true);
                    }
                }
            }
        }
        // 2. Once interaction has begun, follow any newly foregrounded related
        // sub-window (or ancestor window if focus returned to the parent).
        if !self.input_attempted {
            return Ok(false);
        }
        let Some(fg_target) =
            cua::foreground_related_window(&lease.target, &self.parent_targets).await
        else {
            return Ok(false);
        };
        let prev_target = lease.target.clone();
        let next_title = fg_target.title.clone();
        let returning_idx = self
            .parent_targets
            .iter()
            .position(|p| p.window_id == fg_target.window_id);
        if !self.rebind_lease_to_target(lease, fg_target).await? {
            return Ok(false);
        }
        if let Some(idx) = returning_idx {
            self.parent_targets.truncate(idx);
            history.push(format!(
                "Returned active view to window \"{}\" ({}).",
                lease.target.title, lease.target.app_name
            ));
        } else {
            if self.parent_targets.len() >= 6 {
                self.parent_targets.remove(0);
            }
            self.parent_targets.push(prev_target);
            history.push(format!(
                "Switched active view to sub-window \"{}\" ({}). Inspect and operate inside this window; close it when finished to return.",
                next_title, lease.target.app_name
            ));
        }
        crate::diag::record(
            "window.subwindow_followed",
            json!({
                "app": lease.target.app_name,
                "hwnd": lease.target.window_id,
                "title": crate::diag::preview(&lease.target.title, 64),
                "depth": self.parent_targets.len(),
            }),
        );
        self.focus_recoveries = 0;
        Ok(true)
    }

    /// Absorb a transient focus loss (another window popped up, a notification
    /// stole focus) by first checking if the authorized app itself opened a
    /// child/settings/dialog window, and otherwise reactivating the authorized
    /// window and letting the model re-decide from a fresh frame.
    async fn recover_focus(
        &mut self,
        lease: &mut Lease,
        err: &anyhow::Error,
        history: &mut compact::HistoryLog,
    ) -> Result<bool> {
        let Some(left) = err.downcast_ref::<cua::FocusLeft>() else {
            return Ok(false);
        };
        if self.try_follow_related_window(lease, history).await? {
            return Ok(true);
        }
        if self.focus_recoveries >= MAX_FOCUS_RECOVERIES {
            return Ok(false);
        }
        running(self.mode)?;
        self.focus_recoveries += 1;
        let maybe_sent = left.input_maybe_sent;
        let _ = lease
            .call("change_window_state", json!({"operation":"activate"}))
            .await;
        let _ = wait_target_foreground(
            lease.target.window_id,
            self.mode,
            Duration::from_millis(180),
        )
        .await?;
        timing::mark("focus_recovered");
        crate::diag::record(
            "focus.recovered",
            json!({"attempt": self.focus_recoveries, "input_maybe_sent": maybe_sent}),
        );
        status(self.emit, &tr!("computer.focus_recovered"));
        history.push(focus_recovery_note(maybe_sent).to_owned());
        Ok(true)
    }

    /// Gracefully pause when the human manually moves the mouse or hits Esc,
    /// hide the DCC Buddy companion cursor so the human's OS cursor owns the
    /// screen, wait for Resume/Stop via UI/Tab/voice, and re-sync on resume
    /// while preserving all manual edits.
    async fn handle_human_takeover(
        &mut self,
        lease: &mut Lease,
        history: &mut compact::HistoryLog,
        guidekit_overlay: Option<&crate::guide_overlay::GuideOverlay>,
        rect: [i32; 4],
        step_purpose: &str,
    ) -> Result<()> {
        if let Some(ov) = guidekit_overlay {
            ov.show_paused(rect, &tr!("computer.human_takeover_paused_hint"));
        }
        (self.emit)(json!({
            "op": "computer_hud",
            "phase": "error",
            "badge": tr!("ui.overlay.paused_badge"),
            "note": tr!("computer.human_takeover_paused_hint"),
            "rect": rect,
            "guidekit": guidekit_overlay.is_some(),
        }));
        match self
            .updates
            .request_takeover(
                self.mode,
                self.emit,
                &lease.target.app_name,
                step_purpose,
                takeover_pause_interactive(),
            )
            .await?
        {
            takeover::TakeoverDecision::Stop => {
                bail!("{}", tr!("computer.human_takeover"));
            }
            takeover::TakeoverDecision::Resume(followup) => {
                lease.reset_human_interrupt();
                let _ = lease
                    .call("change_window_state", json!({"operation":"activate"}))
                    .await;
                let _ = wait_target_foreground(
                    lease.target.window_id,
                    self.mode,
                    Duration::from_millis(240),
                )
                .await?;
                if let Some(extra) = followup
                    && !extra.is_empty()
                {
                    if !self.goal.contains(&extra) {
                        self.goal = tr!(
                            "computer.human_takeover_followup",
                            goal = self.goal,
                            extra = extra
                        );
                    }
                    history.push(format!(
                        "User took over manually (paused), possibly edited the window, and resumed with additional instruction: {extra}. Inspect the FRESH screenshot carefully, preserve manual user edits, and follow the updated goal."
                    ));
                } else {
                    history.push(
                        "User took over the mouse manually (paused), possibly made manual edits, and then resumed automation. Inspect the FRESH screenshot carefully, preserve all manual user edits, and continue from the current state."
                            .to_owned(),
                    );
                }
                if let Some(ov) = guidekit_overlay {
                    ov.show_thinking(rect, &self.goal);
                }
                status(self.emit, &tr!("computer.human_takeover_resumed"));
                Ok(())
            }
        }
    }
}

impl Turn<'_> {
    async fn work(
        &mut self,
        lease: &mut Lease,
        actions: &mut usize,
        prepared: bool,
    ) -> Result<(String, bool)> {
        running(self.mode)?;
        // Visual execution opens its own dedicated visual_session lane with a
        // one-time Opening; never stall 1.5-4s waiting on a CALL_SETUP fake
        // handshake in the separate call session (works across Codex, Claude,
        // Antigravity, and Gemini).
        let state = lease.call("get_window_state", json!({})).await?;
        ensure!(
            state["state"]["exists"] == true,
            "{}",
            tr!("computer.focus_window_minimized")
        );
        if state["state"]["minimized"] == true || state["state"]["foreground"] != true {
            ensure!(
                !cfg!(target_os = "linux"),
                "{}",
                tr!("computer.focus_x11_activate_hint")
            );
            // Heavy DCC hosts (Blender 5.2 / Maya 2026) often create their main
            // HWND ~1s before their Win32 UI message queue answers the bounded
            // activation probe. Retry up to 3 times instead of aborting startup.
            let mut last_activate_err = None;
            for attempt in 0..3 {
                running(self.mode)?;
                match lease
                    .call("change_window_state", json!({"operation":"activate"}))
                    .await
                {
                    Ok(_) => {
                        last_activate_err = None;
                        break;
                    }
                    Err(err) => {
                        let msg = format!("{err:#}").to_ascii_lowercase();
                        let transient = msg.contains("responsiveness probe")
                            || msg.contains("did not answer")
                            || msg.contains("timed out");
                        last_activate_err = Some(err);
                        if !transient || attempt == 2 {
                            break;
                        }
                        crate::diag::record(
                            "window.activate_retry",
                            json!({"attempt": attempt + 1, "app": lease.target.app_name}),
                        );
                        tokio::select! {
                            _ = self.mode.changed() => bail!("{}", tr!("computer.stopped")),
                            _ = sleep(Duration::from_millis(550)) => {}
                        }
                    }
                }
            }
            if let Some(err) = last_activate_err {
                return Err(err);
            }
            let _ = wait_target_foreground(
                lease.target.window_id,
                self.mode,
                Duration::from_millis(320),
            )
            .await?;
        }
        if crate::duplex::is_pure_launch_goal(&self.goal, &lease.target.app_name) {
            return Ok((
                tr!("computer.app_opened_ready", app = lease.target.app_name),
                true,
            ));
        }
        running(self.mode)?;
        if !prepared {
            lease.start_feed().await?;
        }
        let mut history = compact::HistoryLog::new(18, 10);
        if prepared && self.exchange.is_some() {
            history.push("The user authorized a fresh inspection after a focus change. The last command may have taken effect partially. Re-count existing objects and inspect their values first. Do not replay earlier steps or recreate existing objects.".into());
        }
        let started = Instant::now();
        let mut previous: Option<Frame> = None;
        let mut after_input: Option<Frame> = None;
        let mut filmstrip_ring = frame::FilmstripRing::new(started);
        // Passive process-loopback audio (`VAD\Process_Loopback` excluding our
        // own PID, matching Skydive `0x14061eb20`) runs without any hardcoded
        // website/app allowlist and injects 0 prompt tokens while the desktop is silent.
        let loopback_disabled = std::env::var("DCC_BUDDY_LOOPBACK_AUDIO")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "0" | "false" | "FALSE" | "off" | "OFF"));
        let app_audio = if self.exchange.is_none() && !loopback_disabled {
            crate::loopback_audio::AppAudioListener::start(self.updates.tts_speaking(), started)
        } else {
            None
        };
        // Non-blocking refresh of live DCC-MCP instances (e.g. Maya / Blender).
        let live_dcc_instances = crate::dcc_ecosystem::refresh_if_stale().await;
        let mut cached_jpeg: Option<(
            frame::JpegProfile,
            Option<frame::PointerMarker>,
            String,
            [u32; 2],
        )> = None;
        let mut active_roi: Option<frame::RoiCrop> = None;
        let mut locked_roi: Option<frame::RoiCrop> = None;
        let mut last_pointer: Option<frame::PointerMarker> = None;
        let mut live_surface = env_live_surface();
        let mut active_lane: usize = 0;
        let mut lane_opened = [false; 2];
        let mut lane_turns = [0u32; 2];
        let mut lane_history_cursor = [0usize; 2];
        let mut lane_sent_goal = [String::new(), String::new()];
        let mut lane_dcc_sig = [String::new(), String::new()];
        let mut latest_working_note: Option<String> = None;
        let custom_instructions_block = crate::duplex::format_custom_instructions_block();
        let can_rollover_lanes = self.exchange.is_none()
            && !self.audio
            && self.agent.host.desktop.is_none()
            && std::env::var_os("DCC_BUDDY_SESSION").is_none()
            && !crate::helium::selected(&self.agent.choice);
        let mut pending_spec: Option<PendingSpeculation> = None;
        let dual_lane_speculation = self.exchange.is_none()
            && !self.audio
            && !self.observe_only
            && self.agent.host.desktop.is_none()
            && std::env::var_os("DCC_BUDDY_SESSION").is_none()
            && !crate::helium::selected(&self.agent.choice)
            && std::env::var("DCC_BUDDY_SPECULATIVE_PIPELINE")
                .ok()
                .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "on" | "ON"));
        let mut consecutive_waits = 0u8;
        let mut last_step_was_wait = false;
        let mut last_step_was_reflex = false;
        let mut ewma_rtt_ms: Option<f64> = None;
        let mut parse_retries = 0u8;
        let mut binding_ask_retries = 0u8;
        let mut overlay_verify_retries = 0u8;
        let mut changed = false;
        let mut unchanged = 0;
        let mut consecutive_replies = 0u8;
        let mut prev_was_reply = false;
        let mut last_action: Option<serde_json::Value> = None;
        let mut hud_started = false;
        let mut consecutive_empty_uia = 0u8;
        #[cfg(windows)]
        let mut last_action_session_ms: u64 = 0;
        let mut last_speech_onset_seq: u64 =
            app_audio.as_ref().map_or(0, |a| a.speech_onset_count());
        let limit = configured_step_limit(self.exchange.is_some());
        let time_limit_secs = configured_time_limit_secs(self.exchange.is_some());
        for i in 1..=limit {
            running(self.mode)?;
            ensure!(
                started.elapsed() < Duration::from_secs(time_limit_secs),
                "{}",
                tr!("computer.limit_time")
            );
            self.updates.merge(&mut self.goal);
            ensure!(self.goal.len() <= 8192, "{}", tr!("computer.goal_too_long"));
            if let Some(stage) = self.exchange.as_mut()
                && stage
                    .follow(
                        lease,
                        self.mode,
                        self.emit,
                        *actions == 0 && !self.input_attempted,
                    )
                    .await?
            {
                after_input = None;
                previous = None;
                cached_jpeg = None;
                last_pointer = None;
                changed = true;
                unchanged = 0;
                consecutive_replies = 0;
                prev_was_reply = false;
                last_action = None;
                history.push("Switched to the exact, authorized application window or its file dialog. Reinspect.".to_owned());
            } else if self.exchange.is_none()
                && self.try_follow_related_window(lease, &mut history).await?
            {
                pending_spec = None;
                after_input = None;
                previous = None;
                cached_jpeg = None;
                active_roi = None;
                locked_roi = None;
                last_pointer = None;
                changed = true;
                unchanged = 0;
                consecutive_replies = 0;
                prev_was_reply = false;
                last_action = None;
            }
            let mut frame = {
                let _clear = if self.exchange.is_some() || (after_input.is_none() && hud_started) {
                    Some(
                        InputWindow::acquire(
                            self.emit,
                            &self.updates,
                            None,
                            None,
                            lease.guide_overlay().is_some(),
                        )
                        .await?,
                    )
                } else {
                    None
                };
                if after_input.is_none() {
                    reclaim_self_focus(lease, self.mode, true).await?;
                }
                if *actions == 0 && !self.input_attempted {
                    // Discard any incidental pointer motion latched while the
                    // target app was opening or settling before step 1 begins.
                    lease.reset_human_interrupt();
                }
                let observed = match after_input.take() {
                    Some(frame) => Ok(frame),
                    None if self.exchange.is_some() => {
                        Frame::settled(lease, previous.as_ref()).await
                    }
                    None if locked_roi.is_some() && active_roi.is_none() => {
                        Frame::settled_fast(lease, previous.as_ref()).await
                    }
                    None => Frame::read(lease).await,
                };
                match observed {
                    Ok(frame) => frame,
                    Err(e) if e.is::<cua::HumanTakeover>() => {
                        pending_spec = None;
                        let pause_rect = previous
                            .as_ref()
                            .map(|f| f.rect)
                            .unwrap_or([0, 0, 1280, 720]);
                        let pause_overlay = lease.guide_overlay();
                        self.handle_human_takeover(
                            lease,
                            &mut history,
                            pause_overlay.as_ref(),
                            pause_rect,
                            "",
                        )
                        .await?;
                        previous = None;
                        last_action = None;
                        last_pointer = None;
                        continue;
                    }
                    Err(e) if self.recover_focus(lease, &e, &mut history).await? => {
                        pending_spec = None;
                        previous = None;
                        last_action = None;
                        last_pointer = None;
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            };
            // Guard against freshly opened Chromium/Electron/DCC GPU viewports
            // that briefly present a uniform solid black/gray client area while
            // initializing shaders or un-occluding their compositor surface.
            if frame.is_uniform_blank() {
                for blank_retry in 1..=6 {
                    timing::mark("blank_frame_retry");
                    crate::diag::record(
                        "computer.blank_frame_retry",
                        json!({"step": i, "retry": blank_retry}),
                    );
                    tokio::select! {
                        biased;
                        _ = self.mode.changed() => bail!("{}", tr!("computer.stopped")),
                        _ = sleep(Duration::from_millis(350)) => {}
                    }
                    if let Ok(fresh) = Frame::read(lease).await {
                        frame = fresh;
                        if !frame.is_uniform_blank() {
                            break;
                        }
                    }
                }
            }
            let frame_captured_at = Instant::now();
            let frame_audio_ms = started.elapsed().as_millis() as u64;
            let frame_secs = frame_audio_ms as f64 / 1000.0;
            // Continuous motion probe (~55 ms passive WGC pair): detects live animated
            // surfaces right on Turn 1 (or right after clicking Start/Play) and computes
            // signed actor velocity (vx, vy) + future lead coordinates. Skip right after
            // a reflex step or when fresh desktop audio is already waiting for urgent action.
            let scene_shifted_significantly = previous
                .as_ref()
                .is_some_and(|old| old.change_ratio(&frame) >= 0.14);
            let audio_urgent = app_audio.as_ref().is_some_and(|a| a.has_new_speech());
            let mut motion_telemetry = motion::MotionTelemetry::default();
            if self.exchange.is_none()
                && lease.is_native()
                && !prev_was_reply
                && !last_step_was_reflex
                && !audio_urgent
                && pending_spec.is_none()
                && (live_surface || i == 1 || scene_shifted_significantly)
            {
                let (probed, telemetry) = sample_live_motion(lease, &frame, self.mode, 55).await;
                frame = probed;
                if !live_surface && telemetry.is_live_motion {
                    live_surface = true;
                    timing::mark("live_surface_detected");
                    crate::diag::record(
                        "computer.live_surface_detected",
                        json!({
                            "step": i,
                            "source": "motion_probe",
                            "coherent_ratio": telemetry.coherent_change_ratio,
                            "actors": telemetry.actors.len(),
                        }),
                    );
                }
                motion_telemetry = telemetry;
            }
            last_step_was_reflex = false;
            let guidekit_overlay = lease.guide_overlay();
            let has_guidekit = guidekit_overlay.is_some();
            if let Some(ref ov) = guidekit_overlay {
                ov.show_thinking(frame.rect, &self.goal);
            }
            if !hud_started {
                hud_started = true;
                (self.emit)(json!({
                    "op": "computer_hud",
                    "reset": true,
                    "phase": "thinking",
                    "app": lease.target.app_name,
                    "goal": self.goal,
                    "rect": frame.rect,
                    "guidekit": has_guidekit,
                }));
            } else {
                (self.emit)(json!({
                    "op": "computer_hud",
                    "phase": "thinking",
                    "goal": self.goal,
                    "rect": frame.rect,
                    "guidekit": has_guidekit,
                }));
            }
            let mut reuse_cached_jpeg = false;
            let mut prev_for_delta: Option<Frame> = None;
            let was_reply = std::mem::take(&mut prev_was_reply);
            if let Some(old) = previous.take() {
                let diff = old.changed(&frame);
                let heard_new_audio = app_audio.as_ref().is_some_and(|a| a.has_new_speech());
                changed |= diff;
                if !diff && !heard_new_audio {
                    reuse_cached_jpeg = old.same_window(&frame);
                    if !was_reply {
                        unchanged += 1;
                    }
                } else {
                    unchanged = 0;
                    if diff {
                        cached_jpeg = None;
                        prev_for_delta = Some(old);
                    }
                }
                if !was_reply {
                    ensure!(unchanged < 7, "{}", tr!("computer.no_change_too_many"));
                    history.push(
                        if diff {
                            "The window changed."
                        } else if heard_new_audio {
                            "New live desktop audio arrived; re-check APP_AUDIO_TRANSCRIPT."
                        } else if unchanged >= 2 {
                            "No measurable change yet (control may be locked while voice/animation plays). Wait 1200ms or interact with another enabled control instead of repeating the same click."
                        } else {
                            "No measurable change. Reassess, do not repeat."
                        }
                        .to_owned(),
                    );
                }
            } else {
                cached_jpeg = None;
            }
            let effective_roi = active_roi.or(locked_roi);
            let profile = if locked_roi.is_some() && active_roi.is_none() {
                frame::JpegProfile::FastRoi
            } else if live_surface && effective_roi.is_none() {
                frame::JpegProfile::LiveFast
            } else {
                frame::JpegProfile::current()
            };
            (self.emit)(json!({
                "op": "island_mode",
                "roi": effective_roi.is_some(),
                "burst": false,
                "coach": self.observe_only,
            }));

            // Check whether an overlapped speculative lookahead call from the
            // previous execution burst is already ready (or nearly ready) and
            // passes our < 2 ms preemption fence (no scene cut, no user input).
            let mut speculative_plan: Option<Vec<input::Next>> = None;
            if let Some(spec) = pending_spec.take() {
                let pre_fence_ok = !self.updates.has_pending()
                    && !lease.human_interrupted()
                    && effective_roi.is_none()
                    && spec.goal == self.goal
                    && spec.base_frame.same_window(&frame)
                    && spec.base_frame.change_ratio(&frame) < 0.16
                    && !motion_telemetry.is_scene_cut;
                if !pre_fence_ok {
                    timing::mark("speculative_preempted");
                    crate::diag::record(
                        "computer.speculative_preempted",
                        json!({"step": i, "stage": "pre_await"}),
                    );
                    drop(spec);
                } else {
                    let (spec_goal, spec_base, spec_lane, mut handle) = spec.into_parts();
                    let awaited = tokio::select! {
                        biased;
                        _ = self.mode.changed() => {
                            handle.abort();
                            bail!("{}", tr!("computer.stopped"))
                        }
                        res = &mut handle => res,
                    };
                    if let Ok(Ok(spec_reply)) = awaited
                        && let Ok(parsed) = compact::parse_plan(&spec_reply)
                        && speculative_plan_is_actionable(&parsed)
                    {
                        // Post-await fresh WGC fence (< 3 ms) to confirm no modal/game-over popped up.
                        let fresh_now = Frame::read(lease).await.unwrap_or_else(|_| frame.clone());
                        let post_fence_ok = !self.updates.has_pending()
                            && spec_goal == self.goal
                            && !lease.human_interrupted()
                            && spec_base.same_window(&fresh_now)
                            && spec_base.change_ratio(&fresh_now) < 0.18;
                        if post_fence_ok {
                            frame = fresh_now;
                            active_lane = spec_lane;
                            lane_opened[spec_lane] = true;
                            lane_turns[spec_lane] += 1;
                            lane_history_cursor[spec_lane] = history.cursor();
                            lane_sent_goal[spec_lane] = self.goal.clone();
                            timing::mark("speculative_hit");
                            crate::diag::record(
                                "computer.speculative_hit",
                                json!({"step": i, "lane": spec_lane, "burst_len": parsed.len()}),
                            );
                            speculative_plan = Some(parsed);
                        } else {
                            timing::mark("speculative_preempted");
                            crate::diag::record(
                                "computer.speculative_preempted",
                                json!({"step": i, "stage": "post_await"}),
                            );
                        }
                    } else {
                        timing::mark("speculative_discarded");
                    }
                }
            }

            let motion_actors = motion_telemetry.actors.clone();
            let want_filmstrip = effective_roi.is_none()
                && (last_step_was_wait || (i <= 2 && filmstrip_ring.has_pinned()));
            let filmstrip_frames = if want_filmstrip {
                let slots = if filmstrip_ring.has_pinned() {
                    6
                } else if live_surface {
                    3
                } else if last_step_was_wait {
                    5
                } else {
                    3
                };
                filmstrip_ring.take_for_upload_bounded(&frame, slots, !last_step_was_wait)
            } else {
                // Keep speech-pinned keyframes intact, but never bloat regular
                // interactive click/stroke turns with stale repeated thumbnails.
                if effective_roi.is_some() {
                    filmstrip_ring.clear();
                } else {
                    let _ = filmstrip_ring.take_for_upload_bounded(&frame, 1, true);
                }
                Vec::new()
            };
            last_step_was_wait = false;
            let filmstrip_ages: Vec<String> = filmstrip_frames
                .iter()
                .map(|(_, session_ms, age_ms)| {
                    format!(
                        "t={:.1}s (-{:.1}s)",
                        (*session_ms as f64 / 1000.0).min(999.9),
                        (*age_ms as f64 / 1000.0).min(99.9)
                    )
                })
                .collect();
            let jpeg_task = if let Some(roi) = effective_roi {
                let h = frame.spawn_roi_jpeg_with_marker(roi, profile, last_pointer.clone());
                Some(tokio::spawn(async move {
                    let (s, d) = h.await??;
                    Ok((s, d, d[1]))
                }))
            } else if reuse_cached_jpeg
                && motion_actors.is_empty()
                && filmstrip_frames.is_empty()
                && cached_jpeg
                    .as_ref()
                    .is_some_and(|(cached_profile, cached_ptr, _, _)| {
                        *cached_profile == profile && *cached_ptr == last_pointer
                    })
            {
                timing::mark("frame_jpeg_cache_hit");
                None
            } else {
                // Start off-thread JPEG encoding immediately so exact uploaded pixel
                // dimensions (`upload_dims` + `attached_jpeg_h`) align 1:1 with the image.
                if !filmstrip_frames.is_empty() {
                    timing::mark("filmstrip_attached");
                    crate::diag::record(
                        "computer.filmstrip_attached",
                        json!({"step": i, "frames": filmstrip_frames.len(), "ages": filmstrip_ages}),
                    );
                }
                Some(frame.spawn_jpeg_with_filmstrip(
                    profile,
                    last_pointer.clone(),
                    motion_actors,
                    filmstrip_frames,
                ))
            };
            status(self.emit, &tr!("computer.inspecting", i = i));
            let probe = if self
                .exchange
                .as_ref()
                .is_some_and(|stage| stage.source_editor(&lease.target))
                && last_action.as_ref().is_some_and(|action| {
                    matches!(
                        action["action"].as_str(),
                        Some("click" | "keyboard_shortcut")
                    )
                }) {
                Some(numbers::Probe::start(
                    &lease.target,
                    &frame,
                    self.mode.clone(),
                ))
            } else {
                None
            };
            if scene_shifted_significantly {
                consecutive_empty_uia = 0;
            }
            let uia_task = if !live_surface
                && effective_roi.is_none()
                && self.exchange.is_none()
                && consecutive_empty_uia < 2
            {
                let (upid, uhwnd) = (lease.target.pid, lease.target.window_id);
                Some(tokio::spawn(async move {
                    cua::snapshot_ui_elements(upid, uhwnd).await
                }))
            } else {
                None
            };
            let (jpeg, upload_dims, attached_jpeg_h) = match jpeg_task {
                Some(handle) => {
                    let (encoded, dims, comp_h) = handle.await??;
                    if effective_roi.is_none() && comp_h == dims[1] {
                        cached_jpeg = Some((profile, last_pointer.clone(), encoded.clone(), dims));
                    }
                    (encoded, dims, comp_h)
                }
                None => {
                    let (_, _, cached, dims) = cached_jpeg.as_ref().expect("checked cache hit");
                    (cached.clone(), *dims, dims[1])
                }
            };
            let ui_snapshot = match uia_task {
                Some(h) => {
                    let snap = h.await.ok().flatten();
                    if snap.as_ref().is_none_or(|s| s.elements.len() <= 2) {
                        consecutive_empty_uia = consecutive_empty_uia.saturating_add(1);
                    } else {
                        consecutive_empty_uia = 0;
                    }
                    snap
                }
                None => None,
            };
            timing::mark("frame_ready");
            let now_secs = started.elapsed().as_secs_f64();
            // Skydive-style 0 ms context-window rollover: once a stateful visual
            // lane hits VISUAL_WINDOW_TURN_LIMIT full-frame turns, swap to the
            // already pre-warmed peer lane with a concise checkpoint instead of
            // letting 11+ images bloat prefill latency on Codex/Claude/Antigravity.
            let mut is_rollover = false;
            let active_turn_limit = VISUAL_WINDOW_TURN_LIMIT;
            if can_rollover_lanes
                && lane_turns[active_lane] >= active_turn_limit
                && speculative_plan.is_none()
            {
                let old_lane = active_lane;
                active_lane = 1 - active_lane;
                lane_opened[active_lane] = false;
                lane_turns[active_lane] = 0;
                lane_history_cursor[active_lane] = history.cursor().saturating_sub(2);
                lane_sent_goal[active_lane].clear();
                lane_dcc_sig[active_lane].clear();
                self.agent.recycle_visual_lane_in_background(old_lane);
                is_rollover = true;
                crate::diag::record(
                    "computer.context_window_rollover",
                    json!({"step": i, "from_lane": old_lane, "to_lane": active_lane}),
                );
            }
            let is_opening = !lane_opened[active_lane];
            let delta_history = if is_opening && !is_rollover {
                // First opening on a fresh lane carries only recent tail (at most 4 items).
                history.tail(4)
            } else {
                history.since(lane_history_cursor[active_lane])
            };
            let rollover_checkpoint = if is_rollover {
                let note = latest_working_note
                    .as_deref()
                    .unwrap_or("continue from current screen");
                Some(format!(
                    "working_note={note}; confirmed_actions={}",
                    *actions
                ))
            } else {
                None
            };
            let goal_changed = lane_sent_goal[active_lane] != self.goal;
            let mut prompt = build_visual_turn_prompt_with_jpeg_height(
                is_opening,
                i,
                &lease.target.app_name,
                &self.goal,
                goal_changed,
                delta_history,
                rollover_checkpoint.as_deref(),
                if is_opening {
                    custom_instructions_block.as_deref()
                } else {
                    None
                },
                upload_dims,
                attached_jpeg_h,
                lease.target.pid,
                lease.target.window_id,
                frame_secs,
                now_secs,
                ewma_rtt_ms.map(|ms| ms / 1000.0),
                started.elapsed().as_millis(),
                live_surface,
                *actions,
            )?;
            if let Some(dcc_line) = crate::dcc_ecosystem::format_prompt_line(&live_dcc_instances)
                && (is_opening || lane_dcc_sig[active_lane] != dcc_line)
            {
                prompt.push('\n');
                prompt.push_str(&dcc_line);
                lane_dcc_sig[active_lane] = dcc_line;
            }
            if is_opening
                && i == 1
                && let Some(mem_block) = crate::memory::format_prompt_block()
            {
                prompt.push('\n');
                prompt.push_str(&mem_block);
            }
            if let Some(ref snap) = ui_snapshot
                && let Some(ui_line) = snap.format_prompt_line(frame.rect, upload_dims)
            {
                prompt.push('\n');
                prompt.push_str(&ui_line);
            }
            if let Some(motion_line) = motion_telemetry.prompt_line_for_space(upload_dims) {
                prompt.push('\n');
                prompt.push_str(&motion_line);
            }
            if !filmstrip_ages.is_empty() {
                prompt.push_str(&format!(
                    "\nTEMPORAL_FILMSTRIP: {} chronological intermediate frame(s) ({}) are appended BELOW the main frame (y>={}), stamped with the exact same session clock `t=X.Xs` as `APP_AUDIO_TRANSCRIPT` (match speech onset `t=X.Xs` to the tile at `t=X.Xs`). Read vanished briefings/slides/swaps from the bottom strip, but ALWAYS output action coordinates strictly inside the top main frame (x:0..{}, y:0..{}).",
                    filmstrip_ages.len(),
                    filmstrip_ages.join(", "),
                    upload_dims[1],
                    upload_dims[0].saturating_sub(1),
                    upload_dims[1].saturating_sub(1),
                ));
            }
            if let Some(audio_line) = app_audio
                .as_ref()
                .and_then(|listener| listener.snapshot_prompt_line())
            {
                prompt.push('\n');
                prompt.push_str(&audio_line);
            }
            if let Some(melody_line) = app_audio
                .as_ref()
                .and_then(|listener| listener.snapshot_melody_line())
            {
                prompt.push('\n');
                prompt.push_str(&melody_line);
            }
            if is_opening && live_surface {
                prompt.push_str(
                    "\nLIVE_SURFACE_ACTIVE: The viewport is updating continuously in real time. Prefer native 60-120Hz reflex controllers (`track_follow`, `track_hold`, `hold_until`, `watch_triggers`, `watch_lanes`, `audio_watch`, `watch_speech`) when continuous visual tracking or sub-100ms audio/visual reaction is required instead of frame-by-frame polling.",
                );
            }
            if effective_roi.is_none()
                && let Some(ref prev_f) = prev_for_delta
                && let Some(([x1, y1, x2, y2], ratio)) = prev_f.changed_bounds(&frame, upload_dims)
            {
                prompt.push_str(&format!(
                    "\nCHANGED_RECT: [{x1},{y1}..{x2},{y2}] ({:.1}% changed)",
                    ratio * 100.0
                ));
            }
            if consecutive_waits >= 1 {
                prompt.push_str("\nPRIOR_WAIT_DONE: You already waited locally. Act proactively ahead now or verify done; do NOT output `wait` again unless the entire visible path ahead is already solved.");
            }
            if self.observe_only {
                prompt.push_str(
                    "\nREAD_ONLY_COACH_MODE: Observe and give concise tactical advice with `reply` or `done`. NEVER click, drag, scroll, type, or press keys.",
                );
            }
            if let Some(roi) = effective_roi {
                let [x1, y1, x2, y2] = roi.norm;
                prompt.push_str(&format!(
                    "\nACTIVE_ZOOM_ROI: [{x1},{y1}..{x2},{y2}]. The attached image is a 1:1 native-resolution zoomed crop ({}x{} px); output exact pixel coordinates 0..{}, 0..{} relative to this zoomed image (the host maps them back automatically), or use `R zoom 0 0 {} {} \"返回全景\"` to zoom out.", // i18n-allow
                    upload_dims[0],
                    upload_dims[1],
                    upload_dims[0].saturating_sub(1),
                    upload_dims[1].saturating_sub(1),
                    upload_dims[0].saturating_sub(1),
                    upload_dims[1].saturating_sub(1),
                ));
            }
            if *actions == 0 {
                if self.exchange.is_some() {
                    prompt.push_str("\nPrefix this line with @\"literal app name\" (no square brackets, e.g. @\"Weixin.exe\" R click ...) or @\"\" if unspecified from the user's goal. If it differs from this window, ask instead of acting.");
                } else {
                    prompt.push_str("\nPrefix UI actions with @\"literal app name\" (e.g. @\"Weixin.exe\" R click ...) or @\"\" if unspecified; to switch/launch another app or use web_search/open_url/dcc_search/dcc_call/answer/handwrite, emit that verb directly instead of asking.");
                }
                if self.opening_wave.is_some() {
                    prompt.push_str(" The audio is the original request. The text is a tentative transcript. Preserve the full spoken task and all numbers. If the task is ambiguous, ask.");
                }
            }
            if let Some(stage) = &self.exchange {
                stage.instruct(&mut prompt, &lease.target)?;
            }
            #[cfg(windows)]
            let mut think_history: Vec<reflex::ThinkReplayFrame> = Vec::new();
            let think_started = Instant::now();
            let mut plan = if let Some(spec_ready) = speculative_plan {
                parse_retries = 0;
                spec_ready
            } else {
                let reply = if self.exchange.is_none() && lease.is_native() {
                    #[cfg(windows)]
                    {
                        think_history.push(frame.to_think_replay_frame(Instant::now()));
                    }
                    let think_fut = self.think_step(&prompt, Some(&jpeg), active_lane);
                    tokio::pin!(think_fut);
                    // 33 ms (~30 Hz) lightweight WGC motion buffer captures every frame
                    // elapsed during VLM thinking for zero-latency `track_follow`/`track_hold`
                    // replay; every 4th tick (~132 ms) feeds `filmstrip_ring` as before.
                    let mut poll_tick = tokio::time::interval(Duration::from_millis(33));
                    poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    poll_tick.tick().await; // consume immediate t=0 tick
                    let mut tick_count = 0u32;
                    loop {
                        tokio::select! {
                            biased;
                            res = &mut think_fut => break res?,
                            _ = poll_tick.tick() => {
                                tick_count = tick_count.wrapping_add(1);
                                #[cfg(windows)]
                                if let Ok(raw) = lease.grab_native_frame_passive(14).await
                                    && think_history.len() < 360
                                {
                                    think_history.push(
                                        reflex::ThinkReplayFrame::from_bgra_downsampled(
                                            Instant::now(),
                                            raw.width,
                                            raw.height,
                                            &raw.bgra,
                                        ),
                                    );
                                }
                                if tick_count.is_multiple_of(4)
                                    && let Ok(polled) = Frame::read(lease).await
                                {
                                    let cur_onset = app_audio
                                        .as_ref()
                                        .map_or(0, |a| a.speech_onset_count());
                                    if cur_onset > last_speech_onset_seq {
                                        last_speech_onset_seq = cur_onset;
                                        filmstrip_ring.observe_pinned(polled, &frame);
                                    } else {
                                        filmstrip_ring.observe(polled, &frame);
                                    }
                                }
                            }
                        }
                    }
                } else {
                    self.think_step(&prompt, Some(&jpeg), active_lane).await?
                };
                lane_opened[active_lane] = true;
                lane_turns[active_lane] += 1;
                lane_history_cursor[active_lane] = history.cursor();
                lane_sent_goal[active_lane] = self.goal.clone();
                let turn_rtt_ms = think_started.elapsed().as_millis() as f64;
                ewma_rtt_ms = Some(match ewma_rtt_ms {
                    Some(prev) => prev * 0.6 + turn_rtt_ms * 0.4,
                    None => turn_rtt_ms,
                });
                match compact::parse_plan_bounded(&reply) {
                    Ok((parsed, dropped)) => {
                        parse_retries = 0;
                        if dropped > 0 {
                            crate::diag::record(
                                "computer.burst_clamped",
                                json!({"step": i, "kept": parsed.len(), "dropped": dropped}),
                            );
                        }
                        parsed
                    }
                    Err(err) if parse_retries < 2 => {
                        parse_retries += 1;
                        timing::mark("plan_format_retry");
                        crate::diag::record(
                            "computer.plan_format_retry",
                            json!({"step": i, "retry": parse_retries, "err": err.to_string()}),
                        );
                        history.push(format!(
                            "Format error ({err}). Output ONLY ONE single-line action without prose or `|` separators, e.g. R click 500 500 \"click button\"."
                        ));
                        prev_was_reply = true;
                        previous = Some(frame);
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            };
            let step_coord_space = if let Some(roi) = effective_roi {
                for item in &mut plan {
                    roi.unmap_step_from_space(&mut item.step, upload_dims);
                }
                [1000, 1000]
            } else {
                upload_dims
            };
            let burst_tail = if plan.len() > 1 {
                plan.split_off(1)
            } else {
                Vec::new()
            };
            let next = plan
                .into_iter()
                .next()
                .context(tr!("computer.model_no_valid_step"))?;
            let turn_note = next
                .note
                .clone()
                .or_else(|| burst_tail.iter().rev().find_map(|s| s.note.clone()));
            if let Some(ref memo) = turn_note {
                latest_working_note = Some(memo.clone());
            }
            running(self.mode)?;
            if self.updates.merge(&mut self.goal) {
                history.push(
                    "The user added a new requirement; previous suggestion discarded.".into(),
                );
                continue;
            }
            if let Step::Ask { question } = &next.step {
                let ql = question.to_lowercase();
                let asks_binding = *actions > 0
                    && binding_ask_retries < 2
                    && (ql.contains("dcc-cua")
                        || ql.contains("hwnd")
                        || ql.contains("pid")
                        || ql.contains("运行时")); // i18n-allow
                if asks_binding {
                    binding_ask_retries += 1;
                    crate::diag::record(
                        "computer.binding_ask_recovered",
                        json!({"step": i, "attempt": binding_ask_retries}),
                    );
                    history.push(format!(
                        "Active dcc-cua binding is already verified (provider=dcc-cua runtime={} pid={} hwnd={}). Do NOT ask for binding metadata; execute the next action on the current screen now.",
                        cua::VERSION,
                        lease.target.pid,
                        lease.target.window_id,
                    ));
                    prev_was_reply = true;
                    after_input = Some(frame);
                    continue;
                }
                let goal_lower = self.goal.to_lowercase();
                let is_multi_stage_goal = goal_lower.contains("连续") // i18n-allow
                    || goal_lower.contains("批量") // i18n-allow
                    || goal_lower.contains("依次") // i18n-allow
                    || goal_lower.contains("continuous")
                    || goal_lower.contains("batch")
                    || goal_lower.contains("all ");
                let real_safety_gate = ql.contains("password")
                    || ql.contains("密码") // i18n-allow
                    || ql.contains("payment")
                    || ql.contains("支付") // i18n-allow
                    || ql.contains("付款"); // i18n-allow
                if *actions > 0
                    && self.exchange.is_none()
                    && is_multi_stage_goal
                    && !real_safety_gate
                    && binding_ask_retries < 4
                {
                    binding_ask_retries += 1;
                    crate::diag::record(
                        "computer.multistage_ask_recovered",
                        json!({"step": i, "attempt": binding_ask_retries}),
                    );
                    history.push(
                        "Multi-level continuous mode is active: DO NOT ask whether to stop or continue when a new level/round starts! Keep playing all levels automatically until the FINAL completely static overall summary screen appears."
                            .into(),
                    );
                    prev_was_reply = true;
                    after_input = Some(frame);
                    continue;
                }
                self.updates.wait(self.mode).await?;
                if !self.updates.seal_if_idle() {
                    continue;
                }
                let note_title = tr!("computer.user_action_needed_title");
                crate::guide_overlay::write_action_note(&note_title, question);
                (self.emit)(json!({
                    "op": "screen_answer",
                    "title": note_title,
                    "text": question,
                }));
                return Ok((question.clone(), false));
            }
            if let Step::Reply {
                message,
                continue_task,
            } = &next.step
            {
                let message = message.trim();
                ensure!(
                    !message.is_empty() && message.len() < 500,
                    "{}",
                    tr!("computer.reply_invalid")
                );
                if !*continue_task {
                    self.updates.wait(self.mode).await?;
                    if !self.updates.seal_if_idle() {
                        continue;
                    }
                    return Ok((message.to_owned(), false));
                }
                ensure!(
                    consecutive_replies < 2,
                    "{}",
                    tr!("computer.reply_too_many")
                );
                consecutive_replies += 1;
                (self.emit)(json!({"op":"assistant","message":message}));
                status(self.emit, message);
                timing::mark("mid_task_side_reply");
                history.push(format!(
                    "Step {i}: Replied briefly ({message}); continuing original goal."
                ));
                prev_was_reply = true;
                previous = Some(frame);
                continue;
            }
            consecutive_replies = 0;
            let app_agnostic_step = matches!(
                next.step,
                Step::WebSearch { .. }
                    | Step::OpenUrl { .. }
                    | Step::OpenApp { .. }
                    | Step::CloseApp { .. }
                    | Step::Answer { .. }
                    | Step::Handwrite { .. }
                    | Step::ClearOverlay
                    | Step::DccSearch { .. }
                    | Step::DccCall { .. }
            );
            if *actions == 0
                && !app_agnostic_step
                && let Some(app) = next.requested_app.as_deref().map(str::trim)
                && !app.is_empty()
            {
                decision::allowed_application(app)?;
                decision::choose(std::slice::from_ref(&lease.target), app, None)
                    .context(tr!("computer.app_mismatch"))?;
            }
            if let Step::Done { evidence } = &next.step {
                ensure!(
                    !evidence.trim().is_empty() && evidence.len() < 1000,
                    "{}",
                    tr!("computer.done_no_evidence")
                );
                let latest = frame.refresh(lease).await?;
                running(self.mode)?;
                if self.exchange.is_none() {
                    self.updates.wait(self.mode).await?;
                }
                if !live_surface
                    && frame.same_window(&latest)
                    && !frame.surface_admissible(&latest, false)
                    && frame.change_ratio(&latest) < 0.30
                {
                    sleep(Duration::from_millis(60)).await;
                    if let Ok(probe) = Frame::read(lease).await
                        && latest.same_window(&probe)
                        && latest.changed(&probe)
                    {
                        live_surface = true;
                        timing::mark("live_surface_detected");
                    }
                }
                if !frame.surface_admissible(&latest, live_surface) {
                    history.push("Window changed during assessment, verify again.".into());
                    continue;
                }
                // Multi-stage / auto-advancing screen guard: wait up to 5.2 s on
                // interactive multi-level/continuous runs so intermediate L1..L4
                // transition cards (3-4s auto-advance) never trigger premature `done`.
                if *actions > 0 && self.exchange.is_none() {
                    let goal_lower = self.goal.to_lowercase();
                    let is_multi_stage = goal_lower.contains("连续") // i18n-allow
                        || goal_lower.contains("批量") // i18n-allow
                        || goal_lower.contains("依次") // i18n-allow
                        || goal_lower.contains("continuous")
                        || goal_lower.contains("batch")
                        || goal_lower.contains("all ");
                    let hold_ms = if is_multi_stage {
                        5_200u64
                    } else if live_surface {
                        1_100u64
                    } else {
                        0u64
                    };
                    if hold_ms > 0 {
                        let hold_start = Instant::now();
                        let mut auto_advanced = false;
                        while hold_start.elapsed() < Duration::from_millis(hold_ms) {
                            let slice = Duration::from_millis(320).min(
                                Duration::from_millis(hold_ms).saturating_sub(hold_start.elapsed()),
                            );
                            tokio::select! {
                                biased;
                                _ = self.mode.changed() => bail!("{}", tr!("computer.stopped")),
                                _ = sleep(slice) => {}
                            }
                            if self.updates.has_pending() {
                                auto_advanced = true;
                                break;
                            }
                            if app_audio.as_ref().is_some_and(|a| a.has_new_speech()) {
                                auto_advanced = true;
                                break;
                            }
                            let diff_thresh = if is_multi_stage { 0.0015 } else { 0.035 };
                            if let Ok(probe) = Frame::read(lease).await
                                && (!latest.same_window(&probe)
                                    || latest.change_ratio(&probe) >= diff_thresh)
                            {
                                auto_advanced = true;
                                after_input = Some(probe);
                                break;
                            }
                        }
                        if auto_advanced {
                            crate::diag::record(
                                "computer.premature_done_rejected",
                                json!({"step": i, "multi_stage": is_multi_stage}),
                            );
                            history.push(
                                "Rejected premature done: the screen transitioned or auto-advanced to the next stage/level! Continue playing all remaining levels until the FINAL overall summary stays completely static."
                                    .into(),
                            );
                            continue;
                        }
                    }
                }
                if self.exchange.is_none() && !self.updates.seal_if_idle() {
                    history.push("Window changed during assessment, verify again.".into());
                    continue;
                }
                if *actions == 0 {
                    return Ok((
                        tr!("computer.done_current_view", evidence = evidence),
                        false,
                    ));
                }
                ensure!(changed, "{}", tr!("computer.done_no_change"));
                return Ok((tr!("computer.done_verified", evidence = evidence), true));
            }
            if let Step::Zoom { rect } = next.step {
                let roi = frame::RoiCrop::from_space_rect(rect, step_coord_space);
                if roi.is_full_window() {
                    active_roi = None;
                    history.push(format!("Step {i}: Returned to full window view."));
                } else {
                    active_roi = Some(roi);
                    crate::diag::record("computer.roi_zoom", json!({"rect": roi.norm}));
                    status(self.emit, &tr!("computer.roi_zoom", purpose = next.purpose));
                    history.push(format!(
                        "Step {i}: Zoomed into ROI [{},{}..{},{}] ({}).",
                        roi.norm[0], roi.norm[1], roi.norm[2], roi.norm[3], next.purpose
                    ));
                }
                if let Some(ref memo) = turn_note {
                    history.push(format!("[Working memory: {memo}]"));
                }
                // Reuse the exact same in-memory frame without triggering an unchanged penalty!
                prev_was_reply = true;
                after_input = Some(frame);
                continue;
            }
            if let Step::LockRoi { rect } = next.step {
                let roi = frame::RoiCrop::from_space_rect(rect, step_coord_space);
                if roi.is_full_window() {
                    locked_roi = None;
                    history.push(format!("Step {i}: Cleared locked ROI."));
                } else {
                    locked_roi = Some(roi);
                    crate::diag::record("computer.roi_locked", json!({"rect": roi.norm}));
                    status(self.emit, &tr!("computer.roi_zoom", purpose = next.purpose));
                    history.push(format!(
                        "Step {i}: Locked ROI [{},{}..{},{}] ({}).",
                        roi.norm[0], roi.norm[1], roi.norm[2], roi.norm[3], next.purpose
                    ));
                }
                if let Some(ref memo) = turn_note {
                    history.push(format!("[Working memory: {memo}]"));
                }
                prev_was_reply = true;
                after_input = Some(frame);
                continue;
            }
            if matches!(next.step, Step::ClearRoi) {
                locked_roi = None;
                active_roi = None;
                history.push(format!("Step {i}: Cleared locked ROI."));
                prev_was_reply = true;
                after_input = Some(frame);
                continue;
            }
            if matches!(next.risk, input::Risk::Blocked) {
                bail!("{}", tr!("computer.review_needed", purpose = next.purpose));
            }
            // High-level Skydive / Freefall / Live DCC-MCP verbs executed directly
            // in-process with zero sidecar spawn!
            match &next.step {
                Step::WebSearch { query } => {
                    status(self.emit, &next.purpose);
                    let res = match crate::memory::web_search(query).await {
                        Ok(results) => results,
                        Err(err) => format!("web_search error: {err:#}"),
                    };
                    history.push(format!("Step {i}: {res}"));
                    prev_was_reply = true;
                    after_input = Some(frame);
                    continue;
                }
                Step::DccSearch { dcc, query } => {
                    status(self.emit, &next.purpose);
                    let res = match crate::dcc_ecosystem::search_tools(Some(dcc), query).await {
                        Ok(hits) => format!("DCC_MCP_TOOLS ({dcc}):\n{hits}"),
                        Err(err) => format!("dcc_search error: {err:#}"),
                    };
                    history.push(format!("Step {i}: {res}"));
                    prev_was_reply = true;
                    after_input = Some(frame);
                    continue;
                }
                Step::DccCall {
                    tool_slug,
                    arguments_json,
                } => {
                    status(self.emit, &next.purpose);
                    let parsed_args: serde_json::Value =
                        serde_json::from_str(arguments_json).unwrap_or_else(|_| json!({}));
                    match crate::dcc_ecosystem::call_tool(tool_slug, parsed_args).await {
                        Ok(receipt) => {
                            *actions += 1;
                            changed = true;
                            history.push(format!(
                                "Step {i}: DCC-MCP `{tool_slug}` succeeded: {receipt}"
                            ));
                        }
                        Err(err) => {
                            history
                                .push(format!("Step {i}: DCC-MCP `{tool_slug}` failed: {err:#}"));
                        }
                    }
                    last_action = None;
                    previous = Some(frame);
                    continue;
                }
                Step::Answer { text } => {
                    (self.emit)(json!({
                        "op": "screen_answer",
                        "title": tr!("ui.guide.screen_note_title"),
                        "text": text,
                    }));
                    *actions += 1;
                    changed = true;
                    history.push(format!(
                        "Step {i}: Displayed answer card on desktop screen ({}).",
                        crate::diag::preview(text, 96)
                    ));
                    prev_was_reply = true;
                    previous = Some(frame);
                    continue;
                }
                Step::Handwrite { text } => {
                    (self.emit)(json!({
                        "op": "screen_handwrite",
                        "text": text,
                    }));
                    *actions += 1;
                    changed = true;
                    history.push(format!("Step {i}: Handwritten on desktop screen: {text}"));
                    prev_was_reply = true;
                    previous = Some(frame);
                    continue;
                }
                Step::ClearOverlay => {
                    (self.emit)(json!({ "op": "screen_clear" }));
                    *actions += 1;
                    history.push(format!("Step {i}: Cleared desktop screen overlay."));
                    prev_was_reply = true;
                    previous = Some(frame);
                    continue;
                }
                Step::OpenUrl { url } => {
                    status(self.emit, &next.purpose);
                    match cua::open_url(url).await {
                        Ok(()) => {
                            *actions += 1;
                            changed = true;
                            let mut rebound_browser = false;
                            let old_hwnd = lease.target.window_id;
                            let wait_deadline = Instant::now() + Duration::from_millis(2200);
                            while Instant::now() < wait_deadline {
                                sleep(Duration::from_millis(200)).await;
                                if let Some(fg_win) =
                                    cua::foreground_window_after_open_url(old_hwnd).await
                                {
                                    rebound_browser = self
                                        .rebind_lease_to_target(lease, fg_win)
                                        .await
                                        .unwrap_or(false);
                                    break;
                                }
                            }
                            if rebound_browser {
                                self.parent_targets.clear();
                                previous = None;
                                after_input = None;
                                cached_jpeg = None;
                                locked_roi = None;
                                active_roi = None;
                                last_pointer = None;
                                last_action = None;
                                history.push(format!(
                                    "Step {i}: Opened URL {url} and switched active target window to {}.",
                                    lease.target.app_name
                                ));
                                continue;
                            }
                            sleep(Duration::from_millis(350)).await;
                            history.push(format!("Step {i}: Opened URL {url} in browser."));
                        }
                        Err(err) => {
                            history.push(format!("Step {i}: open_url failed: {err:#}"));
                        }
                    }
                    last_action = None;
                    previous = Some(frame);
                    continue;
                }
                Step::CloseApp { app } => {
                    status(self.emit, &next.purpose);
                    match cua::close_app_windows(app).await {
                        Ok(out) => {
                            *actions += 1;
                            changed = true;
                            history.push(format!(
                                "Step {i}: Closed {} ({} window(s) closed, {} remaining).",
                                out.app_name, out.closed, out.remaining
                            ));
                        }
                        Err(err) => {
                            history.push(format!("Step {i}: close_app failed: {err:#}"));
                        }
                    }
                    last_action = None;
                    previous = Some(frame);
                    continue;
                }
                Step::OpenApp { app } => {
                    status(self.emit, &next.purpose);
                    let target_proc = decision::process(app);
                    let cur_windows = cua::matching_windows(None).await.unwrap_or_default();
                    let found = cur_windows
                        .iter()
                        .find(|w| decision::process(&w.app_name) == target_proc)
                        .cloned();
                    let next_target = if let Some(w) = found {
                        Some(w)
                    } else if let Some(woken) =
                        cua::wake_tray_window(std::slice::from_ref(app)).await
                    {
                        Some(woken)
                    } else if let Ok((_lbl, pid)) = cua::launch_app_detached(app).await {
                        self.wait_window(pid, Some(&target_proc), None, None)
                            .await
                            .ok()
                    } else {
                        None
                    };
                    if let Some(new_target) = next_target
                        && self.rebind_lease_to_target(lease, new_target).await?
                    {
                        self.parent_targets.clear();
                        *actions += 1;
                        changed = true;
                        previous = None;
                        after_input = None;
                        cached_jpeg = None;
                        locked_roi = None;
                        active_roi = None;
                        last_pointer = None;
                        last_action = None;
                        history.push(format!(
                            "Step {i}: Switched active target window to {}.",
                            lease.target.app_name
                        ));
                        continue;
                    }
                    history.push(format!("Step {i}: Could not open/switch to {app}."));
                    prev_was_reply = true;
                    after_input = Some(frame);
                    continue;
                }
                _ => {}
            }
            if observe_only_blocks_step(self.observe_only, &next.step) {
                // Hard safety boundary: read-only coach mode never dispatches OS input.
                let advice = if !next.purpose.trim().is_empty() {
                    next.purpose.clone()
                } else {
                    tr!("computer.coach_blocked")
                };
                (self.emit)(json!({"op":"assistant","message":advice}));
                return Ok((advice, false));
            }
            active_roi = None;
            if let Step::Wait { duration_ms } = next.step {
                consecutive_waits = consecutive_waits.saturating_add(1);
                last_step_was_wait = true;
                let mut next_frame = None;
                if live_surface {
                    // Explicit long waits (`wait >= 2500ms`) record slideshow /
                    // briefing frames cleanly into `filmstrip_ring` and only wake
                    // early on speech arrival, window switch, or major phase shift.
                    // For short sync waits (`<= 2000ms`), apply Skydive's `sleepCredit`
                    // ("ms covered by request/reply") by crediting the elapsed VLM
                    // round-trip time since `frame_captured_at` so reactions never lag!
                    let explicit_long = duration_ms.is_some_and(|ms| ms >= 2500);
                    let req_ms = match duration_ms {
                        Some(ms) => ms.clamp(150, 8000),
                        None => 850,
                    };
                    let covered_ms = frame_captured_at
                        .elapsed()
                        .as_millis()
                        .min(u128::from(u32::MAX)) as u32;
                    let target_ms = if !explicit_long && req_ms <= 2000 {
                        let rem = req_ms.saturating_sub(covered_ms);
                        if rem < req_ms {
                            crate::diag::record(
                                "computer.sleep_credit",
                                json!({"step": i, "requested_ms": req_ms, "covered_ms": covered_ms, "remaining_ms": rem}),
                            );
                        }
                        rem.max(180)
                    } else {
                        req_ms
                    };
                    let poll_ms = if explicit_long { 110 } else { 60 };
                    let wake_ratio = if explicit_long && app_audio.is_some() {
                        0.55
                    } else if explicit_long {
                        0.28
                    } else {
                        0.045
                    };
                    let wait_started = Instant::now();
                    while wait_started.elapsed() < Duration::from_millis(u64::from(target_ms)) {
                        let slice = Duration::from_millis(poll_ms).min(
                            Duration::from_millis(u64::from(target_ms))
                                .saturating_sub(wait_started.elapsed()),
                        );
                        tokio::select! {
                            biased;
                            _ = self.mode.changed() => bail!("{}", tr!("computer.stopped")),
                            _ = sleep(slice) => {}
                        }
                        if self.updates.has_pending()
                            || lease.human_interrupted()
                            || app_audio.as_ref().is_some_and(|a| a.has_new_speech())
                        {
                            if let Ok(polled) = Frame::read(lease).await {
                                filmstrip_ring.observe_pinned(polled.clone(), &frame);
                                next_frame = Some(polled);
                            }
                            break;
                        }
                        if let Ok(polled) = Frame::read(lease).await {
                            let cur_onset =
                                app_audio.as_ref().map_or(0, |a| a.speech_onset_count());
                            let major_shift = !frame.same_window(&polled)
                                || (frame.change_ratio(&polled) >= wake_ratio
                                    && (!explicit_long
                                        || wait_started.elapsed() >= Duration::from_millis(450)));
                            if cur_onset > last_speech_onset_seq {
                                last_speech_onset_seq = cur_onset;
                                filmstrip_ring.observe_pinned(polled.clone(), &frame);
                            } else {
                                filmstrip_ring.observe(polled.clone(), &frame);
                            }
                            next_frame = Some(polled);
                            if major_shift {
                                break;
                            }
                        }
                    }
                } else {
                    // Static UIs: poll until a meaningful visual change (> 1.2% luma grid)
                    // or window switch occurs, ignoring single-pixel caret/clock blinks.
                    for &wait_ms in &WAIT_POLL_MS {
                        tokio::select! {
                            biased;
                            _ = self.mode.changed() => bail!("{}", tr!("computer.stopped")),
                            _ = sleep(Duration::from_millis(wait_ms)) => {}
                        }
                        if self.updates.has_pending()
                            || app_audio.as_ref().is_some_and(|a| a.has_new_speech())
                        {
                            break;
                        }
                        if let Ok(polled) = Frame::read(lease).await
                            && (!frame.same_window(&polled) || frame.change_ratio(&polled) >= 0.012)
                        {
                            filmstrip_ring.observe(polled.clone(), &frame);
                            next_frame = Some(polled);
                            break;
                        }
                    }
                }
                if let Some(polled) = next_frame {
                    after_input = Some(polled);
                } else {
                    prev_was_reply = true;
                    previous = Some(frame);
                }
                continue;
            }
            consecutive_waits = 0;
            let mut single_step_safety_approved = false;
            if !next.routine() {
                ensure!(
                    matches!(next.risk, input::Risk::Review) && burst_tail.is_empty(),
                    "{}",
                    tr!("computer.review_needed", purpose = next.purpose)
                );
                let interactive = !timing::enabled();
                let summary = format!("{:?}", next.step);
                self.updates
                    .request_safety(self.mode, self.emit, &next.purpose, &summary, interactive)
                    .await?;
                single_step_safety_approved = true;
            }
            ensure!(
                next.step.respects_user_limit(&self.goal, &next.purpose),
                "{}",
                tr!("computer.limit_hover_only")
            );
            if let Step::NumericFields(fields) = &next.step {
                status(self.emit, &next.purpose);
                (self.emit)(json!({
                    "op": "computer_hud",
                    "phase": "acting",
                    "step": i,
                    "note": next.purpose,
                    "badge": tr!("computer.badge_numbers"),
                    "rect": frame.rect,
                }));
                fields.apply(self, lease, &frame, actions, probe).await?;
                (self.emit)(json!({
                    "op": "computer_hud",
                    "phase": "step_done",
                    "step": i,
                    "rect": frame.rect,
                }));
                history.push(format!(
                    "Step {i}: {}. Verified the complete numeric group: {}.",
                    next.purpose,
                    serde_json::to_string(fields)?
                ));
                changed = true;
                last_action = None;
                previous = Some(frame);
                continue;
            }
            drop(probe);
            if let Step::SetField(edit) = &next.step {
                ensure!(
                    self.exchange.is_none(),
                    "{}",
                    tr!("computer.session_pointer_mode_only")
                );
                let mut target = lease.target.clone();
                target.title = frame.title.clone();
                status(self.emit, &next.purpose);
                (self.emit)(json!({
                    "op": "computer_hud",
                    "phase": "acting",
                    "step": i,
                    "note": next.purpose,
                    "badge": tr!("computer.badge_field"),
                    "rect": frame.rect,
                }));
                match edit.apply(self, target, lease, &frame).await? {
                    field::ResultState::Changed => {
                        *actions += 1;
                        changed = true;
                        (self.emit)(json!({
                            "op": "computer_hud",
                            "phase": "step_done",
                            "step": i,
                            "rect": frame.rect,
                        }));
                        history.push(format!("Step {i}: {}. The field was read back with the requested value. Verify on screen.",next.purpose));
                        previous = Some(frame);
                        last_action = None;
                    }
                    field::ResultState::Unavailable => {
                        timing::mark("field_unavailable");
                        history.push("No edit sent. The named control was not uniquely accessible. Do not use field here. Use ordinary direct mouse/keyboard input on the visible UI.".to_owned());
                    }
                    field::ResultState::ChangedGoal => history
                        .push("The request changed before dispatch. No edit sent.".to_owned()),
                }
                continue;
            }
            // Resolve UIA `#id` element steps (`click #N` / `type #N "text"`) into
            // exact DPI-proof pixel coordinates before dispatching through `dcc-cua-sdk`.
            let resolved_steps: Vec<input::Next> = {
                let mut resolved = Vec::with_capacity(2 + burst_tail.len());
                let raw_list = std::iter::once(next).chain(burst_tail);
                let mut uia_miss = None;
                for item in raw_list {
                    match item.step {
                        Step::ClickElement { element_id } => {
                            if let Some(pt) = ui_snapshot.as_ref().and_then(|s| {
                                s.resolve_point_in_space(element_id, frame.rect, step_coord_space)
                            }) {
                                resolved.push(input::Next::new(
                                    item.requested_app,
                                    item.purpose,
                                    item.risk,
                                    Step::Click {
                                        point: pt,
                                        modifiers: Vec::new(),
                                    },
                                ));
                            } else {
                                uia_miss = Some(element_id);
                                break;
                            }
                        }
                        Step::TypeElement { element_id, text } => {
                            if let Some(pt) = ui_snapshot.as_ref().and_then(|s| {
                                s.resolve_point_in_space(element_id, frame.rect, step_coord_space)
                            }) {
                                resolved.push(input::Next::new(
                                    item.requested_app.clone(),
                                    item.purpose.clone(),
                                    input::Risk::Routine,
                                    Step::Click {
                                        point: pt,
                                        modifiers: Vec::new(),
                                    },
                                ));
                                resolved.push(input::Next::new(
                                    item.requested_app,
                                    item.purpose,
                                    item.risk,
                                    Step::Type { text },
                                ));
                            } else {
                                uia_miss = Some(element_id);
                                break;
                            }
                        }
                        _ => resolved.push(item),
                    }
                }
                if let Some(missing_id) = uia_miss {
                    history.push(format!(
                        "Step {i}: UI element #{missing_id} was not in the latest UI_ELEMENTS snapshot; pick a valid #id or pixel coordinate."
                    ));
                    prev_was_reply = true;
                    after_input = Some(frame);
                    continue;
                }
                resolved
            };
            let burst_steps = resolved_steps;
            let burst_len = burst_steps.len();
            if burst_len > 1 {
                timing::mark("burst_plan_started");
                crate::diag::record("computer.burst", json!({"steps": burst_len}));
                (self.emit)(json!({
                    "op": "island_mode",
                    "roi": effective_roi.is_some(),
                    "burst": true,
                    "coach": self.observe_only,
                }));
            }
            let spec_candidate_summary: Option<Vec<String>> = if dual_lane_speculation
                && effective_roi.is_none()
                && pending_spec.is_none()
                && should_launch_speculation(&burst_steps)
            {
                let desc: Vec<String> = burst_steps
                    .iter()
                    .filter_map(|item| {
                        item.step
                            .input_in_space(step_coord_space, frame.size, &self.goal, true)
                            .ok()
                            .map(|a| {
                                format!("{} ({})", compact::summarize_action(&a), item.purpose)
                            })
                    })
                    .collect();
                (!desc.is_empty()).then_some(desc)
            } else {
                None
            };
            let mut spec_base_for_launch: Option<Frame> =
                spec_candidate_summary.is_some().then(|| frame.clone());
            let mut cur_frame_opt = Some(frame);
            let mut cur_is_post_step = true;
            let mut cur_captured_at: Option<Instant> = None;
            let mut burst_aborted = false;
            let pacing = Pacing::current();
            let mut burst_clear: Option<InputWindow<'_>> = None;
            let mut burst_servo_shift: Option<(i32, i32)> = None;
            let mut prev_executed_step: Option<Step> = None;
            if *actions == 0 && !self.input_attempted {
                // Clear stale WH_MOUSE_LL events recorded during initial
                // app launch or first-turn VLM thinking before the agent
                // has sent any physical input. Takeovers during preview
                // hold, waits, active input, or subsequent turns stay armed at < 1 ms.
                lease.reset_human_interrupt();
            }
            for (sub_idx, mut step_item) in burst_steps.into_iter().enumerate() {
                let step_started = Instant::now();
                running(self.mode)?;
                if !step_item.routine() && !(sub_idx == 0 && single_step_safety_approved) {
                    ensure!(
                        matches!(step_item.risk, input::Risk::Review),
                        "{}",
                        tr!("computer.review_needed", purpose = step_item.purpose)
                    );
                    burst_clear = None;
                    let interactive = !timing::enabled();
                    let summary = format!("{:?}", step_item.step);
                    self.updates
                        .request_safety(
                            self.mode,
                            self.emit,
                            &step_item.purpose,
                            &summary,
                            interactive,
                        )
                        .await?;
                }
                if burst_len > 1 {
                    let settle =
                        burst_inter_step_settle(prev_executed_step.as_ref(), &step_item.step);
                    if !settle.is_zero() {
                        tokio::select! {
                            biased;
                            _ = self.mode.changed() => bail!("{}", tr!("computer.stopped")),
                            _ = sleep(settle) => {}
                        }
                    }
                }
                ensure!(
                    step_item
                        .step
                        .respects_user_limit(&self.goal, &step_item.purpose),
                    "{}",
                    tr!("computer.limit_hover_only")
                );
                if let Step::Wait { duration_ms } = step_item.step {
                    let target = Duration::from_millis(u64::from(
                        duration_ms.unwrap_or(160).clamp(80, 1500),
                    ));
                    let w_start = Instant::now();
                    while w_start.elapsed() < target {
                        let slice =
                            Duration::from_millis(80).min(target.saturating_sub(w_start.elapsed()));
                        tokio::select! {
                            biased;
                            _ = self.mode.changed() => bail!("{}", tr!("computer.stopped")),
                            _ = sleep(slice) => {}
                        }
                        if lease.human_interrupted() {
                            timing::mark("human_cursor_takeover");
                            burst_clear = None;
                            pending_spec = None;
                            let pause_rect = cur_frame_opt
                                .as_ref()
                                .map(|f| f.rect)
                                .unwrap_or([0, 0, 1280, 720]);
                            self.handle_human_takeover(
                                lease,
                                &mut history,
                                guidekit_overlay.as_ref(),
                                pause_rect,
                                &step_item.purpose,
                            )
                            .await?;
                            last_pointer = None;
                            burst_aborted = true;
                            break;
                        }
                        if app_audio.as_ref().is_some_and(|a| a.has_new_speech()) {
                            timing::mark("burst_audio_preempted");
                            crate::diag::record(
                                "computer.burst_audio_preempted",
                                json!({"step": i, "sub_idx": sub_idx, "burst_len": burst_len}),
                            );
                            history.push(
                                "Stopped remaining burst wait immediately because new live desktop audio arrived; re-check APP_AUDIO_TRANSCRIPT."
                                    .into(),
                            );
                            burst_aborted = true;
                            break;
                        }
                    }
                    cur_captured_at = None;
                    last_action = None;
                    if burst_aborted {
                        break;
                    }
                    continue;
                }
                if sub_idx > 0
                    && let Some((sdx, sdy)) = burst_servo_shift
                {
                    step_item.step.shift_in_space(sdx, sdy, step_coord_space);
                }
                let is_reflex_step = matches!(
                    step_item.step,
                    Step::TrackFollow { .. }
                        | Step::TrackHold { .. }
                        | Step::HoldUntil { .. }
                        | Step::WatchTriggers { .. }
                        | Step::WatchLanes { .. }
                        | Step::AudioWatch { .. }
                        | Step::WatchSpeech { .. }
                );
                if is_reflex_step {
                    let cur_rect = cur_frame_opt.as_ref().expect("cur_frame present").rect;
                    let (badge, point, from, to, key) =
                        hud_step_meta(&step_item.step, step_coord_space);
                    let action_id = hud_step_action_id(&step_item.step);
                    if let Some(ref ov) = guidekit_overlay {
                        ov.show_preview(cur_rect, &badge, &step_item.purpose, point, None);
                    }
                    (self.emit)(json!({
                        "op": "computer_hud",
                        "phase": "acting",
                        "action": action_id,
                        "step": i * 10 + sub_idx,
                        "note": step_item.purpose,
                        "badge": badge,
                        "point": point,
                        "from": from,
                        "to": to,
                        "key": key,
                        "rect": cur_rect,
                        "guidekit": has_guidekit,
                    }));
                    let action_pt =
                        action_screen_point(&step_item.step, step_coord_space, cur_rect);
                    if burst_clear.is_none() {
                        burst_clear = Some(
                            InputWindow::acquire(
                                self.emit,
                                &self.updates,
                                Some(cur_rect),
                                action_pt,
                                has_guidekit,
                            )
                            .await?,
                        );
                    }
                    reclaim_self_focus(lease, self.mode, true).await?;
                    status(self.emit, &step_item.purpose);
                    self.input_attempted = true;
                    #[cfg(windows)]
                    let reflex_res = match &step_item.step {
                        Step::TrackFollow {
                            point,
                            duration_ms,
                            click_on_settle,
                            auto_reveal,
                            multi,
                        } => {
                            let seed_tpl = if *auto_reveal {
                                None
                            } else {
                                cur_frame_opt.as_ref().map(|f| {
                                    f.capture_sparse_patch(*point, step_coord_space, 14, 2)
                                })
                            };
                            let replay_buf = if sub_idx == 0 && !*auto_reveal {
                                std::mem::take(&mut think_history)
                            } else {
                                Vec::new()
                            };
                            reflex::run_track_follow(
                                lease,
                                self.mode,
                                *point,
                                step_coord_space,
                                duration_ms.unwrap_or(if *multi { 120_000 } else { 12_000 }),
                                *click_on_settle,
                                *auto_reveal,
                                *multi,
                                seed_tpl,
                                replay_buf,
                            )
                            .await
                        }
                        Step::TrackHold {
                            point,
                            duration_ms,
                            targets,
                            initial_label,
                            release_expr,
                        } => {
                            let replay_buf = if sub_idx == 0 {
                                std::mem::take(&mut think_history)
                            } else {
                                Vec::new()
                            };
                            if !targets.is_empty() {
                                let seed_tpls: Vec<Option<reflex::SparseTemplate>> = targets
                                    .iter()
                                    .map(|t| {
                                        cur_frame_opt.as_ref().map(|f| {
                                            f.capture_sparse_patch(t.point, step_coord_space, 20, 3)
                                        })
                                    })
                                    .collect();
                                let seed_accents: Vec<Option<[u8; 3]>> = targets
                                    .iter()
                                    .map(|t| {
                                        cur_frame_opt.as_ref().and_then(|f| {
                                            f.capture_capsule_accent(t.point, step_coord_space)
                                        })
                                    })
                                    .collect();
                                reflex::run_track_hold_multi(
                                    lease,
                                    self.mode,
                                    app_audio.as_ref(),
                                    targets,
                                    initial_label.as_deref(),
                                    release_expr.as_deref(),
                                    step_coord_space,
                                    duration_ms.unwrap_or(240_000),
                                    seed_tpls,
                                    seed_accents,
                                    replay_buf,
                                    frame_audio_ms,
                                )
                                .await
                            } else {
                                let seed_tpl = cur_frame_opt.as_ref().map(|f| {
                                    f.capture_sparse_patch(*point, step_coord_space, 20, 3)
                                });
                                reflex::run_track_hold(
                                    lease,
                                    self.mode,
                                    app_audio.as_ref(),
                                    *point,
                                    step_coord_space,
                                    duration_ms.unwrap_or(8_000),
                                    seed_tpl,
                                    replay_buf,
                                    frame_audio_ms,
                                )
                                .await
                            }
                        }
                        Step::HoldUntil {
                            key,
                            rect,
                            cond,
                            duration_ms,
                            then_key,
                        } => {
                            reflex::run_hold_until(
                                lease,
                                self.mode,
                                app_audio.as_ref(),
                                key,
                                *rect,
                                step_coord_space,
                                cond,
                                duration_ms.unwrap_or(6_000),
                                then_key.as_deref(),
                            )
                            .await
                        }
                        Step::WatchTriggers {
                            duration_ms,
                            triggers,
                            multi,
                        } => {
                            reflex::run_watch_triggers(
                                lease,
                                self.mode,
                                triggers,
                                step_coord_space,
                                duration_ms.unwrap_or(8_000),
                                *multi,
                            )
                            .await
                        }
                        Step::WatchLanes {
                            duration_ms,
                            hit_y,
                            lanes,
                        } => {
                            reflex::run_watch_lanes(
                                lease,
                                self.mode,
                                *hit_y,
                                lanes,
                                step_coord_space,
                                duration_ms.unwrap_or(35_000),
                            )
                            .await
                        }
                        Step::AudioWatch {
                            key,
                            motif_notes,
                            duration_ms,
                        } => {
                            let now_ms = started.elapsed().as_millis() as u64;
                            let replay_since =
                                last_action_session_ms.max(now_ms.saturating_sub(10_000));
                            reflex::run_audio_watch(
                                lease,
                                self.mode,
                                app_audio.as_ref(),
                                key,
                                *motif_notes,
                                duration_ms.unwrap_or(45_000),
                                replay_since,
                            )
                            .await
                        }
                        Step::WatchSpeech {
                            pulse_key,
                            pulse_interval_ms,
                            then_key,
                            match_expr,
                            unless_expr,
                            duration_ms,
                        } => {
                            let now_ms = started.elapsed().as_millis() as u64;
                            let since_ms = last_action_session_ms.max(now_ms.saturating_sub(2_000));
                            reflex::run_watch_speech(
                                lease,
                                self.mode,
                                app_audio.as_ref(),
                                pulse_key.as_deref(),
                                *pulse_interval_ms,
                                then_key.as_deref(),
                                match_expr,
                                unless_expr.as_deref(),
                                duration_ms.unwrap_or(35_000),
                                since_ms,
                            )
                            .await
                        }
                        _ => unreachable!(),
                    };
                    #[cfg(not(windows))]
                    let reflex_res: Result<reflex::ReflexOutcome> = Err(anyhow::anyhow!(
                        "reflex controllers require Windows native SDK"
                    ));
                    match reflex_res {
                        Ok(outcome) => {
                            last_step_was_reflex = true;
                            *actions += outcome.actions_fired.max(1);
                            changed = true;
                            #[cfg(windows)]
                            {
                                last_action_session_ms = started.elapsed().as_millis() as u64;
                            }
                            last_action = None;
                            if let Some([fx, fy]) = outcome.final_point {
                                last_pointer = Some(frame::PointerMarker {
                                    x: fx,
                                    y: fy,
                                    from: None,
                                    path: Vec::new(),
                                });
                            }
                            crate::diag::record(
                                "computer.reflex_done",
                                json!({
                                    "step": i,
                                    "summary": outcome.summary,
                                    "actions_fired": outcome.actions_fired,
                                }),
                            );
                            history.push(format!(
                                "Step {i}: {} ({}).",
                                step_item.purpose, outcome.summary
                            ));
                            if let Ok(fresh_post) = Frame::read(lease).await {
                                cur_frame_opt = Some(fresh_post);
                                cur_is_post_step = true;
                                cur_captured_at = Some(Instant::now());
                            }
                            continue;
                        }
                        Err(e) if e.is::<cua::HumanTakeover>() => {
                            burst_clear = None;
                            pending_spec = None;
                            self.handle_human_takeover(
                                lease,
                                &mut history,
                                guidekit_overlay.as_ref(),
                                cur_rect,
                                &step_item.purpose,
                            )
                            .await?;
                            last_action = None;
                            last_pointer = None;
                            burst_aborted = true;
                            break;
                        }
                        Err(e) if self.recover_focus(lease, &e, &mut history).await? => {
                            burst_clear = None;
                            last_action = None;
                            last_pointer = None;
                            burst_aborted = true;
                            break;
                        }
                        Err(e) => {
                            history.push(format!(
                                "Step {i}: reflex controller stopped ({e:#}); inspect screen and continue."
                            ));
                            last_action = None;
                            burst_aborted = true;
                            break;
                        }
                    }
                }
                let cur_size = cur_frame_opt.as_ref().expect("cur_frame present").size;
                let cur_rect = cur_frame_opt.as_ref().expect("cur_frame present").rect;
                let action_res = match (&step_item.step, &mut self.exchange) {
                    (Step::ExchangePath { part }, Some(stage)) => {
                        stage.path_input(*part, &lease.target)
                    }
                    (Step::Type { text }, Some(stage)) if stage.format_filter(text) => step_item
                        .step
                        .input_in_space(step_coord_space, cur_size, text, live_surface),
                    _ => step_item.step.input_in_space(
                        step_coord_space,
                        cur_size,
                        &self.goal,
                        live_surface,
                    ),
                };
                let mut action = match action_res {
                    Ok(a) => a,
                    Err(e) if self.exchange.is_none() => {
                        crate::diag::record(
                            "computer.action_rejected_recoverable",
                            json!({"step": i, "sub_idx": sub_idx, "error": e.to_string()}),
                        );
                        history.push(format!(
                            "Step {i}: Action rejected ({e}). Valid image coordinates are strictly x:0..{}, y:0..{}; stay inside the image bounds and retry.",
                            step_coord_space[0].saturating_sub(1),
                            step_coord_space[1].saturating_sub(1),
                        ));
                        last_action = None;
                        burst_aborted = true;
                        break;
                    }
                    Err(e) => return Err(e),
                };
                if sub_idx == 0 && unchanged > 0 && last_action.as_ref() == Some(&action) {
                    if self.exchange.is_some() {
                        bail!("{}", tr!("computer.no_change_repeat_blocked"));
                    }
                    crate::diag::record(
                        "computer.no_change_repeat_recovered",
                        json!({"step": i, "unchanged": unchanged}),
                    );
                    history.push(format!(
                        "Step {i}: Skipped repeating identical action while screen was unchanged; waited 650ms for transition—inspect fresh screen and pick a different action or wait."
                    ));
                    sleep(Duration::from_millis(650)).await;
                    after_input = Frame::read(lease).await.ok();
                    last_action = None;
                    burst_aborted = true;
                    break;
                }
                // Show trajectory / reticle / keycap / checklist note briefly on the
                // click-through overlay BEFORE yielding for dcc-cua physical dispatch.
                let (badge, point, from, to, key) =
                    hud_step_meta(&step_item.step, step_coord_space);
                let action_id = hud_step_action_id(&step_item.step);
                let cursor_anchor = crate::platform::cursor_position();
                if let Some(ref ov) = guidekit_overlay {
                    let stroke_pts: Option<Vec<[u16; 2]>> = match &step_item.step {
                        Step::Stroke { points, .. } => Some(
                            points
                                .iter()
                                .map(|&p| norm_point_from_space(p, step_coord_space))
                                .collect(),
                        ),
                        Step::Drag { from, to, .. } => Some(vec![
                            norm_point_from_space(*from, step_coord_space),
                            norm_point_from_space(*to, step_coord_space),
                        ]),
                        _ => None,
                    };
                    ov.show_preview(
                        cur_rect,
                        &badge,
                        &step_item.purpose,
                        point,
                        stroke_pts.as_deref(),
                    );
                }
                (self.emit)(json!({
                    "op": "computer_hud",
                    "phase": "preview",
                    "action": action_id,
                    "step": i * 10 + sub_idx,
                    "note": step_item.purpose,
                    "badge": badge,
                    "point": point,
                    "from": from,
                    "to": to,
                    "key": key,
                    "rect": cur_rect,
                    "guidekit": has_guidekit,
                }));
                let hold = pacing.preview_hold(sub_idx);
                if !hold.is_zero() && !timing::enabled() {
                    sleep(hold).await;
                }
                let cursor_taken_over = ensure_cursor_not_taken_over(cursor_anchor, i, sub_idx)
                    .is_err()
                    || lease.human_interrupted();
                if cursor_taken_over {
                    timing::mark("human_cursor_takeover");
                    (self.emit)(json!({
                        "op": "computer_hud",
                        "phase": "takeover",
                        "step": i * 10 + sub_idx,
                        "point": point.or(to),
                        "rect": cur_rect,
                        "guidekit": has_guidekit,
                    }));
                    burst_clear = None;
                    pending_spec = None;
                    self.handle_human_takeover(
                        lease,
                        &mut history,
                        guidekit_overlay.as_ref(),
                        cur_rect,
                        &step_item.purpose,
                    )
                    .await?;
                    last_action = None;
                    last_pointer = None;
                    burst_aborted = true;
                    break;
                }
                if sub_idx > 0
                    && !matches!(step_item.step, Step::Type { .. } | Step::Press { .. })
                    && app_audio.as_ref().is_some_and(|a| a.has_new_final_speech())
                {
                    timing::mark("burst_audio_preempted");
                    crate::diag::record(
                        "computer.burst_audio_preempted",
                        json!({"step": i, "sub_idx": sub_idx, "burst_len": burst_len}),
                    );
                    history.push(
                        "Stopped remaining burst steps immediately because new live desktop audio arrived; re-check APP_AUDIO_TRANSCRIPT before continuing."
                            .into(),
                    );
                    burst_aborted = true;
                    break;
                }
                (self.emit)(json!({
                    "op": "computer_hud",
                    "phase": "acting",
                    "action": action_id,
                    "step": i * 10 + sub_idx,
                    "note": step_item.purpose,
                    "badge": badge,
                    "point": point,
                    "from": from,
                    "to": to,
                    "key": key,
                    "rect": cur_rect,
                    "guidekit": has_guidekit,
                }));
                // Reasoning does not grant input. Synchronously demote our own
                // floating HUD once per burst before replacing the observation and
                // dispatching so dcc-cua's occlusion/focus fence never sees DCC Buddy on top.
                let action_pt = action_screen_point(&step_item.step, step_coord_space, cur_rect);
                if burst_clear.is_none() {
                    burst_clear = Some(
                        InputWindow::acquire(
                            self.emit,
                            &self.updates,
                            Some(cur_rect),
                            action_pt,
                            has_guidekit,
                        )
                        .await?,
                    );
                }
                reclaim_self_focus(lease, self.mode, true).await?;
                let can_reuse_post = sub_idx > 0
                    && cur_is_post_step
                    && cur_captured_at.is_some_and(|t| t.elapsed() < Duration::from_millis(250))
                    && !self.updates.has_pending()
                    && crate::platform::foreground_hwnd() == Some(lease.target.window_id);
                let cur_frame = cur_frame_opt.take().expect("cur_frame present");
                let (fresh, reused_post_frame) = if can_reuse_post {
                    timing::mark("burst_post_frame_reused");
                    (cur_frame, true)
                } else {
                    let fresh = match cur_frame.refresh(lease).await {
                        Ok(fresh) => fresh,
                        Err(e) if e.is::<cua::HumanTakeover>() => {
                            burst_clear = None;
                            pending_spec = None;
                            self.handle_human_takeover(
                                lease,
                                &mut history,
                                guidekit_overlay.as_ref(),
                                cur_rect,
                                &step_item.purpose,
                            )
                            .await?;
                            last_action = None;
                            last_pointer = None;
                            burst_aborted = true;
                            break;
                        }
                        Err(e) if self.recover_focus(lease, &e, &mut history).await? => {
                            burst_clear = None;
                            last_pointer = None;
                            burst_aborted = true;
                            break;
                        }
                        Err(e) => return Err(e),
                    };
                    running(self.mode)?;
                    let changed_goal = self.updates.merge(&mut self.goal);
                    if !live_surface
                        && cur_is_post_step
                        && cur_frame.same_window(&fresh)
                        && !cur_frame.surface_admissible(&fresh, false)
                        && cur_frame.change_ratio(&fresh) < 0.30
                    {
                        // Up to two short liveness probes (65 ms + 85 ms) separate
                        // continuous live canvases/games/countdowns from unexpected
                        // static popups without discarding an in-flight planned stroke.
                        for probe_delay_ms in [65u64, 85] {
                            sleep(Duration::from_millis(probe_delay_ms)).await;
                            if let Ok(probe) = Frame::read(lease).await
                                && fresh.same_window(&probe)
                                && fresh.changed(&probe)
                            {
                                live_surface = true;
                                timing::mark("live_surface_detected");
                                crate::diag::record(
                                    "computer.live_surface_detected",
                                    json!({"step": i, "ratio": cur_frame.change_ratio(&fresh)}),
                                );
                                break;
                            }
                        }
                    }
                    if let Some(reason) = stale_view_reason(
                        changed_goal,
                        cur_frame.same_window(&fresh),
                        cur_frame.surface_admissible(&fresh, live_surface),
                        cur_is_post_step,
                    ) {
                        timing::mark(reason);
                        timing::mark("stale_step_discarded");
                        history.push(
                            "No input sent: task or view changed. Inspect the new frame.".into(),
                        );
                        burst_aborted = true;
                        break;
                    }
                    // Sub-millisecond Local-Patch Visual Servoing on live scrolling/moving
                    // surfaces: cancels out viewport pan/scroll that elapsed during VLM
                    // inference so clicks, drags, and curves stay phase-locked to the target.
                    if sub_idx == 0
                        && live_surface
                        && self.exchange.is_none()
                        && cur_frame.same_window(&fresh)
                        && cur_frame.changed(&fresh)
                    {
                        let anchors = step_item.step.servo_anchors();
                        if !anchors.is_empty()
                            && let Some(shift) = motion::estimate_local_patch_shift(
                                &cur_frame.servo_grid(),
                                &fresh.servo_grid(),
                                &anchors,
                                step_coord_space,
                            )
                        {
                            step_item
                                .step
                                .shift_in_space(shift.dx, shift.dy, step_coord_space);
                            burst_servo_shift = Some((shift.dx, shift.dy));
                            action = step_item.step.input_in_space(
                                step_coord_space,
                                fresh.size,
                                &self.goal,
                                live_surface,
                            )?;
                            if let Some(ref ov) = guidekit_overlay {
                                let (rb, rp, _, _, _) =
                                    hud_step_meta(&step_item.step, step_coord_space);
                                let stroke_pts: Option<Vec<[u16; 2]>> = match &step_item.step {
                                    Step::Stroke { points, .. } => Some(
                                        points
                                            .iter()
                                            .map(|&p| norm_point_from_space(p, step_coord_space))
                                            .collect(),
                                    ),
                                    Step::Drag { from, to, .. } => Some(vec![
                                        norm_point_from_space(*from, step_coord_space),
                                        norm_point_from_space(*to, step_coord_space),
                                    ]),
                                    _ => None,
                                };
                                ov.show_preview(
                                    fresh.rect,
                                    &rb,
                                    &step_item.purpose,
                                    rp,
                                    stroke_pts.as_deref(),
                                );
                            }
                            timing::mark("visual_servo_relocked");
                            crate::diag::record(
                                "computer.visual_servo_relock",
                                json!({
                                    "step": i,
                                    "dx": shift.dx,
                                    "dy": shift.dy,
                                    "imp": shift.improvement,
                                    "best_sad": shift.best_sad,
                                }),
                            );
                        }
                    }
                    (fresh, false)
                };
                if reused_post_frame {
                    running(self.mode)?;
                    if self.updates.merge(&mut self.goal) {
                        timing::mark("stale_goal_changed");
                        timing::mark("stale_step_discarded");
                        history.push(
                            "No input sent: task or view changed. Inspect the new frame.".into(),
                        );
                        burst_aborted = true;
                        break;
                    }
                }
                // Recheck cursor takeover after yield ack, focus reclaim, and frame refresh.
                ensure_cursor_not_taken_over(cursor_anchor, i, sub_idx)?;
                status(self.emit, &step_item.purpose);
                last_action = Some(action.clone());
                self.input_attempted = true;
                if matches!(step_item.step, Step::Move { .. }) {
                    timing::mark("hover_requested");
                }
                (self.emit)(json!({"op":"computer_dispatch"}));
                timing::mark("dispatch_requested");
                // True double-buffered speculative lookahead: launch the NEXT
                // prediction on the opposite visual lane right as the first live
                // stroke/drag/burst dispatches (after pre-dispatch liveness check!).
                if sub_idx == 0
                    && live_surface
                    && pending_spec.is_none()
                    && let (Some(in_flight_desc), Some(base_clone)) =
                        (spec_candidate_summary.as_ref(), spec_base_for_launch.take())
                {
                    let next_lane = 1 - active_lane;
                    let spec_base_prompt = if !lane_opened[next_lane] && !is_opening {
                        build_visual_turn_prompt(
                            true,
                            i + 1,
                            &lease.target.app_name,
                            &self.goal,
                            false,
                            history.tail(4),
                            latest_working_note.as_deref(),
                            custom_instructions_block.as_deref(),
                            upload_dims,
                            lease.target.pid,
                            lease.target.window_id,
                            frame_secs,
                            started.elapsed().as_secs_f64(),
                            ewma_rtt_ms.map(|ms| ms / 1000.0),
                            started.elapsed().as_millis(),
                            live_surface,
                            *actions,
                        )?
                    } else {
                        prompt.clone()
                    };
                    let spec_prompt = format!(
                        "{spec_base_prompt}\nSPECULATIVE_LOOKAHEAD: The host is CURRENTLY EXECUTING right now: [{}]. Assume those actions land smoothly in ~0.4-0.9s. Predict the NEXT proactive step(s) FURTHER AHEAD along the live trajectory so execution flows continuously with zero pause! Do NOT repeat the in-flight actions; output `R wait 1300ms \"await next terrain\"` if nothing further ahead is visible yet.",
                        in_flight_desc.join(" ; ")
                    );
                    let spec_jpeg = jpeg.clone();
                    let spec_agent = self.agent.clone();
                    let mut spec_mode = self.mode.clone();
                    let silent_emit: Emit = Arc::new(|_| {});
                    timing::mark("speculative_launched");
                    crate::diag::record(
                        "computer.speculative_launched",
                        json!({"step": i, "lane": next_lane, "in_flight": in_flight_desc.len()}),
                    );
                    let handle = tokio::spawn(async move {
                        decision::ask_stream_lane(
                            &spec_agent,
                            &spec_prompt,
                            Some(&spec_jpeg),
                            &mut spec_mode,
                            &silent_emit,
                            decision::planning_context("plan_only"),
                            next_lane,
                            Some(|line: &str| compact::parse_plan_bounded(line).is_ok()),
                        )
                        .await
                    });
                    pending_spec = Some(PendingSpeculation::new(
                        self.goal.clone(),
                        base_clone,
                        next_lane,
                        handle,
                    ));
                }
                let pre_dispatch_ms = step_started.elapsed().as_millis() as u64;
                let dispatch_started = Instant::now();
                let receipt = if self.exchange.is_some() {
                    lease
                        .call(
                            "execute_action",
                            json!({"observation_id":fresh.id,"action":action}),
                        )
                        .await
                } else {
                    lease.input_with_frame(&fresh.id, &action).await
                };
                let receipt = match receipt {
                    Ok(r) => r,
                    Err(e) if e.is::<cua::HumanTakeover>() => {
                        burst_clear = None;
                        pending_spec = None;
                        self.handle_human_takeover(
                            lease,
                            &mut history,
                            guidekit_overlay.as_ref(),
                            cur_rect,
                            &step_item.purpose,
                        )
                        .await?;
                        last_action = None;
                        last_pointer = None;
                        burst_aborted = true;
                        break;
                    }
                    Err(e) if self.recover_focus(lease, &e, &mut history).await? => {
                        burst_clear = None;
                        last_action = None;
                        last_pointer = None;
                        burst_aborted = true;
                        break;
                    }
                    Err(e) if e.is::<cua::OverlayVerifyNeeded>() && overlay_verify_retries < 4 => {
                        overlay_verify_retries += 1;
                        timing::mark("overlay_verify_recheck");
                        crate::diag::record(
                            "cua.overlay_verify_recheck",
                            json!({"step": i, "attempt": overlay_verify_retries}),
                        );
                        status(self.emit, &tr!("computer.cua_overlay_verify"));
                        burst_clear = None;
                        last_action = None;
                        history.push(
                            "Overlay click-through could not be verified on the last action. Re-inspect the fresh frame before deciding whether to retry or adjust."
                                .to_owned(),
                        );
                        burst_aborted = true;
                        break;
                    }
                    Err(e) if e.is::<cua::FocusLeft>() => return Err(e),
                    Err(e) => {
                        return Err(anyhow::anyhow!(
                            "{}",
                            tr!("computer.receipt_uncertain", err = e)
                        ));
                    }
                };
                ensure!(
                    receipt["success"] == true && receipt["status"] == "succeeded",
                    "{}",
                    tr!("computer.receipt_not_confirmed")
                );
                let dispatch_ms = dispatch_started.elapsed().as_millis() as u64;
                crate::diag::record(
                    "computer.step_timing",
                    json!({
                        "step": i,
                        "sub_idx": sub_idx,
                        "burst_len": burst_len,
                        "pacing": pacing.as_str(),
                        "pre_dispatch_ms": pre_dispatch_ms,
                        "dispatch_ms": dispatch_ms,
                        "reused_post_frame": reused_post_frame,
                    }),
                );
                self.focus_recoveries = 0;
                overlay_verify_retries = 0;
                if let Some(marker) = step_item
                    .step
                    .pointer_marker_in_space(step_coord_space, fresh.size)
                {
                    last_pointer = Some(marker);
                }
                if self.exchange.is_some() {
                    timing::mark("dispatch_ack")
                } else {
                    timing::mark("dispatch_with_frame_ack")
                };
                if let Some(stage) = &mut self.exchange
                    && matches!(step_item.step, Step::ExchangePath { .. })
                {
                    stage.note_location();
                }
                *actions += 1;
                #[cfg(windows)]
                {
                    last_action_session_ms = started.elapsed().as_millis() as u64;
                }
                running(self.mode)?;
                if matches!(step_item.step,Step::Click{ref modifiers,..} if modifiers.is_empty())
                    && self
                        .exchange
                        .as_ref()
                        .is_some_and(|s| s.source_editor(&lease.target))
                    && menu::after_click(self, lease).await?
                {
                    burst_clear = None;
                    *actions += 1;
                    last_action = None;
                    history.push("The selected-object export dialog appeared in a separate window after the menu command. Verify it before entering the assigned location.".to_owned());
                    previous = None;
                    changed = true;
                    burst_aborted = true;
                    break;
                }
                let is_click = matches!(
                    step_item.step,
                    Step::Click { .. } | Step::DoubleClick { .. }
                );
                let is_final_substep = sub_idx + 1 == burst_len;
                // On Turn 1 right after clicking an initial Start/Play modal button,
                // wait briefly (320 ms) so CSS fade-out animations finish before Turn 2
                // captures the live playfield coordinates.
                if i == 1
                    && is_click
                    && is_final_substep
                    && !live_surface
                    && self.exchange.is_none()
                {
                    sleep(Duration::from_millis(320)).await;
                }
                let post_res = if self.exchange.is_none() {
                    if i == 1 && is_click && is_final_substep && !live_surface {
                        Ok(Frame::read(lease).await.ok())
                    } else {
                        Frame::after(
                            lease,
                            receipt,
                            &fresh,
                            live_surface,
                            is_click,
                            is_final_substep,
                        )
                        .await
                        .map(Some)
                    }
                } else if !is_final_substep {
                    // Read the post-action frame before the next burst substep so
                    // stale_view_reason compares against the actual post-step surface.
                    Frame::read(lease).await.map(Some)
                } else {
                    Ok(None)
                };
                let post = match post_res {
                    Ok(p) => p,
                    Err(e) if e.is::<cua::FocusLeft>() => {
                        // The action we just dispatched may have opened a same-app
                        // modal dialog / Settings window / OS file picker (e.g.
                        // Chrome "New Folder", WeChat Settings, Save As). Follow it
                        // seamlessly instead of aborting the session.
                        if self.try_follow_related_window(lease, &mut history).await? {
                            burst_clear = None;
                            *actions += 1;
                            last_action = None;
                            last_pointer = None;
                            previous = None;
                            changed = true;
                            burst_aborted = true;
                            break;
                        }
                        if self.recover_focus(lease, &e, &mut history).await? {
                            burst_clear = None;
                            *actions += 1;
                            last_action = None;
                            last_pointer = None;
                            previous = None;
                            changed = true;
                            burst_aborted = true;
                            break;
                        }
                        return Err(e);
                    }
                    Err(e) => return Err(e),
                };
                let post_at = post.as_ref().map(|_| Instant::now());
                (self.emit)(json!({
                    "op": "computer_hud",
                    "phase": "step_done",
                    "step": i * 10 + sub_idx,
                    "rect": post.as_ref().map(|f| f.rect).unwrap_or(fresh.rect),
                    "guidekit": has_guidekit,
                }));
                let recorded = if matches!(step_item.step, Step::ExchangePath { .. }) {
                    "authorized file location".into()
                } else {
                    compact::summarize_action(&action)
                };
                if let Some(ref memo) = turn_note
                    && sub_idx + 1 == burst_len
                {
                    history.push(format!(
                        "Step {i}: {}. {} [Note: {memo}]",
                        step_item.purpose, recorded
                    ));
                } else {
                    history.push(format!("Step {i}: {}. {}", step_item.purpose, recorded));
                }
                if sub_idx + 1 < burst_len {
                    prev_executed_step = Some(step_item.step);
                    if let Some(next_frame) = post {
                        if fresh.changed(&next_frame) {
                            changed = true;
                        }
                        cur_frame_opt = Some(next_frame);
                        cur_is_post_step = true;
                        cur_captured_at = post_at;
                    } else {
                        cur_frame_opt = Some(fresh);
                        cur_is_post_step = false;
                        cur_captured_at = None;
                    }
                } else {
                    after_input = post;
                    previous = Some(fresh);
                }
            }
            drop(burst_clear);
            if burst_aborted {
                pending_spec = None;
                continue;
            }
        }
        bail!("{}", tr!("computer.limit_steps", limit = limit))
    }
}
pub async fn run_decision(
    goal: Goal,
    routing: Routing,
    agent: &Conversation,
    updates: Updates,
    mode: &mut watch::Receiver<Mode>,
    emit: &Emit,
    mut preview: Option<Preview>,
) -> Result<decision::Decision> {
    ensure!(
        !crate::host::local_only(),
        "{}",
        tr!("computer.local_only_no_screen")
    );
    // Reuse a clean pre-warmed visual session without cold-start latency;
    // recycle it in the background once this task completes.
    agent.prepare_fresh_visual_session().await;
    let outcome = async {
        let mut turn = Turn {
            agent,
            emit,
            mode,
            updates,
            audio: matches!(goal, Goal::Audio { .. }),
            opening_wave: None,
            input_attempted: false,
            focus_recoveries: 0,
            observe_only: false,
            goal: String::new(),
            exchange: None,
            parent_targets: Vec::new(),
        };
        status(emit, &tr!("computer.understanding"));
        let (mut target, mut started) = match turn.select(goal, routing).await? {
            SelectRoute::Ignored => return Ok(decision::Decision::Ignored),
            SelectRoute::Hangup => return Ok(decision::Decision::Hangup),
            SelectRoute::Reply(reply) => return Ok(decision::Decision::Reply(reply)),
            SelectRoute::ScreenWrite(text) => return Ok(decision::Decision::ScreenWrite(text)),
            SelectRoute::ClearScreen => return Ok(decision::Decision::ClearScreen),
            SelectRoute::CloseApp(app) => return Ok(decision::Decision::CloseApp(app)),
            SelectRoute::Schedule { decision, raw } => {
                return Ok(decision::Decision::Schedule { decision, raw });
            }
            SelectRoute::Target(t, s) => (t, s),
        };
        let mut actions = 0;
        let mut session_rebinds = 0u8;
        loop {
            running(turn.mode)?;
            decision::allowed_application(&target.app_name)?;
            emit(
                json!({"op":"computer_bound","binding":format!("provider=dcc-cua runtime={} pid={} hwnd={}",cua::VERSION,target.pid,target.window_id),"name":target.app_name,"pid":target.pid,"window":target.window_id,"bounds":target.bounds}),
            );
            let result = async {
                let prepared = match preview.take() {
                    Some(p) => p.take(&target).await?,
                    None => None,
                };
                let (mut lease, warm) = match prepared {
                    Some(lease) => (lease, true),
                    None => (Lease::start(target.clone(), Scope::Computer).await?, false),
                };
                let outcome = turn.work(&mut lease, &mut actions, warm).await;
                let stopped = lease.stop().await;
                if stopped.is_err() {
                    emit(json!({"op":"warning","message":tr!("computer.lease_release_unconfirmed")}))
                }
                outcome
            }
            .await;
            if let Err(ref err) = result
                && err.is::<cua::SessionInactive>()
                && session_rebinds < 2
            {
                session_rebinds += 1;
                let proc_name = decision::process(&target.app_name);
                let old_hwnd = target.window_id;
                let deadline = Instant::now() + Duration::from_secs(3);
                let mut rebound = None;
                while Instant::now() < deadline {
                    running(turn.mode)?;
                    if let Ok(list) = cua::windows().await {
                        let same_app: Vec<&Target> = list
                            .iter()
                            .filter(|w| decision::process(&w.app_name) == proc_name)
                            .collect();
                        if let Some(found) = same_app
                            .iter()
                            .copied()
                            .find(|w| w.window_id != old_hwnd)
                            .or_else(|| same_app.first().copied())
                        {
                            rebound = Some(found.clone());
                            break;
                        }
                    }
                    sleep(Duration::from_millis(200)).await;
                }
                if let Some(next_target) = rebound {
                    crate::diag::record(
                        "cua.session_rebound",
                        json!({"app": next_target.app_name, "hwnd": next_target.window_id, "attempt": session_rebinds}),
                    );
                    target = next_target;
                    continue;
                }
            }
            if result.is_err()
                && actions == 0
                && !turn.input_attempted
                && let Some(pid) = started.take()
            {
                running(turn.mode)?;
                if !cua::for_process(pid)
                    .await?
                    .iter()
                    .any(|w| w.window_id == target.window_id)
                {
                    let proc_name = decision::process(&target.app_name);
                    target = turn
                        .wait_window(pid, Some(&proc_name), None, Some(target.window_id))
                        .await?;
                    continue;
                }
            }
            let (message, observed) = result?;
            return Ok(decision::Decision::Computer(Outcome {
                target,
                message,
                observed,
                actions,
            }));
        }
    }
    .await;
    agent.recycle_visual_session_in_background();
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_interjections_never_stop_the_running_task() {
        assert_eq!(
            interjection(
                r#"{"app":"Chrome","launch":true,"goal":"搜索 dcc mcp","ask":""}"#,
                Some("maya.exe")
            ),
            Interjection::Tasks(vec![tr!(
                "computer.interjection_task",
                app = "Chrome",
                goal = "搜索 dcc mcp"
            )])
        );
        assert_eq!(
            interjection(
                r#"{"app":"","launch":false,"goal":"","ask":"Maya 还在加载插件，稍等"}"#,
                Some("maya.exe")
            ),
            Interjection::Reply("Maya 还在加载插件，稍等".into())
        );
        assert_eq!(
            interjection(
                r#"{"app":"Maya","launch":false,"goal":"关闭 Maya","ask":""}"#,
                Some("maya.exe")
            ),
            Interjection::Tasks(vec!["关闭 Maya".into()])
        );
        // Compound multi-app proposal with app empty must NOT amend Maya's goal.
        let compound = r#"{"app":"","launch":false,"goal":"然后打开blender创建10个随机小球，再打开UE，再用Chrome搜索dccm视频","ask":""}"#;
        assert!(!accepts_update(compound, Some("maya.exe")));
        assert_eq!(
            interjection(compound, Some("maya.exe")),
            Interjection::NeedsSplit(
                "然后打开blender创建10个随机小球，再打开UE，再用Chrome搜索dccm视频".into()
            )
        );
        // Explicit tasks array splits cleanly without amending.
        let explicit_tasks = r#"{"mode":"enqueue","tasks":[{"app":"Blender","launch":true,"goal":"创建10个随机小球"},{"app":"Chrome","launch":true,"goal":"搜索dccm视频"}]}"#;
        assert!(!accepts_update(explicit_tasks, Some("maya.exe")));
        assert_eq!(
            interjection(explicit_tasks, Some("maya.exe")),
            Interjection::Tasks(vec![
                tr!(
                    "computer.interjection_task",
                    app = "Blender",
                    goal = "创建10个随机小球"
                ),
                tr!(
                    "computer.interjection_task",
                    app = "Chrome",
                    goal = "搜索dccm视频"
                ),
            ])
        );
        // Same-app amendment still passes accepts_update.
        assert!(accepts_update(
            r#"{"app":"","launch":false,"goal":"把小球改成红色的","ask":""}"#,
            Some("maya.exe")
        ));
        // Natural-prose fallback becomes a Reply instead of being silently dropped.
        assert_eq!(
            interjection("没有卡住，正在按步骤创建", Some("maya.exe")),
            Interjection::Reply("没有卡住，正在按步骤创建".into())
        );
        assert_eq!(
            interjection("{broken json", Some("maya.exe")),
            Interjection::Ignore
        );
    }

    #[test]
    fn focus_recovery_tells_the_model_whether_input_may_have_landed() {
        assert!(focus_recovery_note(false).contains("nothing was sent"));
        assert!(focus_recovery_note(true).contains("Re-verify"));
        let unsent = anyhow::Error::from(cua::FocusLeft::default());
        assert!(
            !unsent
                .downcast_ref::<cua::FocusLeft>()
                .unwrap()
                .input_maybe_sent
        );
    }

    #[test]
    fn speech_punctuation_never_changes_literal_values_or_drops_a_suffix() {
        assert_eq!(
            literal_prefix("把标题填成“白云”。", "白云"),
            Some("把标题填成")
        );
        assert_eq!(literal_prefix("把标题填成白云", "白云"), Some("把标题填成"));
        assert!(literal_prefix("把标题填成“白云”然后发送", "白云").is_none());
        assert!(literal_prefix("把标题填成“白云」", "白云").is_none());
        assert!(literal_prefix("把标题填成蓝天", "白云").is_none());
    }
    #[test]
    fn only_the_complete_agent_selected_literal_can_skip_a_second_model_call() {
        let input = |query: &str, label: &str, value: &str| Goal::VisualCall {
            text: query.into(),
            route: json!({
                "app":"","goal":query,"edit":{"label":label,"value":value,"complete":true}
            })
            .to_string(),
        };
        assert_eq!(
            spoken_edit(&input("把项目名称改为晚霞", "项目名称", "晚霞")).is_some(),
            cfg!(windows)
        );
        assert!(spoken_edit(&input("把项目名称改为晚霞", "项目名称", "白云")).is_none());
        assert!(spoken_edit(&input("把密码改为晚霞", "密码", "晚霞")).is_none());
        assert!(spoken_edit(&input("填标题晚霞然后关闭窗口", "标题", "晚霞")).is_none());
        assert!(spoken_edit(&Goal::Text("把项目名称改为晚霞".into())).is_none());
    }
    #[test]
    fn additional_speech_preserves_the_complete_task_and_expires_with_it() {
        let input = Updates::default();
        let mut goal = "打开我的画布".to_owned();
        input.add("在里面放三个不同位置的小球").unwrap();
        assert!(input.merge(&mut goal));
        assert_eq!(goal, "打开我的画布\n在里面放三个不同位置的小球");
        assert!(!input.merge(&mut goal));
        input.add("现在暂停").unwrap();
        let mut replacement = "另一条指令".to_owned();
        assert!(!Updates::default().merge(&mut replacement));
        assert_eq!(replacement, "另一条指令");
    }

    #[test]
    fn final_observation_cannot_drop_an_admitted_update() {
        let input = Updates::default();
        let mut goal = String::from("first");
        input.add("second").unwrap();
        assert!(!input.seal_if_idle());
        assert!(input.merge(&mut goal));
        assert_eq!(goal, "first\nsecond");
        assert!(input.seal_if_idle());
        assert!(input.add("too late").is_err());
    }
    #[test]
    fn stop_and_caller_exit_revoke_future_dispatches() {
        let (tx, rx) = watch::channel(Mode::Listen);
        assert!(running(&rx).is_ok());
        tx.send(Mode::Stop).unwrap();
        assert!(running(&rx).is_err());
        drop(tx);
        assert!(running(&rx).is_err());
    }

    #[tokio::test]
    async fn input_window_awaits_synchronous_yield_ack_with_live_rect() {
        let updates = Updates::default();
        let ack_updates = updates.clone();
        let seen = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let seen_cb = seen.clone();
        let emit: Emit = Arc::new(move |val| {
            seen_cb.lock().unwrap().push(val.clone());
            if val["op"] == "computer_yield" && val["active"] == true {
                let seq = val["seq"].as_u64().unwrap();
                let u = ack_updates.clone();
                tokio::spawn(async move {
                    sleep(Duration::from_millis(5)).await;
                    u.acknowledge_yield(seq, true);
                });
            }
        });
        let guard = InputWindow::acquire(&emit, &updates, Some([10, 20, 1280, 720]), None, false)
            .await
            .unwrap();
        assert_eq!(updates.yield_done.load(Ordering::Acquire), 1);
        drop(guard);
        let events = seen.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["active"], true);
        assert_eq!(events[0]["rect"], json!([10, 20, 1280, 720]));
        assert_eq!(events[1]["active"], false);
    }

    #[tokio::test]
    async fn input_window_times_out_and_releases_when_yield_ack_missing() {
        let updates = Updates::default();
        let seen = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let seen_cb = seen.clone();
        let emit: Emit = Arc::new(move |val| {
            seen_cb.lock().unwrap().push(val);
        });
        let result =
            InputWindow::acquire(&emit, &updates, Some([0, 0, 800, 600]), None, false).await;
        assert!(result.is_err());
        let events = seen.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["active"], true);
        assert_eq!(events[1]["active"], false);
    }

    #[test]
    fn stale_view_reason_checks_surface_for_post_step_burst_frames() {
        assert_eq!(
            stale_view_reason(true, true, true, true),
            Some("stale_goal")
        );
        assert_eq!(
            stale_view_reason(false, false, false, false),
            Some("stale_window")
        );
        assert_eq!(
            stale_view_reason(false, true, false, true),
            Some("stale_pixels")
        );
        assert_eq!(stale_view_reason(false, true, false, false), None);
        assert_eq!(stale_view_reason(false, true, true, true), None);
    }

    #[tokio::test]
    async fn a_second_utterance_invalidates_a_pending_step_until_its_own_receipt() {
        let input = Updates::default();
        let mut goal = "打开画布".to_owned();
        let (tx, mut rx) = watch::channel(Mode::Listen);
        input.hold();
        assert!(input.merge(&mut goal));
        assert!(
            tokio::time::timeout(Duration::from_millis(8), input.wait(&mut rx))
                .await
                .is_err()
        );
        input.accept("画三个圆").unwrap();
        input.wait(&mut rx).await.unwrap();
        assert!(input.merge(&mut goal));
        assert_eq!(goal, "打开画布\n画三个圆");
        input.hold();
        tx.send(Mode::Stop).unwrap();
        assert!(input.wait(&mut rx).await.is_err());
    }

    #[test]
    fn fast_route_local_skips_route_llm_for_explicit_apps_and_active_actions() {
        let blender = Target {
            pid: 101,
            window_id: 202,
            title: "Blender 4.3".into(),
            app_name: "blender.exe".into(),
            class_name: String::new(),
            owner_window_id: None,
            bounds: None,
            is_foreground: true,
            minimized: false,
        };
        let open_new = fast_route_local(
            "打开 Maya 创建三个小球",
            std::slice::from_ref(&blender),
            Some((101, 202)),
        )
        .expect("explicit launch");
        assert_eq!(open_new.app, "maya");
        assert!(open_new.launch);
        assert_eq!(open_new.goal, "打开 Maya 创建三个小球");

        let open_existing = fast_route_local(
            "打开 Blender 创建十个小球",
            std::slice::from_ref(&blender),
            Some((101, 202)),
        )
        .expect("already open");
        assert_eq!(open_existing.app, "blender");
        assert!(!open_existing.launch);

        let in_current = fast_route_local(
            "创建三个水滴小球",
            std::slice::from_ref(&blender),
            Some((101, 202)),
        )
        .expect("current foreground action");
        assert_eq!(in_current.app, "");
        assert!(!in_current.launch);

        // Pure questions must still go through the planner LLM.
        assert!(fast_route_local("这是什么软件？", &[blender], Some((101, 202))).is_none());
    }

    #[test]
    fn fast_route_local_emits_catalog_name_for_3ds_max() {
        let launch_max = fast_route_local("打开 3ds Max", &[], None).expect("launch 3ds Max");
        assert_eq!(launch_max.app, "3ds Max");
        assert!(launch_max.launch);

        let running_max = Target {
            pid: 303,
            window_id: 404,
            title: "3ds Max 2027".into(),
            app_name: "3dsmax.exe".into(),
            class_name: String::new(),
            owner_window_id: None,
            bounds: None,
            is_foreground: true,
            minimized: false,
        };
        let existing_max = fast_route_local("打开 3ds Max", &[running_max], Some((303, 404)))
            .expect("already open 3ds Max");
        assert_eq!(existing_max.app, "3ds Max");
        assert!(!existing_max.launch);
    }

    #[test]
    fn pacing_profiles_parse_and_hold_durations() {
        assert_eq!(Pacing::parse("fast"), Pacing::Fast);
        assert_eq!(Pacing::parse("BALANCED"), Pacing::Balanced);
        assert_eq!(Pacing::parse("deliberate"), Pacing::Deliberate);
        assert_eq!(Pacing::parse("slow"), Pacing::Deliberate);
        assert_eq!(Pacing::parse("unknown"), Pacing::Fast);

        assert_eq!(Pacing::Fast.preview_hold(0), Duration::ZERO);
        assert_eq!(Pacing::Fast.preview_hold(2), Duration::ZERO);
        assert_eq!(Pacing::Balanced.preview_hold(0), Duration::from_millis(60));
        assert_eq!(Pacing::Balanced.preview_hold(1), Duration::from_millis(30));
        assert_eq!(
            Pacing::Deliberate.preview_hold(0),
            Duration::from_millis(160)
        );
        assert_eq!(
            Pacing::Deliberate.preview_hold(1),
            Duration::from_millis(90)
        );
    }

    #[test]
    fn wait_poll_schedule_is_progressive() {
        assert!(WAIT_POLL_MS[0] <= 200);
        for pair in WAIT_POLL_MS.windows(2) {
            assert!(pair[0] <= pair[1]);
        }
        let total_ms: u64 = WAIT_POLL_MS.iter().sum();
        assert!(total_ms >= 3000);
    }

    #[test]
    fn observe_only_blocks_mutating_steps_but_allows_read_only_steps() {
        assert!(observe_only_blocks_step(
            true,
            &Step::Click {
                point: [100, 100],
                modifiers: vec![],
            }
        ));
        assert!(observe_only_blocks_step(
            true,
            &Step::Press {
                keys: "Up".into(),
                duration_ms: None,
            }
        ));
        assert!(observe_only_blocks_step(
            true,
            &Step::Type { text: "hi".into() }
        ));
        assert!(!observe_only_blocks_step(
            false,
            &Step::Click {
                point: [100, 100],
                modifiers: vec![],
            }
        ));
        assert!(!observe_only_blocks_step(
            true,
            &Step::Reply {
                message: "tip".into(),
                continue_task: true,
            }
        ));
        assert!(!observe_only_blocks_step(
            true,
            &Step::Done {
                evidence: "ok".into(),
            }
        ));
        assert!(!observe_only_blocks_step(
            true,
            &Step::Zoom {
                rect: [100, 100, 500, 500],
            }
        ));
        assert!(!observe_only_blocks_step(
            true,
            &Step::LockRoi {
                rect: [100, 100, 500, 500],
            }
        ));
        assert!(!observe_only_blocks_step(true, &Step::ClearRoi));
    }

    #[test]
    fn classify_select_route_preserves_schedule_and_observe_only() {
        let sched = crate::duplex::TurnDecision {
            kind: crate::duplex::DuplexKind::Schedule,
            schedule: Some(crate::duplex::ScheduleIntent {
                op: "create".into(),
                kind: "remind".into(),
                delay_seconds: Some(600),
                title: "Drink water".into(),
                prompt: "Drink water".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        match classify_select_route(sched, "remind me in 10 minutes".into(), None) {
            ClassifiedRoute::Immediate(SelectRoute::Schedule { decision, raw }) => {
                assert_eq!(raw, "remind me in 10 minutes");
                assert_eq!(decision.schedule.unwrap().delay_seconds, Some(600));
            }
            _ => panic!("expected SelectRoute::Schedule"),
        }

        let coach = crate::duplex::TurnDecision {
            kind: crate::duplex::DuplexKind::Execute,
            observe_only: true,
            goal: "advise only".into(),
            ..Default::default()
        };
        match classify_select_route(coach, "coach me".into(), None) {
            ClassifiedRoute::Target {
                goal, observe_only, ..
            } => {
                assert_eq!(goal, "advise only");
                assert!(observe_only);
            }
            _ => panic!("expected ClassifiedRoute::Target"),
        }
    }

    #[test]
    fn classify_select_route_preserves_mixed_reminder() {
        let mixed = crate::duplex::TurnDecision {
            kind: crate::duplex::DuplexKind::Execute,
            goal: "export current scene".into(),
            observe_only: true,
            schedule: Some(crate::duplex::ScheduleIntent {
                op: "create".into(),
                kind: "remind".into(),
                delay_seconds: Some(300),
                title: "Stand up".into(),
                prompt: "Stand up".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(mixed.has_mixed_reminder());
        match classify_select_route(
            mixed,
            "export scene and remind me in 5 minutes".into(),
            None,
        ) {
            ClassifiedRoute::Immediate(SelectRoute::Schedule { decision, raw }) => {
                assert_eq!(raw, "export scene and remind me in 5 minutes");
                assert_eq!(decision.goal, "export current scene");
                assert!(decision.observe_only);
                assert_eq!(decision.schedule.unwrap().delay_seconds, Some(300));
            }
            _ => panic!("expected SelectRoute::Schedule for mixed reminder"),
        }
    }

    #[test]
    fn visual_turn_prompt_sends_opening_once_and_compact_delta_afterward() {
        let opening = build_visual_turn_prompt(
            true,
            1,
            "Blender",
            "Create 10 spheres",
            true,
            &[],
            None,
            Some("User's custom instructions:\nPrefer meters"),
            [1280, 720],
            42,
            99,
            0.15,
            0.2,
            None,
            200,
            false,
            0,
        )
        .unwrap();
        assert!(opening.contains("COMPUTER_USE."));
        assert!(opening.contains("Prefer meters"));
        assert!(opening.contains("Create 10 spheres"));

        // Subsequent turn on the same stateful lane omits compact::STEPS, custom
        // instructions, and unchanged goal, sending only delta telemetry + Last.
        let delta = build_visual_turn_prompt(
            false,
            2,
            "Blender",
            "Create 10 spheres",
            false,
            &["Step 1: deleted cube.".into()],
            None,
            None,
            [1280, 720],
            42,
            99,
            2.35,
            2.4,
            Some(1.85),
            2400,
            false,
            1,
        )
        .unwrap();
        assert!(!delta.contains("COMPUTER_USE."));
        assert!(!delta.contains("Create 10 spheres"));
        assert!(delta.contains("Turn 2. Image: 1280x720 px"));
        assert!(delta.contains("rtt=1.85s"));
        assert!(delta.contains("Step 1: deleted cube."));
        assert!(delta.len() < opening.len() / 5);

        // Rollover into fresh peer lane carries concise Checkpoint + Opening.
        let rollover = build_visual_turn_prompt(
            true,
            11,
            "Blender",
            "Create 10 spheres",
            true,
            &["Step 10: placed sphere 6.".into()],
            Some("working_note=6/10 spheres placed; confirmed_actions=10"),
            None,
            [1280, 720],
            42,
            99,
            18.4,
            18.5,
            Some(1.62),
            18500,
            false,
            10,
        )
        .unwrap();
        assert!(rollover.contains("COMPUTER_USE."));
        assert!(rollover.contains("Checkpoint: working_note=6/10 spheres placed"));
        assert!(rollover.contains("Step 10: placed sphere 6."));

        // Attached filmstrip height reports true composite JPEG height while bounding
        // interactive coordinates strictly inside the top main frame (`y:0..719`).
        let with_strip = build_visual_turn_prompt_with_jpeg_height(
            false,
            3,
            "Chrome",
            "Bridge gap",
            false,
            &[],
            None,
            None,
            [1280, 720],
            936,
            42,
            99,
            3.1,
            3.2,
            Some(1.5),
            3200,
            true,
            2,
        )
        .unwrap();
        assert!(with_strip.contains("Image: 1280x936 px"));
        assert!(with_strip.contains("y:0..719"));
        assert!(with_strip.contains("y:720..935"));
    }

    use rstest::rstest;

    #[rstest]
    #[case::opening_browser(true, "chrome.exe", "Search docs and summarize", false)]
    #[case::opening_wechat(true, "Weixin.exe", "Open settings and toggle dark mode", false)]
    #[case::opening_live_viewport(true, "blender.exe", "Orbit viewport smoothly", true)]
    #[case::delta_turn(false, "QiDian.exe", "Send reply to customer", false)]
    fn prompts_remain_domain_neutral_with_zero_benchmark_or_app_hardcoding(
        #[case] is_opening: bool,
        #[case] app_name: &str,
        #[case] goal: &str,
        #[case] live_surface: bool,
    ) {
        let prompt = build_visual_turn_prompt(
            is_opening,
            1,
            app_name,
            goal,
            true,
            &[],
            None,
            None,
            [1280, 800],
            500,
            900,
            0.1,
            0.15,
            Some(0.8),
            150,
            live_surface,
            0,
        )
        .unwrap();
        let lower = prompt.to_lowercase();
        for forbidden in [
            "flowerpot",
            "penguin",
            "icicle",
            "foley",
            "echo-bar",
            "腕部相机",
            "小诺",
            "三仙",
            "youtube",
            "bilibili",
        ] {
            assert!(
                !lower.contains(forbidden),
                "prompt leaked hardcoded domain token `{forbidden}`:\n{prompt}"
            );
        }
    }

    #[rstest]
    #[case::click_then_type(
        Some(Step::Click { point: [120, 64], modifiers: vec![] }),
        Step::Type { text: "文件传输助手".into() },
        90
    )]
    #[case::shortcut_then_type(
        Some(Step::Press { keys: "Ctrl+F".into(), duration_ms: None }),
        Step::Type { text: "Alice".into() },
        240
    )]
    #[case::command_palette_then_type(
        Some(Step::Press { keys: "Ctrl+Shift+P".into(), duration_ms: None }),
        Step::Type { text: "Preferences: Open Settings".into() },
        240
    )]
    #[case::type_then_enter_commits_dropdown(
        Some(Step::Type { text: "文件传输助手".into() }),
        Step::Press { keys: "Enter".into(), duration_ms: None },
        220
    )]
    #[case::type_then_ctrl_enter_sends(
        Some(Step::Type { text: "你好".into() }),
        Step::Press { keys: "Ctrl+Enter".into(), duration_ms: None },
        220
    )]
    #[case::click_then_click_zero_delay(
        Some(Step::Click { point: [100, 100], modifiers: vec![] }),
        Step::Click { point: [200, 200], modifiers: vec![] },
        0
    )]
    fn burst_inter_step_settle_paces_focus_and_im_search_dropdowns(
        #[case] prev: Option<Step>,
        #[case] curr: Step,
        #[case] expected_ms: u64,
    ) {
        assert_eq!(
            burst_inter_step_settle(prev.as_ref(), &curr),
            Duration::from_millis(expected_ms)
        );
    }

    #[rstest]
    #[case::draft_prefix_stops_cleanly_before_review_send(
        r#"R click 500 820 "聚焦输入框" ; R type "下午三点评审" "输入草稿" ; V key Enter "发送消息""#,
        2,
        1
    )]
    #[case::leading_review_step_isolates_for_safety_gate(
        r#"V click 910 820 "确认外部发送" ; R wait 500 "等待回执""#,
        1,
        1
    )]
    #[case::routine_im_search_and_send_runs_full_burst(
        r#"R key "Ctrl+F" "搜索" ; R type "文件传输助手" "输入联系人" ; R key Enter "打开会话""#,
        3,
        0
    )]
    fn parse_plan_bounded_handles_im_bursts_and_review_boundaries_without_crashing(
        #[case] raw_line: &str,
        #[case] expected_kept: usize,
        #[case] expected_dropped: usize,
    ) {
        let (plan, dropped) = compact::parse_plan_bounded(raw_line).unwrap();
        assert_eq!(plan.len(), expected_kept);
        assert_eq!(dropped, expected_dropped);
    }
}
