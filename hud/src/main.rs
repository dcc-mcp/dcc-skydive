#![cfg_attr(not(test), windows_subsystem = "windows")]

#[macro_use]
mod i18n;
mod actions;
mod app_commands;
mod app_events;
mod app_guide;
mod app_plan;
mod app_schedule;
mod audio_io;
mod audio_signal;
mod computer;
mod consent;
mod cua;
mod cursor_registry;
mod dcc_ecosystem;
mod decision;
mod desktop_peer;
mod diag;
mod duplex;
mod guide_overlay;
mod helium;
mod host;
mod hotkeys;
mod intent;
mod interruption;
mod live_call;
mod loopback_audio;
mod mandarin;
mod memory;
mod panel_position;
mod personal_goal;
#[cfg(windows)]
#[path = "win_target.rs"]
mod platform;
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[path = "unix_target.rs"]
mod platform;
mod preferences;
mod realtime_cua;
mod recognizer;
mod rollback;
mod session;
mod task_queue;
mod timing;
use dcc_skydive::keyboard as shortcut;
mod voice;
mod webrtc_peer;
mod webrtc_video;

use crate::{
    cua::{Scope, Target},
    intent::Intent,
    voice::{Mode, Source, Voice},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tao::{
    dpi::{LogicalSize, PhysicalPosition},
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
    window::{Window, WindowBuilder},
};
#[cfg(windows)]
use tao::{
    platform::windows::{IconExtWindows, WindowBuilderExtWindows},
    window::Icon,
};
use wry::{WebContext, WebView, WebViewBuilder};
#[cfg(target_os = "linux")]
use {tao::platform::unix::WindowExtUnix, wry::WebViewBuilderExtUnix};

type Emit = Arc<dyn Fn(Value) + Send + Sync>;
const TOKENS: &str = include_str!("../assets/tokens.css");

/// Catalog for the active locale plus the shared page helper, injected into
/// every HUD page before any other script runs.
fn i18n_script() -> String {
    // Keep catalog text from closing the surrounding script element.
    let catalog = i18n::catalog_json().replace("</", "<\\/");
    format!(
        "window.__I18N__={catalog};\n{}",
        include_str!("../assets/i18n.js")
    )
}
const WIDTH: f64 = 396.;
const OPEN: f64 = 592.;
const VOICE_WINDOW_TITLE: &str = "DCC Buddy · Voice";

fn build_info() -> Value {
    let version = env!("CARGO_PKG_VERSION");
    let commit = env!("DCC_BUDDY_GIT_SHA");
    let built_at = env!("DCC_BUDDY_BUILD_TIME");
    let label = env!("DCC_BUDDY_BUILD_LABEL");
    let meta = if built_at.is_empty() {
        commit.to_owned()
    } else {
        format!("{commit} · {built_at}")
    };
    let display = if label.is_empty() {
        format!("v{version} ({meta})")
    } else {
        format!("v{version} · {label} ({meta})")
    };
    json!({
        "version": version,
        "commit": commit,
        "built_at": built_at,
        "label": label,
        "display": display,
    })
}

fn render_hud_html() -> String {
    let i18n = i18n_script();
    include_str!("../assets/hud.html")
        .replace("__BUDDY__", include_str!("../assets/buddy.js"))
        .replace("__STYLES__", include_str!("../assets/island.css"))
        .replace("__SELECTOR__", include_str!("../assets/selector.js"))
        .replace("__TOKENS__", TOKENS)
        .replace(
            "__CAT__",
            &STANDARD.encode(include_bytes!("../assets/voice-cat.png")),
        )
        .replace(
            "__ICON__",
            &STANDARD.encode(include_bytes!("../assets/app-64.png")),
        )
        .replace("__I18N__", &i18n)
}

fn render_overlay_html() -> String {
    let i18n = i18n_script();
    let cursor_skin = cursor_registry::initial_overlay_payload_json();
    cursor_registry::assemble_overlay_html(
        include_str!("../assets/overlay.html"),
        TOKENS,
        &i18n,
        &cursor_skin,
    )
}

use app_plan::switch_task_goal;
use app_schedule::schedule_alert;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Command {
    Ready,
    NewChat,
    Hotkeys {
        bindings: hotkeys::Bindings,
    },
    Device {
        name: String,
    },
    Limit,
    Painted {
        stage: String,
    },
    Catalog {
        agent: String,
    },
    Configure {
        prefs: preferences::Preferences,
    },
    ArmFixture,
    Continue {
        id: u64,
        #[serde(default)]
        computer: bool,
    },
    Review {
        id: u64,
        approve: bool,
    },
    FocusReview {
        id: String,
        approve: bool,
    },
    SafetyReview {
        id: String,
        approve: bool,
    },
    TakeoverResume {
        id: String,
        resume: bool,
        #[serde(default)]
        instruction: Option<String>,
    },
    Dismiss {
        id: u64,
    },
    Drag,
    Shape {
        rects: Vec<[f64; 5]>,
    },
    Close,
    Stop,
    Hangup,
    Submit {
        text: String,
    },
    Listen {
        device: String,
    },
    File {
        index: usize,
    },
    Playback {
        index: usize,
    },
    Call {
        device: String,
    },
    TestCall {
        index: usize,
    },
    RtcEvent {
        id: u64,
        state: String,
        sdp: Option<String>,
    },
    RtcMetrics {
        id: u64,
        metrics: Value,
    },
    Ask {
        text: String,
    },
    Interrupt,
    Mute {
        muted: bool,
    },
    Output {
        muted: bool,
    },
    TtsState {
        speaking: bool,
    },
    Undo,
    ExpandIsland,
    ScheduleCancel {
        id: String,
    },
    ScheduleFire {
        id: String,
    },
    ScheduleConfirm {
        id: String,
        approve: bool,
    },
    ScheduleDismiss {
        id: String,
    },
    GoalSubmit {
        goal_id: String,
        content: String,
        idempotency_key: String,
        #[serde(default)]
        alias: Option<String>,
        #[serde(default)]
        silent: bool,
    },
    GoalCancel {
        run_id: String,
        #[serde(default)]
        idempotency_key: Option<String>,
    },
    GoalResume {
        user_task_id: String,
        content: String,
        idempotency_key: String,
        existing_status: String,
        #[serde(default)]
        alias: Option<String>,
    },
    GoalPause {
        schedule_id: String,
        // Older payloads may include name, schedule_expr and prompt. Serde
        // ignores those fields; a pause must never edit schedule configuration.
        expected_revision: u64,
    },
    QuickModel {
        agent: String,
        model: String,
    },
    EnrollVoiceprint,
    ClearVoiceprint,
}
#[derive(Copy, Clone)]
enum Lane {
    View,
    Voice(u64),
    Window(u64),
    Plan(u64),
    Undo(u64),
    Duplex(u64),
    Schedule,
    Goal(u64),
}
enum EventMsg {
    Ui(Command),
    Update(Lane, Value),
    Shortcut(u32, bool),
    Reopen(Arc<host::Desktop>),
    Decision(u64, Result<decision::Decision>),
    Foreground(Option<(u32, u64)>),
    DoubleEscStop(u64),
}

struct App {
    proxy: EventLoopProxy<EventMsg>,
    hud: WebView,
    overlay: WebView,
    _web_context: WebContext,
    panel: Window,
    guide: Window,
    prior: Option<(u32, u64)>,
    only: Option<cua::Binding>,
    scope: Option<Scope>,
    queued: Option<(Intent, String)>,
    planning: Option<tokio::sync::watch::Sender<Mode>>,
    plan_epoch: u64,
    prefs: preferences::Preferences,
    armed_fixture: bool,
    run_direct: bool,
    computer_updates: Option<computer::Updates>,
    work_area: Option<panel_position::Rect>,
    yielded: bool,
    hud_rect: Option<[i32; 4]>,
    hud_active: bool,
    bound_guidekit_active: bool,
    guide_yielded: bool,
    preview: Option<computer::Preview>,
    visual_goal: Option<String>,
    live_goal: String,
    initial_prompt: Option<String>,
    consent: consent::Gate,
    start_listening: bool,
    hidden_for_input: bool,
    output_muted: Arc<std::sync::atomic::AtomicBool>,
    tts_speaking: Arc<std::sync::atomic::AtomicBool>,
    target: Option<Target>,
    session: Option<session::Session>,
    voice: Option<Voice>,
    agent: live_call::Conversation,
    window_epoch: u64,
    voice_epoch: u64,
    desktop_events: Option<tokio::sync::mpsc::Sender<desktop_peer::Event>>,
    live_utterance: Option<String>,
    bound: bool,
    busy: bool,
    remote: bool,
    files: Vec<PathBuf>,
    hide: Option<Instant>,
    shortcuts: hotkeys::Hotkeys,
    voice_kind: &'static str,
    device: String,
    pending: bool,
    review_id: u64,
    executing: bool,
    cut_early: bool,
    limit_from_host: bool,
    closing: Option<Instant>,
    workers: usize,
    journal: rollback::ActionJournal,
    partial_warmed_at: Option<Instant>,
    undo_epoch: u64,
    undo_cancel: Option<tokio::sync::watch::Sender<bool>>,
    goal_epoch: u64,
    duplex: duplex::Gate,
    task_queue: std::collections::VecDeque<task_queue::QueuedTask>,
    last_computer_activity: Option<Instant>,
    exec_docked: bool,
    saved_panel_pos: Option<PhysicalPosition<i32>>,
    shaped_rect: Option<panel_position::Rect>,
    schedules: Vec<dcc_skydive::cuemesh::ScheduleItem>,
    pending_fired_schedules: std::collections::HashMap<String, dcc_skydive::cuemesh::ScheduleItem>,
    schedule_listener_started: bool,
    goal_aliases:
        Arc<std::sync::Mutex<std::collections::HashMap<String, personal_goal::ObservedAlias>>>,
    goal_submitted_hints: personal_goal::HintCache,
    desktop_guide: Option<guide_overlay::DesktopGuideWriter>,
    desktop_guide_clear_at: Option<Instant>,
    screen_note_until: Option<Instant>,
    last_screen_note: Option<String>,
    live_reply_buf: String,
    parallel_dispatched_utterance: Option<String>,
}

impl App {
    pub(crate) fn fixture_scoped(&self) -> bool {
        self.only.is_some() || computer::exchange::enabled()
    }
    pub(crate) fn computer_active(&self) -> bool {
        if self.voice_kind == "rtc" {
            self.prefs.controls_call()
        } else {
            self.prefs.computer
        }
    }
    pub(crate) fn reveal_panel(&self) {
        if self.panel.is_minimized() {
            self.panel.set_minimized(false);
        }
        if !self.panel.is_visible() {
            self.panel.set_visible(true);
        }
        if !self.yielded {
            platform::ensure_topmost(&self.panel);
        }
        if !self.panel.is_focused() {
            self.panel.set_focus();
        }
    }
    pub(crate) fn callback(&self, lane: Lane) -> Emit {
        let proxy = self.proxy.clone();
        Arc::new(move |value| {
            if matches!(lane, Lane::Voice(_))
                && matches!(
                    value["op"].as_str(),
                    Some("partial" | "final" | "rtc_caption")
                )
                && value["text"].as_str().is_some_and(interruption::early)
            {
                timing::mark("cut_phrase");
            }
            let _ = proxy.send_event(EventMsg::Update(lane, value));
        })
    }
    pub(crate) fn show(&self, value: Value) {
        let _ = self
            .hud
            .evaluate_script(&format!("window.receive({value})"));
    }
    pub(crate) fn warn(&mut self, message: &str) {
        self.show(json!({"op":"warning","message":message}));
    }
    pub(crate) fn clear(&mut self) {
        self.hide = None;
        self.hud_active = false;
        self.bound_guidekit_active = false;
        self.hud_rect = None;
        self.guide_yielded = false;
        let _ = self.overlay.evaluate_script("jarvis({clear:true})");
        platform::overlay(&self.guide, None);
    }
    pub(crate) fn stop_voice(&mut self, mode: Mode) {
        let held = self.voice_kind == "rtc"
            && self.computer_updates.as_ref().is_some_and(|u| {
                u.held() || u.pending_focus() || u.pending_safety() || u.pending_takeover()
            });
        self.preview = None;
        if self.desktop_events.take().is_some() {
            self.show(json!({"op":"rtc_close","id":self.voice_epoch}))
        }
        self.live_utterance = None;
        self.parallel_dispatched_utterance = None;
        self.live_goal.clear();
        self.guide_clear(guidekit::presentation::CancelReason::Stop);
        self.cut_early = false;
        self.voice_epoch += 1;
        if let Some(v) = self.voice.take() {
            v.signal(mode);
        }
        self.remote = false;
        self.voice_kind = "";
        if held {
            // The old voice lane's ended event will be stale after hangup.
            // No future receipt can release this pending amendment.
            self.withdraw(true, true);
        }
        self.show(json!({"op":"ended"}));
    }
    pub(crate) fn clear_draft(&mut self) {
        if self.consent.clear() {
            self.show(json!({"op":"draft_cleared"}))
        }
    }
    pub(crate) fn binding(&self) -> Option<cua::Binding> {
        self.only
            .or_else(|| self.target.as_ref().map(|t| (t.pid, t.window_id)))
            .or(self.prior)
    }
    pub(crate) fn resume(&mut self, id: u64, computer_once: bool) -> Result<()> {
        ensure!(
            !self.busy
                && !self.pending
                && (!self.remote
                    || (self.voice_kind == "rtc"
                        && self.computer_active() == computer_once
                        && (computer_once || helium::selected(&self.agent.choice)))),
            "{}",
            tr!("app.err.wait_current_task")
        );
        let turn = self
            .consent
            .take(id, self.binding(), self.window_epoch, &self.agent.choice);
        if !self.consent.waiting() {
            self.show(json!({"op":"draft_cleared"}))
        }
        let (text, routing) = turn?;
        ensure!(
            !self.remote || routing.replacement,
            "{}",
            tr!("app.err.live_replacement_only")
        );
        self.plan_with_permission(decision::Goal::Text(text), routing, computer_once);
        Ok(())
    }
    pub(crate) fn revoke_for_replacement(&mut self, already_stopped: bool) {
        if self.visual_goal.is_none() && self.live_utterance.is_some() {
            self.visual_goal = Some(self.live_goal.clone());
        }
        // A typed command can arrive between the interruption partial and
        // the final replacement. It must not retain an earlier input grant.
        if !already_stopped
            || self.busy
            || self.pending
            || self.session.is_some()
            || self.planning.is_some()
            || self.consent.waiting()
        {
            self.withdraw(true, false);
        }
    }
    pub(crate) fn offer_replacement(&mut self, new_request: &str, file: bool) -> Result<()> {
        let previous = self.visual_goal.take();
        let words = match previous {
            Some(old) => tr!(
                "app.replacement.with_context",
                new_request = new_request,
                old = old
            ),
            None => new_request.to_owned(),
        };
        let bound = self.binding();
        self.plan_epoch += 1;
        let routing = decision::Routing {
            only: bound,
            known: bound,
            replacement: true,
            from_file: file,
            ..Default::default()
        };
        let event = match self.consent.offer(
            self.plan_epoch,
            &words,
            routing,
            self.window_epoch,
            &self.agent.choice,
        ) {
            consent::Prompt::Locked => json!({"op":"local_limit"}),
            consent::Prompt::Ask => {
                json!({"op":"request_consent","id":self.plan_epoch,"text":words,"agent":self.agent.choice.agent,"computer":self.prefs.direct&&(!file||bound.is_some())&&(!self.remote||self.computer_active()),"replacement":true,"live":self.remote&&self.computer_active()})
            }
        };
        self.show(event);
        Ok(())
    }
    pub(crate) fn reset(&mut self) {
        self.cut_early = false;
        self.visual_goal = None;
        self.withdraw(false, false)
    }
    pub(crate) fn withdraw(&mut self, keep_input: bool, paused: bool) {
        self.preview = None;
        if !keep_input && !self.task_queue.is_empty() {
            // An explicit stop/cancel cancels everything the user lined up.
            self.task_queue.clear();
            self.show(json!({"op":"task_queue","count":0}));
        }
        if !keep_input {
            self.duplex.cancel_all();
        }
        if !keep_input {
            self.visual_goal = None;
        }
        if self.computer_updates.is_some() || self.yielded {
            platform::yield_pointer(&self.panel, false);
            self.yielded = false;
        }
        if !self.hidden_for_input {
            platform::ensure_topmost(&self.panel);
        }
        self.last_computer_activity = Some(Instant::now());
        self.guide_yielded = false;
        self.computer_updates = None;
        self.live_goal.clear();
        self.live_utterance = None;
        self.armed_fixture = false;
        self.run_direct = false;
        let uncertain = self.executing;
        self.executing = false;
        self.plan_epoch += 1;
        self.window_epoch += 1;
        self.undo_epoch += 1;
        if let Some(cancel) = self.undo_cancel.take() {
            let _ = cancel.send(true);
        }
        self.pending = false;
        self.queued = None;
        // Session::drop closes the local gate synchronously. In-flight effects
        // may still finish, but no later step can consume another observation.
        self.session = None;
        timing::mark("local_fence_closed");
        if let Some(cancel) = self.planning.take() {
            let _ = cancel.send(Mode::Stop);
            timing::mark("cancellation_requested");
        }
        if let Some(t) = &self.target {
            self.prior = Some((t.pid, t.window_id));
        }
        self.clear_draft();
        self.exit_exec_island();
        self.restore_panel();
        self.scope = None;
        self.bound = false;
        self.busy = false;
        self.target = None;
        match self.voice_kind {
            "mic" | "ptt" | "file" if keep_input => (),
            "rtc" | "mic" => {
                if let Some(voice) = &self.voice {
                    voice.signal(Mode::Interrupt)
                }
            }
            "" => (),
            _ => self.stop_voice(Mode::Stop),
        }
        self.clear();
        self.show(json!({"op":"stopped","uncertain":uncertain,"paused":paused,"closing":self.closing.is_some()}));
    }
    pub(crate) fn start(&mut self, input: Source) -> Result<()> {
        ensure!(
            self.voice.is_none(),
            "{}",
            tr!("app.err.finish_voice_or_task")
        );
        ensure!(
            !audio_io::disabled()
                || (!matches!(
                    &input,
                    Source::Local(_) | Source::Push(_) | Source::Live(..) | Source::LiveVideo(_)
                ) && !matches!(&input,Source::Desktop(d) if d.sample.is_none())),
            "{}",
            tr!("app.err.mic_disabled")
        );
        ensure!(
            self.files.is_empty()
                || !matches!(
                    &input,
                    Source::Local(_) | Source::Push(_) | Source::Live(..) | Source::LiveVideo(_)
                ),
            "{}",
            tr!("app.err.verification_mode_no_mic")
        );
        if let Source::Desktop(call) = &input {
            ensure!(
                self.files.is_empty() || call.sample.is_some(),
                "{}",
                tr!("app.err.playback_mode_no_mic")
            );
        }
        let remote = matches!(
            &input,
            Source::Live(..) | Source::LiveVideo(_) | Source::Text(..) | Source::Desktop(_)
        );
        if remote {
            self.consent.require_network()?;
            ensure!(
                !self.busy && self.session.is_none(),
                "{}",
                tr!("app.err.finish_local_control")
            );
        }
        self.remote = remote;
        self.voice_epoch += 1;
        self.workers += 1;
        let kind = match input {
            Source::Live(..) | Source::LiveVideo(_) | Source::Desktop(_) => "rtc",
            Source::Local(_) => "mic",
            Source::Push(_) => "ptt",
            Source::File(_) => "file",
            Source::Playback(_) => "sample",
            Source::Text(..) => "text",
        };
        self.voice_kind = kind;
        if let Some(binding) = self.only.or(self.prior)
            && self.computer_active()
            && !self.consent.locked()
            && !self.busy
            && self.session.is_none()
            && !self.pending
            && matches!(kind, "mic" | "ptt" | "file" | "rtc")
            && (self.files.is_empty() || self.armed_fixture)
        {
            let emit = self.callback(Lane::Voice(self.voice_epoch));
            self.preview = Some(if self.only.is_some() {
                computer::Preview::begin(binding, emit)
            } else {
                computer::Preview::begin_speculative(binding, emit)
            });
        }
        let original_audio =
            self.prefs.speech == preferences::Speech::Helium && !self.consent.locked();
        if original_audio && matches!(kind, "mic" | "ptt" | "file") && !self.busy {
            let agent = self.agent.clone();
            tokio::spawn(async move {
                // A failed preflight is surfaced by the ordinary foreground turn.
                let _ = agent
                    .audio_session
                    .prepare(&agent.host, &agent.choice)
                    .await;
            });
        }
        self.voice = Some(Voice::start(
            input,
            self.callback(Lane::Voice(self.voice_epoch)),
            self.output_muted.clone(),
            self.tts_speaking.clone(),
            original_audio,
        ));
        self.show(json!({"op":"starting","kind":kind}));
        Ok(())
    }

    pub(crate) fn agent_target(&mut self) -> Result<Option<u32>> {
        self.consent.require_network()?;
        self.clear_draft();
        ensure!(
            self.voice.is_none() && !self.busy,
            "{}",
            tr!("app.err.finish_voice_or_op")
        );
        ensure!(
            self.planning.is_none(),
            "{}",
            tr!("app.err.wait_current_task")
        );
        ensure!(!self.pending, "{}", tr!("app.err.resolve_pending_first"));
        let pid = self
            .only
            .map(|t| t.0)
            .or_else(|| self.target.as_ref().map(|t| t.pid));
        self.window_epoch += 1;
        self.session = None;
        self.bound = false;
        self.clear();
        self.show(json!({"op":"agent","pid":pid}));
        Ok(pid)
    }
    pub(crate) fn dial(&mut self, device: String, sample: Option<PathBuf>) -> Result<()> {
        self.consent.require_network()?;
        let target = self.agent_target()?;
        let target = if self.prefs.controls_call() {
            None
        } else {
            target
        };
        let mut agent = self.agent.clone();
        agent.computer = self.prefs.controls_call();
        self.live_utterance = None;
        if self.prefs.controls_call()
            && sample.is_none()
            && realtime_cua::webrtc_video_enabled()
            && let Some(provider) = realtime_cua::RealtimeProvider::resolve_direct_video()
            && let Some(bound_target) = self.target.clone()
        {
            return self.start(Source::LiveVideo(Box::new(voice::LiveVideoCall {
                provider,
                host: agent.host.clone(),
                target: bound_target,
                device,
                initial_prompt: None,
            })));
        }
        if self.prefs.media == preferences::Media::Rust && sample.is_none() {
            return self.start(Source::Live(agent, target, device));
        }
        let (tx, events) = tokio::sync::mpsc::channel(32);
        let video_target = self
            .prefs
            .controls_call()
            .then(|| {
                self.only
                    .or_else(|| self.target.as_ref().map(|t| (t.pid, t.window_id)))
            })
            .flatten();
        let dial = desktop_peer::Dial {
            id: self.voice_epoch + 1,
            agent,
            pid: if sample.is_some() { None } else { target },
            video_target,
            sample,
            device,
            events,
        };
        self.start(Source::Desktop(Box::new(dial)))?;
        self.desktop_events = Some(tx);
        Ok(())
    }
    pub(crate) fn listen(&mut self, device: String) -> Result<()> {
        if self.prefs.speech == preferences::Speech::Codex {
            self.dial(device, None)
        } else {
            self.start(Source::Local(device))
        }
    }
    pub(crate) fn trigger_undo(&mut self, steps: usize, followup: Option<String>) -> Result<()> {
        ensure!(
            !self.busy && !self.pending,
            "{}",
            tr!("app.err.stop_before_undo")
        );
        let plan = self.journal.plan_undo(self.only).with_context(|| {
            if self.only.is_some() && self.journal.can_undo() {
                tr!("app.rollback.no_entry_in_scope")
            } else {
                tr!("app.rollback.no_entry")
            }
        })?;
        let count = steps.clamp(1, plan.max_steps);
        let entry = plan.entry;
        let entry_id = entry.id;
        let target_pid = entry.target.pid;
        let target_window = entry.target.window_id;
        self.undo_epoch += 1;
        let epoch = self.undo_epoch;
        let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
        self.undo_cancel = Some(cancel_tx);
        self.busy = true;
        self.show(json!({"op":"working","undo":true}));
        let emit = self.callback(Lane::Undo(epoch));
        tokio::spawn(async move {
            let outcome = rollback::execute_undo(&entry, count, &mut cancel_rx).await;
            emit(json!({
                "op": "undo_done",
                "ok": outcome.ok,
                "cancelled": outcome.cancelled,
                "applied_steps": outcome.applied_steps,
                "entry_id": entry_id,
                "target_pid": target_pid,
                "target_window": target_window,
                "message": outcome.message,
                "followup": followup,
            }));
        });
        Ok(())
    }
}

fn webview_data_dir() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("DCC_BUDDY_WEBVIEW_DIR") {
        let dir = PathBuf::from(custom);
        if !dir.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(&dir);
            return Some(dir);
        }
    }
    let settings = hotkeys::settings_dir().ok()?;
    let dir = settings.parent()?.join("WebView2");
    let _ = std::fs::create_dir_all(&dir);
    Some(dir)
}

