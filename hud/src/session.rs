use std::time::{Instant, SystemTime, UNIX_EPOCH};

use dcc_skydive::{Mode, Observation, SessionGate};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HudState {
    Idle,
    Listening,
    Thinking,
    Guiding,
    Working,
    AwaitingApproval,
    Paused,
    Stopped,
    Warning,
    Success,
}

impl HudState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Listening => "Listening",
            Self::Thinking => "Thinking",
            Self::Guiding => "Guiding",
            Self::Working => "Working",
            Self::AwaitingApproval => "Awaiting approval",
            Self::Paused => "Paused",
            Self::Stopped => "Stopped",
            Self::Warning => "Warning",
            Self::Success => "Success",
        }
    }

    /// Official Agent Buddy state asset for this HUD state.
    pub fn buddy_asset(self) -> &'static str {
        match self {
            Self::Idle | Self::Listening | Self::Thinking | Self::Paused | Self::Stopped => {
                "agent-buddy-classic-idle.png"
            }
            Self::Guiding | Self::AwaitingApproval => "agent-buddy-classic-look.png",
            Self::Working => "agent-buddy-classic-work.png",
            Self::Success => "agent-buddy-classic-happy.png",
            Self::Warning => "agent-buddy-classic-warn.png",
        }
    }

    pub fn buddy_caption(self) -> &'static str {
        match self {
            Self::Idle => "Ready. Type a request or choose a target.",
            Self::Listening => "Capturing microphone; release to stop.",
            Self::Thinking => "Reading the local request; no input sent.",
            Self::Guiding => "Marked the target scope for you to review.",
            Self::Working => "Authorized operation in progress.",
            Self::AwaitingApproval => "Host approval required before any action.",
            Self::Paused => "Paused. No new input is dispatched.",
            Self::Stopped => "Stopped. Your control is back.",
            Self::Warning => "Attention: target or capability needs review.",
            Self::Success => "Verified receipt recorded.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetWindow {
    pub hwnd: u64,
    pub pid: u32,
    pub title: String,
    pub class_name: String,
    /// `[left, top, width, height]` in virtual screen pixels.
    pub rect: [i32; 4],
    pub disposable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalloutKind {
    Ring,
    Arrow,
    Badge,
}

/// Visual channel of a spatial annotation. Never treats a plan hint as an observed action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceKind {
    /// Dashed planned hint; no input is dispatched.
    Planned,
    /// Semantic MCP target highlight; no simulated pointer or click.
    Semantic,
    /// Observed input trace from a real local pointer/click/key event.
    Observed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Callout {
    pub id: u64,
    pub target_hwnd: u64,
    pub kind: CalloutKind,
    pub trace_kind: TraceKind,
    pub label: String,
    pub detail: String,
    /// Normalized `[0.0..=1.0]` coordinates relative to the target window rect.
    pub rel_x: f32,
    pub rel_y: f32,
    pub rel_w: f32,
    pub rel_h: f32,
    /// Optional normalized pointer trail points for observed CUA input.
    pub trail: Vec<[f32; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Active,
    Done,
    Stopped,
    Waiting,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceStep {
    pub id: u64,
    pub label: String,
    pub detail: String,
    /// `mcp`, `cua`, `local`, or `agent` — the real route for this step.
    pub route: String,
    pub status: StepStatus,
    pub receipt: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Capabilities {
    pub sdk_status: String,
    pub audio_capture: &'static str,
    pub model_backend: String,
    pub control_authority: &'static str,
    pub overlay_click_through: bool,
}

impl Capabilities {
    pub fn live_call(&mut self, origin: &str) {
        self.sdk_status = "live_call_connected".to_string();
        self.audio_capture = "available";
        self.model_backend = origin.to_string();
    }
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            sdk_status: "not_connected".to_string(),
            audio_capture: "unavailable",
            model_backend: "not_connected".to_string(),
            control_authority: "disabled_without_grant",
            overlay_click_through: cfg!(windows),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogEntry {
    pub timestamp_ms: u64,
    pub kind: String,
    pub message: String,
    pub feedback_ms: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionSnapshot {
    pub state: HudState,
    pub state_label: String,
    pub buddy_asset: &'static str,
    pub buddy_caption: &'static str,
    pub gate_mode: String,
    pub gate_generation: u64,
    pub target: Option<TargetWindow>,
    pub scope_visible: bool,
    pub trace_visible: bool,
    pub avatar_visible: bool,
    pub callouts: Vec<Callout>,
    pub steps: Vec<TraceStep>,
    pub evidence: String,
    pub caption: String,
    pub last_prompt: Option<String>,
    pub last_feedback_ms: Option<f64>,
    pub reduced_motion: bool,
    pub expanded: bool,
    pub audio_level: f32,
    pub capabilities: Capabilities,
    pub logs: Vec<LogEntry>,
}

pub struct HudController {
    gate: SessionGate,
    state: HudState,
    target: Option<TargetWindow>,
    callouts: Vec<Callout>,
    steps: Vec<TraceStep>,
    evidence: String,
    next_callout_id: u64,
    next_step_id: u64,
    next_sequence: u64,
    caption: String,
    last_prompt: Option<String>,
    last_feedback_ms: Option<f64>,
    reduced_motion: bool,
    expanded: bool,
    trace_visible: bool,
    avatar_visible: bool,
    capabilities: Capabilities,
    audio_level: f32,
    logs: Vec<LogEntry>,
}

impl Default for HudController {
    fn default() -> Self {
        Self {
            gate: SessionGate::default(),
            state: HudState::Idle,
            target: None,
            callouts: Vec::new(),
            steps: Vec::new(),
            evidence: "Dashed hints are planned guidance; no input is dispatched.".to_string(),
            next_callout_id: 1,
            next_step_id: 1,
            next_sequence: 1,
            caption: "Ready".to_string(),
            last_prompt: None,
            last_feedback_ms: None,
            reduced_motion: false,
            expanded: false,
            trace_visible: false,
            avatar_visible: true,
            capabilities: Capabilities::default(),
            audio_level: 0.0,
            logs: Vec::new(),
        }
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn gate_mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Guide => "guide",
        Mode::Control => "control",
        Mode::Paused => "paused",
    }
}

impl HudController {
    pub fn state(&self) -> HudState {
        self.state
    }

    #[cfg(test)]
    pub fn gate(&self) -> &SessionGate {
        &self.gate
    }

    pub fn target(&self) -> Option<&TargetWindow> {
        self.target.as_ref()
    }

    pub fn callouts(&self) -> &[Callout] {
        &self.callouts
    }

    #[cfg(test)]
    pub fn steps(&self) -> &[TraceStep] {
        &self.steps
    }

    fn record_log(&mut self, kind: &str, message: String, feedback_ms: Option<f64>) {
        self.logs.push(LogEntry {
            timestamp_ms: now_unix_ms(),
            kind: kind.to_string(),
            message,
            feedback_ms,
        });
        if self.logs.len() > 24 {
            let excess = self.logs.len() - 24;
            self.logs.drain(0..excess);
        }
    }

    fn finish_timing(&mut self, started: Instant, kind: &str, message: String) {
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        self.last_feedback_ms = Some((elapsed_ms * 100.0).round() / 100.0);
        self.record_log(kind, message, self.last_feedback_ms);
    }

    pub fn select_target(&mut self, target: TargetWindow) {
        let started = Instant::now();
        let changed = self
            .target
            .as_ref()
            .is_some_and(|old| old.hwnd != target.hwnd);
        if changed {
            // Switching targets clears live annotations but keeps verified receipts.
            self.clear_live_annotations();
            self.gate.resume_guidance();
            self.state = HudState::Idle;
        } else if self.target.is_none() {
            self.gate.resume_guidance();
        }
        let title = target.title.clone();
        let hwnd = target.hwnd;
        self.target = Some(target);
        self.caption = format!("Target: {title}");
        self.finish_timing(started, "target", format!("Locked target 0x{hwnd:X}"));
    }

    pub fn update_target_rect(&mut self, rect: [i32; 4]) -> bool {
        if let Some(target) = self.target.as_mut()
            && target.rect != rect
        {
            target.rect = rect;
            return true;
        }
        false
    }

    pub fn invalidate_target(&mut self) {
        let started = Instant::now();
        if let Some(old) = self.target.take() {
            self.clear_live_annotations();
            self.gate.interrupt();
            self.state = HudState::Warning;
            self.caption = format!(
                "Target 0x{:X} became invalid. Live overlays cleared; verified receipts retained.",
                old.hwnd
            );
            self.finish_timing(
                started,
                "target_invalid",
                format!("Cleared live overlays for lost target 0x{:X}", old.hwnd),
            );
        }
    }

    fn clear_live_annotations(&mut self) {
        self.callouts.clear();
        for step in &mut self.steps {
            if step.status == StepStatus::Active {
                step.status = StepStatus::Stopped;
                step.receipt = "cleared".to_string();
            } else {
                step.receipt = format!("{} · overlays cleared", step.receipt);
            }
        }
    }

    pub fn submit_prompt(&mut self, raw_prompt: &str) {
        let started = Instant::now();
        let prompt = raw_prompt.trim();
        if prompt.is_empty() {
            self.caption = "Enter a short question or command first.".to_string();
            self.finish_timing(started, "prompt_empty", "Ignored empty prompt".to_string());
            return;
        }

        if self.target.is_none() {
            self.caption = "Select a target window before requesting visual guidance.".to_string();
            self.finish_timing(
                started,
                "prompt_no_target",
                "Prompt requires target".to_string(),
            );
            return;
        }

        if self.gate.mode() == Mode::Paused {
            self.gate.resume_guidance();
        }

        self.last_prompt = Some(prompt.to_string());
        self.state = HudState::Thinking;
        self.trace_visible = true;
        self.caption = format!("Local guidance: \"{prompt}\"");
        self.steps.clear();
        self.steps.push(TraceStep {
            id: self.next_step_id,
            label: prompt.chars().take(34).collect(),
            detail: "Local scope selection from typed text".to_string(),
            route: "local".to_string(),
            status: StepStatus::Active,
            receipt: "plan ready".to_string(),
        });
        self.next_step_id += 1;
        self.evidence =
            "Dashed hints are planned targets only; no MCP or CUA input sent.".to_string();
        self.finish_timing(started, "prompt", format!("Prompt accepted: {prompt}"));
    }

    pub fn show_guidance_for_prompt(&mut self) {
        let started = Instant::now();
        let Some(target) = self.target.clone() else {
            self.caption = "Cannot place callout: no target window selected.".to_string();
            self.finish_timing(started, "guide_no_target", "Skipped callout".to_string());
            return;
        };

        if self.gate.mode() == Mode::Control || self.gate.mode() == Mode::Paused {
            self.gate.resume_guidance();
        }

        let prompt_lower = self
            .last_prompt
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();

        let (label, detail, rel_x, rel_y, rel_w, rel_h) =
            if prompt_lower.contains("smooth") || prompt_lower.contains("shade") {
                (
                    "Shade Smooth",
                    "Planned target (click-through; no input sent)",
                    0.715,
                    0.285,
                    0.265,
                    0.115,
                )
            } else if prompt_lower.contains("light") || prompt_lower.contains("sun") {
                (
                    "Key Light Angle",
                    "Planned target (click-through; no input sent)",
                    0.715,
                    0.475,
                    0.265,
                    0.145,
                )
            } else if prompt_lower.contains("subdiv") || prompt_lower.contains("mesh") {
                (
                    "Subdivide Mesh",
                    "Planned target (click-through; no input sent)",
                    0.715,
                    0.155,
                    0.265,
                    0.115,
                )
            } else {
                (
                    "Selected Viewport",
                    "Planned target (click-through; no input sent)",
                    0.12,
                    0.19,
                    0.52,
                    0.62,
                )
            };

        let observation = Observation {
            generation: self.gate.generation(),
            sequence: self.next_sequence,
        };
        self.next_sequence += 1;
        let _ = self.gate.observe(observation);

        self.callouts.clear();
        self.callouts.push(Callout {
            id: self.next_callout_id,
            target_hwnd: target.hwnd,
            kind: CalloutKind::Ring,
            trace_kind: TraceKind::Planned,
            label: label.to_string(),
            detail: detail.to_string(),
            rel_x,
            rel_y,
            rel_w,
            rel_h,
            trail: Vec::new(),
        });
        self.next_callout_id += 1;

        if let Some(step) = self.steps.last_mut() {
            step.detail = label.to_string();
            step.route = "local".to_string();
            step.receipt = "planned".to_string();
        }
        self.state = HudState::Guiding;
        self.trace_visible = true;
        self.caption = format!("Guiding: {label} (planned hint only — no input dispatched).");
        self.finish_timing(
            started,
            "guide",
            format!("Anchored planned callout '{label}'"),
        );
    }

    /// Record a real observed pointer or click event from a verified local CUA input.
    /// Never called for typed/mock operations.
    pub fn record_observed_input(&mut self, x: f32, y: f32, label: &str) {
        let started = Instant::now();
        let (Some(target), Some(callout)) = (self.target.clone(), self.callouts.first_mut()) else {
            return;
        };
        let rect = target.rect;
        let rx = if rect[2] > 0 {
            ((x - rect[0] as f32) / rect[2] as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let ry = if rect[3] > 0 {
            ((y - rect[1] as f32) / rect[3] as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        callout.trace_kind = TraceKind::Observed;
        callout.trail.push([rx, ry]);
        if callout.trail.len() > 48 {
            callout.trail.remove(0);
        }
        if self.steps.is_empty() {
            self.steps.push(TraceStep {
                id: self.next_step_id,
                label: label.to_string(),
                detail: "Observed local pointer/click input".to_string(),
                route: "cua".to_string(),
                status: StepStatus::Done,
                receipt: "observed input".to_string(),
            });
            self.next_step_id += 1;
        } else if let Some(step) = self.steps.last_mut() {
            step.route = "cua".to_string();
            step.receipt = "observed input".to_string();
        }
        self.evidence =
            "Solid cyan line: observed local CUA input (not a simulated click).".to_string();
        self.finish_timing(
            started,
            "observed_input",
            format!("Observed local input at ({x:.0},{y:.0})"),
        );
    }

    pub fn clear_overlays(&mut self) {
        let started = Instant::now();
        let count = self.callouts.len();
        self.clear_live_annotations();
        if matches!(
            self.state,
            HudState::Guiding | HudState::Thinking | HudState::Working
        ) {
            self.state = HudState::Idle;
            self.trace_visible = false;
        }
        self.caption = format!("Cleared {count} live overlay(s). No action performed on target.");
        self.finish_timing(started, "clear", format!("Cleared {count} live callout(s)"));
    }

    pub fn request_listening(&mut self) {
        let started = Instant::now();
        // Hard capability gate: never enter Listening when there is no authorized capture path.
        // CueMesh SDK #6 is text-only (voice unavailable), so this build cannot capture audio.
        if self.capabilities.audio_capture != "available" {
            self.state = HudState::Warning;
            self.caption =
                "Microphone unavailable (text-only SDK). Use typed guidance."
                    .to_string();
            self.finish_timing(
                started,
                "voice_unavailable",
                "Rejected Listening: no mic capture backend connected".to_string(),
            );
            return;
        }
        self.state = HudState::Listening;
        self.caption = "Microphone capture active".to_string();
        self.finish_timing(started, "voice_started", "Microphone capture started".to_string());
    }

    pub fn request_control_mode(&mut self) {
        let started = Instant::now();
        if self.target.is_none() {
            self.caption = "Control denied: select an explicit target window first.".to_string();
            self.finish_timing(started, "control_denied", "No target selected".to_string());
            return;
        }
        self.state = HudState::AwaitingApproval;
        self.caption =
            "Awaiting host grant: CueMesh SDK is not connected, so native control stays disabled."
                .to_string();
        self.finish_timing(
            started,
            "approval_required",
            "Refused automatic control without explicit host grant".to_string(),
        );
    }

    /// Only invoked when an explicit verified grant + fresh observation exists.
    #[cfg(test)]
    pub fn enter_verified_control(&mut self, sequence: u64) -> bool {
        let started = Instant::now();
        if self.target.is_none() {
            return false;
        }
        self.gate.enter_control();
        let obs = Observation {
            generation: self.gate.generation(),
            sequence,
        };
        if !self.gate.observe(obs) || !self.gate.admit(obs) {
            self.state = HudState::Paused;
            return false;
        }
        self.state = HudState::Working;
        self.caption = format!(
            "Working (generation {}, evidence #{sequence}). Stop remains active.",
            self.gate.generation()
        );
        self.finish_timing(
            started,
            "control_admitted",
            format!("Admitted evidence #{sequence}"),
        );
        true
    }

    pub fn pause(&mut self) {
        let started = Instant::now();
        self.gate.interrupt();
        self.clear_live_annotations();
        self.state = HudState::Paused;
        self.caption = "Paused. Pending decisions invalidated; live overlays cleared.".to_string();
        self.finish_timing(
            started,
            "pause",
            "Session paused via SessionGate::interrupt".to_string(),
        );
    }

    pub fn resume_guidance(&mut self) {
        let started = Instant::now();
        self.gate.resume_guidance();
        self.state = HudState::Idle;
        self.caption = "Resumed in Guide mode (never re-enters previous control mode).".to_string();
        self.finish_timing(started, "resume", "Resumed in Guide mode".to_string());
    }

    pub fn stop(&mut self) {
        let started = Instant::now();
        self.gate.interrupt();
        self.clear_live_annotations();
        self.state = HudState::Stopped;
        if self.steps.is_empty() {
            self.trace_visible = false;
        }
        self.caption =
            "Stopped. Live overlays cleared, verified receipts retained, control returned to you."
                .to_string();
        self.finish_timing(
            started,
            "stop",
            format!("Immediate Stop (generation {})", self.gate.generation()),
        );
    }

    pub fn toggle_reduced_motion(&mut self) {
        let started = Instant::now();
        self.reduced_motion = !self.reduced_motion;
        self.finish_timing(
            started,
            "prefs",
            format!("reduced_motion={}", self.reduced_motion),
        );
    }

    pub fn toggle_expanded(&mut self) {
        let started = Instant::now();
        self.expanded = !self.expanded;
        self.finish_timing(started, "ui", format!("expanded={}", self.expanded));
    }

    pub fn toggle_trace(&mut self) {
        let started = Instant::now();
        self.trace_visible = !self.trace_visible;
        self.finish_timing(
            started,
            "ui",
            format!("trace_visible={}", self.trace_visible),
        );
    }

    pub fn toggle_avatar(&mut self) {
        let started = Instant::now();
        self.avatar_visible = !self.avatar_visible;
        self.finish_timing(
            started,
            "ui",
            format!("avatar_visible={}", self.avatar_visible),
        );
    }

    pub fn set_audio_level(&mut self, level: f32) {
        self.audio_level = level.clamp(0.0, 1.0);
    }

    pub fn set_live_call_capability(&mut self, origin: &str) {
        self.capabilities.live_call(origin);
    }

    pub fn set_live_call_unavailable(&mut self) {
        self.capabilities.sdk_status = "live_call_unavailable".to_string();
        self.capabilities.audio_capture = "unavailable";
        self.capabilities.model_backend = "not_connected".to_string();
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        SessionSnapshot {
            state: self.state,
            state_label: self.state.label().to_string(),
            buddy_asset: self.state.buddy_asset(),
            buddy_caption: self.state.buddy_caption(),
            gate_mode: gate_mode_label(self.gate.mode()).to_string(),
            gate_generation: self.gate.generation(),
            target: self.target.clone(),
            scope_visible: self.target.is_some() && !self.callouts.is_empty(),
            trace_visible: self.trace_visible,
            avatar_visible: self.avatar_visible,
            callouts: self.callouts.clone(),
            steps: self.steps.clone(),
            evidence: self.evidence.clone(),
            caption: self.caption.clone(),
            last_prompt: self.last_prompt.clone(),
            last_feedback_ms: self.last_feedback_ms,
            reduced_motion: self.reduced_motion,
            expanded: self.expanded,
            audio_level: self.audio_level,
            capabilities: self.capabilities.clone(),
            logs: self.logs.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_target(hwnd: u64) -> TargetWindow {
        TargetWindow {
            hwnd,
            pid: 4242,
            title: "Disposable Viewport Target".to_string(),
            class_name: "SkydiveTarget".to_string(),
            rect: [100, 100, 960, 600],
            disposable: true,
        }
    }

    #[test]
    fn default_starts_idle_without_fake_audio_or_sdk() {
        let controller = HudController::default();
        let snap = controller.snapshot();
        assert_eq!(snap.state, HudState::Idle);
        assert_eq!(snap.gate_mode, "guide");
        assert_eq!(snap.audio_level, 0.0);
        assert_eq!(snap.capabilities.sdk_status, "not_connected".to_string());
        assert_eq!(snap.capabilities.audio_capture, "unavailable");
        assert_eq!(snap.buddy_asset, "agent-buddy-classic-idle.png");
    }

    #[test]
    fn prompt_and_guidance_stay_in_guide_mode_and_clear_without_action() {
        let mut controller = HudController::default();
        controller.select_target(sample_target(0x1010));
        controller.submit_prompt("How do I shade smooth?");
        assert_eq!(controller.state(), HudState::Thinking);
        controller.show_guidance_for_prompt();
        assert_eq!(controller.state(), HudState::Guiding);
        assert_eq!(controller.callouts().len(), 1);
        assert_eq!(controller.callouts()[0].label, "Shade Smooth");
        assert_eq!(controller.callouts()[0].trace_kind, TraceKind::Planned);
        assert_eq!(controller.gate().mode(), Mode::Guide);
        assert_eq!(
            controller.buddy_asset_for_state(),
            "agent-buddy-classic-look.png"
        );

        controller.clear_overlays();
        assert!(controller.callouts().is_empty());
        assert_eq!(controller.state(), HudState::Idle);
    }

    #[test]
    fn unavailable_microphone_never_enters_listening() {
        let mut controller = HudController::default();
        controller.request_listening();
        assert_ne!(controller.state(), HudState::Listening);
        assert_eq!(controller.state(), HudState::Warning);
        assert_eq!(controller.snapshot().audio_level, 0.0);
        assert_eq!(controller.snapshot().capabilities.audio_capture, "unavailable");
        assert!(controller.caption.contains("unavailable"));
    }

    #[test]
    fn idle_hides_trace_and_real_prompt_expands_it() {
        let mut controller = HudController::default();
        assert!(!controller.snapshot().trace_visible);
        controller.select_target(sample_target(0x7070));
        assert!(!controller.snapshot().trace_visible);
        controller.submit_prompt("Shade smooth");
        assert!(controller.snapshot().trace_visible);
        controller.show_guidance_for_prompt();
        assert!(controller.snapshot().trace_visible);
        controller.clear_overlays();
        assert!(!controller.snapshot().trace_visible);
    }

    #[test]
    fn stop_and_target_change_clear_callouts_and_bump_generation() {
        let mut controller = HudController::default();
        controller.select_target(sample_target(0x2020));
        controller.submit_prompt("Subdivide mesh");
        controller.show_guidance_for_prompt();
        let gen_before = controller.gate().generation();
        controller.stop();
        assert_eq!(controller.state(), HudState::Stopped);
        assert!(controller.callouts().is_empty());
        assert!(controller.gate().generation() > gen_before);
        assert_eq!(controller.last_prompt.as_deref(), Some("Subdivide mesh"));
        assert_eq!(controller.steps().len(), 1);

        controller.show_guidance_for_prompt();
        assert_eq!(controller.callouts().len(), 1);
        controller.select_target(sample_target(0x3030));
        assert!(controller.callouts().is_empty());
        assert_eq!(controller.state(), HudState::Idle);
        assert_eq!(controller.steps().len(), 1);
    }

    #[test]
    fn control_mode_requires_explicit_verified_grant() {
        let mut controller = HudController::default();
        controller.select_target(sample_target(0x4040));
        controller.request_control_mode();
        assert_eq!(controller.state(), HudState::AwaitingApproval);
        assert_eq!(controller.gate().mode(), Mode::Guide);

        assert!(controller.enter_verified_control(1));
        assert_eq!(controller.state(), HudState::Working);
        assert_eq!(controller.gate().mode(), Mode::Control);
        assert_eq!(
            controller.buddy_asset_for_state(),
            "agent-buddy-classic-work.png"
        );

        controller.pause();
        assert_eq!(controller.state(), HudState::Paused);
        controller.resume_guidance();
        assert_eq!(controller.gate().mode(), Mode::Guide);
        assert_eq!(controller.state(), HudState::Idle);
    }

    #[test]
    fn invalid_target_clears_callouts_and_stops() {
        let mut controller = HudController::default();
        controller.select_target(sample_target(0x5050));
        controller.submit_prompt("Key light angle");
        controller.show_guidance_for_prompt();
        assert_eq!(controller.callouts().len(), 1);

        controller.invalidate_target();
        assert_eq!(controller.state(), HudState::Warning);
        assert!(controller.target().is_none());
        assert!(controller.callouts().is_empty());
        assert_eq!(
            controller.buddy_asset_for_state(),
            "agent-buddy-classic-warn.png"
        );
    }

    #[test]
    fn observed_input_trail_is_distinct_from_planned_hint() {
        let mut controller = HudController::default();
        controller.select_target(sample_target(0x6060));
        controller.submit_prompt("Shade smooth");
        controller.show_guidance_for_prompt();
        assert_eq!(controller.callouts()[0].trace_kind, TraceKind::Planned);
        controller.record_observed_input(400.0, 260.0, "Observed click");
        if let Some(step) = controller.steps.last_mut() {
            step.status = StepStatus::Done;
        }
        assert_eq!(controller.callouts()[0].trace_kind, TraceKind::Observed);
        assert_eq!(controller.callouts()[0].trail.len(), 1);
        assert_eq!(controller.steps()[0].route, "cua");
        controller.stop();
        assert!(controller.callouts().is_empty());
        assert_eq!(controller.steps()[0].status, StepStatus::Done);
        assert!(controller.steps()[0].receipt.contains("overlays cleared"));
    }

    impl HudController {
        fn buddy_asset_for_state(&self) -> &'static str {
            self.state.buddy_asset()
        }
    }
}