fn place_on_screen(panel: &Window, initial: bool) {
    if let Some(m) = panel.current_monitor().or_else(|| panel.primary_monitor()) {
        let pos = m.position();
        let size = m.size();
        let panel_size = panel.outer_size();
        let max_x = pos.x + size.width.saturating_sub(panel_size.width + 24) as i32;
        let max_y = pos.y + size.height.saturating_sub(panel_size.height + 96) as i32;
        let mut origin = panel.outer_position().unwrap_or(pos);
        if initial {
            origin = PhysicalPosition::new(max_x, max_y)
        }
        origin.x = origin.x.clamp(pos.x, max_x);
        origin.y = origin.y.clamp(pos.y, max_y);
        panel.set_outer_position(origin);
    }
}

fn smoke(args: &[String]) -> Result<()> {
    let _ = cua::verify_bundle()?;
    host::verify_bundle()?;
    let mut rec = recognizer::Recognizer::load(&recognizer::model_dir())?;
    ensure!(args.len() == 3, "--self-test WAV EXPECTED");
    let heard = rec.transcribe(std::path::Path::new(&args[1]))?;
    ensure!(
        heard.len() == 1
            && intent::parse(&heard[0]).is_some()
            && intent::parse(&heard[0]) == intent::parse(&args[2]),
        "unexpected speech result {heard:?}"
    );
    Ok(())
}

fn main() -> Result<()> {
    let prev_panic_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_default();
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("unknown panic");
        diag::record(
            "app.panic",
            json!({
                "location": loc,
                "message": diag::preview(msg, 240),
            }),
        );
        prev_panic_hook(info);
    }));
    let mut args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--exchange") {
        ensure!(
            args.len() >= 4 && (args.len() == 4 || (args.len() == 6 && args[4] == "--voice-files")),
            "--exchange SOURCE DESTINATION NEW_FILE [--voice-files WAV]"
        );
        computer::exchange::configure(&args[1], &args[2], &args[3], args.len() == 6)?;
        args.drain(0..4);
    }
    let only = if args.first().is_some_and(|arg| arg == "--target") {
        ensure!(args.len() >= 3, "--target PID WINDOW_ID");
        let pid = args[1].parse::<u32>()?;
        let hwnd = args[2].parse::<u64>()?;
        ensure!(pid != 0 && hwnd != 0, "{}", tr!("app.err.invalid_binding"));
        args.drain(0..3);
        Some((pid, hwnd))
    } else {
        None
    };
    ensure!(
        args.is_empty()
            || matches!(
                args[0].as_str(),
                "--target"
                    | "--desktop"
                    | "--voice-files"
                    | "--prompt"
                    | "--check-bundle"
                    | "--self-test"
                    | "--doctor"
                    | "--probe-webrtc-video"
            ),
        "{}",
        tr!("app.err.invalid_launch_args")
    );
    if args.first().is_some_and(|a| a == "--probe-webrtc-video") {
        let mut explicit_provider: Option<String> = None;
        let mut idx = 1;
        while idx < args.len() {
            if args[idx] == "--provider" {
                ensure!(idx + 1 < args.len(), "--provider requires a value");
                explicit_provider = Some(args[idx + 1].clone());
                idx += 2;
            } else {
                bail!("unknown argument for --probe-webrtc-video: {}", args[idx]);
            }
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()?;
        let report = runtime.block_on(realtime_cua::probe_webrtc_video(
            explicit_provider.as_deref(),
            only,
        ))?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if args.first().is_some_and(|a| a == "--doctor") {
        let as_json = args.get(1).is_some_and(|flag| flag == "--json");
        ensure!(
            args.len() == 1 || (args.len() == 2 && as_json),
            "--doctor [--json]"
        );
        return diag::print_doctor(as_json);
    }
    if args.as_slice() == ["--check-bundle"] {
        cua::verify_bundle()?;
        host::verify_bundle()?;
        recognizer::Recognizer::load(&recognizer::model_dir())?;
        return Ok(());
    }
    let desktop = if args.as_slice() == ["--desktop"] {
        ensure!(
            only.is_none(),
            "{}",
            tr!("app.err.desktop_and_target_conflict")
        );
        Some(host::Desktop::read()?)
    } else {
        None
    };
    if args.first().is_some_and(|a| a == "--self-test") {
        return smoke(&args);
    }
    let initial_prompt = if args.first().is_some_and(|a| a == "--prompt") {
        ensure!(
            only.is_some() && args.len() == 2 && !args[1].trim().is_empty(),
            "--target PID WINDOW_ID --prompt TEXT"
        );
        timing::enable_for_fixture()?;
        let p = args[1].clone();
        args.drain(0..2);
        Some(p)
    } else {
        None
    };
    let files = if args.first().is_some_and(|a| a == "--voice-files") {
        ensure!(
            args.len() > 1,
            "--voice-files requires at least one WAV file"
        );
        timing::enable_for_fixture()?;
        args[1..].iter().take(20).map(PathBuf::from).collect()
    } else {
        Vec::new()
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?;
    let desktop = desktop
        .map(|context| runtime.block_on(context.scoped()).map(Arc::new))
        .transpose()?;
    let only = only.or_else(|| desktop.as_ref().and_then(|d| d.window));
    let _guard = runtime.enter();
    // Model initialization can overlap first paint. This opens no microphone or session.
    runtime.spawn(async {
        drop(voice::prepare().await);
    });
    if computer::exchange::enabled() {
        runtime.spawn(computer::exchange::prepare_catalog());
    }
    let event_loop = EventLoopBuilder::<EventMsg>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    if desktop.is_some() {
        let wake = proxy.clone();
        let host_runtime = runtime.handle().clone();
        std::thread::spawn(move || {
            while let Ok(context) = host::Desktop::read() {
                let Ok(context) = host_runtime.block_on(context.scoped()) else {
                    break;
                };
                if wake
                    .send_event(EventMsg::Reopen(Arc::new(context)))
                    .is_err()
                {
                    return;
                }
            }
            let _ = wake.send_event(EventMsg::Ui(Command::Close));
        });
    }
    let prior = proxy.clone();
    runtime.spawn(async move {
        if let Ok(items) = cua::matching_windows(only).await {
            let target = items
                .iter()
                .find(|w| w.is_foreground)
                .map(|t| (t.pid, t.window_id));
            let _ = prior.send_event(EventMsg::Foreground(target));
        }
    });
    let is_standalone = desktop.is_none() && files.is_empty() && only.is_none();
    if is_standalone {
        let retired = platform::retire_previous_standalone(VOICE_WINDOW_TITLE);
        if !retired.is_empty() {
            diag::record("app.retired_previous", json!({"pids": retired}));
        }
    }
    let hot = proxy.clone();
    let shortcuts = hotkeys::Hotkeys::setup(move |id, pressed| {
        let _ = hot.send_event(EventMsg::Shortcut(id, pressed));
    });
    let panel = WindowBuilder::new().with_title(VOICE_WINDOW_TITLE);
    #[cfg(windows)]
    let panel = {
        let icon = Icon::from_resource(1, None).ok();
        panel
            .with_no_redirection_bitmap(true)
            .with_skip_taskbar(true)
            .with_window_icon(icon)
    };
    let panel = panel
        .with_decorations(false)
        .with_visible(false)
        .with_transparent(true)
        .with_always_on_top(true)
        .with_resizable(false)
        .with_inner_size(LogicalSize::new(WIDTH, OPEN))
        .build(&event_loop)?;
    #[cfg(windows)]
    {
        platform::hide_from_taskbar(&panel);
        if is_standalone {
            platform::mark_standalone(&panel);
        }
    }
    place_on_screen(&panel, true);
    let guide = WindowBuilder::new();
    #[cfg(windows)]
    let guide = guide.with_skip_taskbar(true);
    let guide = guide
        .with_title(tr!("common.window.guide"))
        .with_decorations(false)
        .with_visible(false)
        .with_transparent(true)
        .with_always_on_top(true)
        .with_resizable(false)
        .build(&event_loop)?;
    platform::configure_overlay(&guide);
    let ipc = proxy.clone();
    i18n::set_locale(i18n::detect(
        preferences::Preferences::stored_language().as_deref(),
    ));
    let html = render_hud_html();
    let mut web_context = WebContext::new(webview_data_dir());
    let hud = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_html(html)
        .with_transparent(true)
        .with_devtools(false)
        .with_navigation_handler(|url| url == "about:blank" || url.starts_with("data:text/html"))
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_ipc_handler(move |req| {
            if req.body().len() < 16384
                && let Ok(c) = serde_json::from_str(req.body())
            {
                let _ = ipc.send_event(EventMsg::Ui(c));
            }
        });
    #[cfg(not(target_os = "linux"))]
    let hud = hud.build(&panel)?;
    #[cfg(target_os = "linux")]
    let hud = hud.build_gtk(
        panel
            .default_vbox()
            .context(tr!("app.err.gtk_panel_container"))?,
    )?;
    let overlay = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_html(render_overlay_html())
        .with_transparent(true)
        .with_devtools(false);
    #[cfg(not(target_os = "linux"))]
    let overlay = overlay.build(&guide)?;
    #[cfg(target_os = "linux")]
    let overlay = overlay.build_gtk(
        guide
            .default_vbox()
            .context(tr!("app.err.gtk_guide_container"))?,
    )?;
    platform::show_without_activation(&panel);
    let mut agent = live_call::Conversation::default();
    let start_listening = desktop.as_ref().is_some_and(|d| d.listen);
    let prefs = preferences::Preferences::load(desktop.as_deref(), host::local_only());
    voice::shared_speaker_focus().set_mode(prefs.speaker_focus);
    let initial_output_muted = !prefs.voice_reply;
    agent.choose(prefs.choice.clone());
    agent.host.desktop = desktop;
    let mut app = App {
        proxy,
        hud,
        overlay,
        _web_context: web_context,
        panel,
        guide,
        queued: None,
        prior: None,
        only,
        scope: None,
        planning: None,
        plan_epoch: 0,
        prefs,
        armed_fixture: false,
        run_direct: false,
        computer_updates: None,
        work_area: None,
        yielded: false,
        hud_rect: None,
        hud_active: false,
        bound_guidekit_active: false,
        guide_yielded: false,
        preview: None,
        visual_goal: None,
        live_goal: String::new(),
        initial_prompt,
        start_listening,
        hidden_for_input: false,
        output_muted: Arc::new(std::sync::atomic::AtomicBool::new(initial_output_muted)),
        tts_speaking: Default::default(),
        consent: consent::Gate::new(host::local_only()),
        target: None,
        session: None,
        voice: None,
        agent,
        window_epoch: 0,
        voice_epoch: 0,
        desktop_events: None,
        live_utterance: None,
        bound: false,
        busy: false,
        remote: false,
        files,
        hide: None,
        shortcuts,
        voice_kind: "",
        device: String::new(),
        pending: false,
        review_id: 0,
        executing: false,
        cut_early: false,
        limit_from_host: only.is_some(),
        closing: None,
        workers: 0,
        journal: rollback::ActionJournal::default(),
        partial_warmed_at: None,
        undo_epoch: 0,
        goal_epoch: 0,
        undo_cancel: None,
        duplex: Default::default(),
        task_queue: Default::default(),
        last_computer_activity: None,
        exec_docked: false,
        saved_panel_pos: None,
        shaped_rect: None,
        schedules: Vec::new(),
        pending_fired_schedules: std::collections::HashMap::new(),
        schedule_listener_started: false,
        goal_aliases: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        goal_submitted_hints: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        desktop_guide: None,
        desktop_guide_clear_at: None,
        screen_note_until: None,
        last_screen_note: None,
        live_reply_buf: String::new(),
        parallel_dispatched_utterance: None,
    };
    event_loop.run(move |event, _, flow| {
        let result = match event {
            Event::UserEvent(EventMsg::Ui(cmd)) if app.closing.is_none() => app.command(cmd),
            Event::UserEvent(EventMsg::Update(lane, value)) => {
                let finished = task_queue::is_completion(&value);
                let r = app.update(lane, value);
                if finished {
                    app.drain_task_queue();
                }
                r
            }
            Event::UserEvent(EventMsg::Decision(id, d)) => {
                let r = app.dispatch(id, d);
                app.drain_task_queue();
                r
            }
            Event::UserEvent(EventMsg::Reopen(context)) if app.closing.is_none() => {
                app.clear_draft();
                app.reveal_panel();
                let changed = app
                    .agent
                    .host
                    .desktop
                    .as_ref()
                    .is_none_or(|d| !d.same_scope(&context));
                if changed {
                    app.goal_epoch += 1;
                    app.goal_aliases = Default::default();
                    app.goal_submitted_hints = Default::default();
                }
                if changed && (app.busy || app.voice.is_some() || app.session.is_some()) {
                    app.stop_voice(Mode::Stop);
                    app.reset();
                    app.warn(&tr!("app.warn.reopened_switched"));
                    Ok(())
                } else if app.busy || app.voice.is_some() || app.session.is_some() {
                    app.warn(&tr!("app.status.reopened_kept"));
                    Ok(())
                } else {
                    if changed {
                        app.agent = Default::default();
                        app.only = context.window;
                        app.limit_from_host = app.only.is_some();
                        app.target = None;
                        app.prior = None;
                        app.show(json!({"op":"new_session","only":app.only}));
                    }
                    app.agent.choose(context.choice.clone());
                    app.prefs.select_context(context.choice.clone());
                    app.agent.host.desktop = Some(context.clone());
                    app.show(json!({"op":"configured","choice":context.choice,"prefs":app.prefs}));
                    if context.listen && audio_io::disabled() {
                        app.show(json!({"op":"shortcut","action":"chat"}));
                        app.warn(&tr!("app.warn.mic_disabled_text_open"));
                        Ok(())
                    } else if context.listen {
                        app.listen(String::new())
                    } else {
                        Ok(())
                    }
                }
            }
            Event::UserEvent(EventMsg::Foreground(target)) => {
                if target.is_some() {
                    app.prior = target;
                }
                Ok(())
            }
            Event::UserEvent(EventMsg::Shortcut(id, pressed)) if app.closing.is_none() => {
                app.hotkey(id, pressed)
            }
            Event::UserEvent(EventMsg::DoubleEscStop(epoch)) if app.closing.is_none() => {
                if epoch == app.plan_epoch && (app.busy || app.computer_updates.is_some()) {
                    app.withdraw(true, false);
                    let note = tr!("computer.double_esc_stopped");
                    app.guide_write_reply(&tr!("ui.guide.reply_error"), &note, None, Some(4));
                    app.show(json!({"op":"status","message":note}));
                }
                Ok(())
            }
            Event::WindowEvent {
                window_id,
                event: WindowEvent::ScaleFactorChanged { .. },
                ..
            } => {
                if window_id == app.panel.id() && app.exec_docked {
                    platform::rejoin_topmost(&app.panel);
                }
                Ok(())
            }
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if window_id != app.panel.id() {
                    Ok(())
                } else if platform::consume_retire_flag(&app.panel) {
                    app.command(Command::Close)
                } else if platform::alt_f4_down()
                    || app.busy
                    || app.executing
                    || app.computer_updates.is_some()
                    || app
                        .last_computer_activity
                        .is_some_and(|t| t.elapsed() < Duration::from_secs(3))
                {
                    diag::record(
                        "window.close_blocked",
                        json!({
                            "alt_f4": platform::alt_f4_down(),
                            "busy": app.busy,
                            "executing": app.executing,
                        }),
                    );
                    if !app.yielded && !app.hidden_for_input {
                        platform::ensure_topmost(&app.panel);
                    }
                    Ok(())
                } else {
                    app.command(Command::Close)
                }
            }
            _ => Ok(()),
        };
        if let Err(err) = result {
            app.warn(&err.to_string())
        }
        if app.hide.is_some_and(|t| Instant::now() >= t) {
            app.clear()
        }
        if app
            .desktop_guide_clear_at
            .is_some_and(|t| Instant::now() >= t)
        {
            app.guide_clear(guidekit::presentation::CancelReason::Stop);
        }
        if app
            .consent
            .expires()
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            app.clear_draft()
        }
        *flow = if let Some(deadline) = app.closing {
            if app.workers == 0 || Instant::now() >= deadline {
                ControlFlow::Exit
            } else {
                ControlFlow::WaitUntil(deadline)
            }
        } else if let Some(t) = app
            .hide
            .into_iter()
            .chain(app.desktop_guide_clear_at)
            .chain(app.consent.expires())
            .min()
        {
            ControlFlow::WaitUntil(t)
        } else {
            ControlFlow::Wait
        };
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app_commands::normalize_quick_model_prefs,
        app_guide::guide_readable_text,
        app_plan::{allow_in_call_typing, queued_task_goal},
        app_schedule::parse_schedule_sse_event,
    };

    #[test]
    fn goal_pause_uses_only_schedule_identity_and_expected_revision() {
        for payload in [
            json!({"op": "goal_pause", "schedule_id": "sched-1", "expected_revision": 2}),
            json!({
                "op": "goal_pause", "schedule_id": "sched-1", "expected_revision": 2,
                "name": "stale name", "schedule_expr": "stale expression", "prompt": "stale prompt"
            }),
        ] {
            assert!(matches!(
                serde_json::from_value::<Command>(payload).unwrap(),
                Command::GoalPause { schedule_id, expected_revision: 2 } if schedule_id == "sched-1"
            ));
        }
        assert!(
            serde_json::from_value::<Command>(
                json!({"op": "goal_pause", "schedule_id": "sched-1"})
            )
            .is_err()
        );
    }

    #[test]
    fn build_info_includes_version_commit_and_display() {
        let info = build_info();
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(info["version"], version);
        assert!(info["commit"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(
            info["display"]
                .as_str()
                .is_some_and(|s| s.contains(version) && s.starts_with('v'))
        );
    }

    #[test]
    fn guide_readable_text_filters_raw_json_and_preserves_prose() {
        assert_eq!(
            guide_readable_text("好的，正在为你启动 Blender 并创建小球。"), // i18n-allow
            Some("好的，正在为你启动 Blender 并创建小球。")                 // i18n-allow
        );
        assert_eq!(guide_readable_text("   "), None);
        assert_eq!(guide_readable_text(r#"{"ready":true}"#), None);
        assert_eq!(
            guide_readable_text(r#"{"app":"blender","launch":true}"#),
            None
        );
        assert_eq!(guide_readable_text("```json\n{\"ok\":true}\n```"), None);
    }

    #[test]
    fn quick_model_switches_codex_speech_to_local_and_clears_call_control() {
        let mut prefs = preferences::Preferences {
            speech: preferences::Speech::Codex,
            direct: true,
            computer: false,
            call_control: true,
            choice: host::Choice {
                agent: "codex".into(),
                model: "gpt-5.4".into(),
                effort: "low".into(),
                tier: String::new(),
            },
            ..Default::default()
        };
        normalize_quick_model_prefs(&mut prefs, helium::choice());
        assert_eq!(prefs.speech, preferences::Speech::Local);
        assert!(!prefs.call_control);
        assert!(!prefs.computer);
        assert!(prefs.validate().is_ok());

        // Preserve Computer Use toggle when switching to another non-Codex runtime.
        let mut with_computer = preferences::Preferences {
            speech: preferences::Speech::Codex,
            direct: true,
            computer: true,
            call_control: false,
            choice: host::Choice {
                agent: "codex".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        normalize_quick_model_prefs(
            &mut with_computer,
            host::Choice {
                agent: "claude".into(),
                model: "opus".into(),
                effort: String::new(),
                tier: String::new(),
            },
        );
        assert_eq!(with_computer.speech, preferences::Speech::Local);
        assert!(!with_computer.call_control);
        assert!(with_computer.computer);
        assert!(with_computer.validate().is_ok());
    }

    #[test]
    fn queued_and_switch_task_preserve_observe_only_without_app() {
        match queued_task_goal(task_queue::QueuedTask {
            goal: "coach me".into(),
            app: None,
            launch: false,
            observe_only: true,
        }) {
            decision::Goal::Routed {
                app,
                launch,
                text,
                observe_only,
            } => {
                assert!(app.is_empty());
                assert!(!launch);
                assert_eq!(text, "coach me");
                assert!(observe_only);
            }
            _ => panic!("expected Goal::Routed for observe_only without app"),
        }

        match queued_task_goal(task_queue::QueuedTask {
            goal: "click ok".into(),
            app: None,
            launch: false,
            observe_only: false,
        }) {
            decision::Goal::Text(text) => assert_eq!(text, "click ok"),
            _ => panic!("expected Goal::Text for normal foreground task"),
        }

        match switch_task_goal("watch board".into(), String::new(), false, true) {
            decision::Goal::Routed {
                app,
                text,
                observe_only,
                ..
            } => {
                assert!(app.is_empty());
                assert_eq!(text, "watch board");
                assert!(observe_only);
            }
            _ => panic!("expected Goal::Routed for observe_only switch_task"),
        }
    }

    #[test]
    fn fired_events_separate_reminders_from_pending_execution() {
        for (kind, flag, expected) in [
            ("remind", Some(false), false),
            ("execute", Some(false), true),
            ("execute", Some(true), true),
            ("execute", None, true),
        ] {
            let mut item =
                json!({"id":"s1","title":"Fixture","kind":kind,"prompt":"Synthetic reminder"});
            if let Some(flag) = flag {
                item["requires_confirm"] = json!(flag);
            }
            let payload = json!({"schedule":item}).to_string();
            let event = parse_schedule_sse_event("schedule.fired", &payload).unwrap();
            let mut pending = std::collections::HashMap::new();
            let alert = schedule_alert(
                serde_json::from_value(event["schedule"].clone()).unwrap(),
                &mut pending,
            );
            assert_eq!(alert["op"], "schedule_fired");
            assert_eq!(alert["needs_confirm"], expected);
            assert_eq!(pending.contains_key("s1"), expected);
            if !expected {
                assert!(
                    alert["message"]
                        .as_str()
                        .unwrap()
                        .contains("Synthetic reminder")
                );
            }
        }
        let cancelled = parse_schedule_sse_event("schedule.cancelled", r#"{"id":"s1"}"#).unwrap();
        assert_eq!(cancelled, json!({"op":"schedule_cancelled","id":"s1"}));
    }

    #[test]
    fn schedule_sse_buffer_reassembles_split_utf8_chinese_title() {
        let payload = "event: schedule.created\ndata: {\"schedule\":{\"id\":\"s1\",\"title\":\"喝水提醒\"}}\n\n";
        let bytes = payload.as_bytes();
        let needle = "喝".as_bytes();
        let pos = bytes
            .windows(needle.len())
            .position(|w| w == needle)
            .unwrap();
        let mut sse = decision::SseBuffer::default();
        assert!(sse.push(&bytes[..pos + 1]).is_empty());
        let events = sse.push(&bytes[pos + 1..]);
        assert_eq!(events.len(), 1);
        let msg = parse_schedule_sse_event(&events[0].0, &events[0].1).unwrap();
        assert_eq!(msg["op"], "schedule_created");
        assert_eq!(msg["schedule"]["title"], "喝水提醒");
    }

    #[test]
    fn in_call_typing_is_allowed_only_for_live_computer_calls_and_never_fixtures() {
        assert!(allow_in_call_typing(false, true, "rtc", true));
        assert!(!allow_in_call_typing(true, true, "rtc", true));
        assert!(!allow_in_call_typing(false, true, "rtc", false));
        assert!(!allow_in_call_typing(false, true, "text", true));
        assert!(!allow_in_call_typing(false, false, "rtc", true));
    }
}
