#![cfg_attr(not(test), windows_subsystem = "windows")]

#[macro_use]
mod i18n;
mod actions;
mod audio_io;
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

/// Normalize speech and call-control preferences when switching models or
/// runtimes via the quick picker so incompatible Codex/Helium speech routes
/// cannot linger after the agent changes. Preserves the Computer Use toggle.
fn normalize_quick_model_prefs(prefs: &mut preferences::Preferences, next_choice: host::Choice) {
    prefs.choice = next_choice;
    if prefs.speech == preferences::Speech::Helium && !helium::selected(&prefs.choice) {
        prefs.speech = preferences::Speech::Local;
    }
    if prefs.choice.agent != "codex" {
        if prefs.speech == preferences::Speech::Codex {
            prefs.speech = preferences::Speech::Local;
        }
        prefs.call_control = false;
    }
}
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
        name: String,
        schedule_expr: String,
        prompt: String,
        expected_revision: u64,
    },
    QuickModel {
        agent: String,
        model: String,
    },
}
#[derive(Copy, Clone)]
enum Lane {
    View,
    Voice(u64),
    Window(u64),
    Plan(u64),
    Undo(u64),
    Duplex(u64),
    Schedule(u64),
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

/// Filter out raw JSON / route envelopes so GuideKit's on-screen `Mark::Reply`
/// card only ever writes clean human-readable replies.
fn guide_readable_text(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{')
        || trimmed.starts_with('[')
        || trimmed.starts_with("```")
        || trimmed.contains("\"permission_mode\"")
        || trimmed.contains("\"ready\":true")
    {
        return None;
    }
    Some(trimmed)
}

impl App {
    fn fixture_scoped(&self) -> bool {
        self.only.is_some() || computer::exchange::enabled()
    }
    fn computer_active(&self) -> bool {
        if self.voice_kind == "rtc" {
            self.prefs.controls_call()
        } else {
            self.prefs.computer
        }
    }
    fn reveal_panel(&self) {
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
    fn callback(&self, lane: Lane) -> Emit {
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
    fn show(&self, value: Value) {
        let _ = self
            .hud
            .evaluate_script(&format!("window.receive({value})"));
    }
    fn warn(&mut self, message: &str) {
        self.show(json!({"op":"warning","message":message}));
    }
    fn ensure_desktop_guide(&mut self) -> Option<&guide_overlay::DesktopGuideWriter> {
        if self.desktop_guide.is_none() {
            self.desktop_guide = guide_overlay::DesktopGuideWriter::start();
        }
        self.desktop_guide.as_ref()
    }
    fn screen_note_active(&self) -> bool {
        self.screen_note_until
            .is_some_and(|until| Instant::now() < until)
    }
    fn guide_handwrite_screen_note(&mut self, text: &str, ttl_secs: u64) {
        duplex::remember_screen_note(text);
        self.last_screen_note = Some(text.to_owned());
        if let Some(writer) = self.ensure_desktop_guide() {
            writer.handwrite_on_screen(text);
            let until = Instant::now() + Duration::from_secs(ttl_secs);
            self.screen_note_until = Some(until);
            self.desktop_guide_clear_at = Some(until);
        }
    }
    fn run_close_app(&mut self, app_query: String) {
        let target_key = decision::process(&app_query);
        if self
            .target
            .as_ref()
            .is_some_and(|t| decision::process(&t.app_name) == target_key)
            && (self.busy || self.computer_updates.is_some())
        {
            self.withdraw(true, false);
        }
        self.guide_write_reply(
            &tr!("ui.guide.reply_ack"),
            &tr!("ui.guide.closing_app", app = app_query),
            None,
            Some(6),
        );
        let emit = self.callback(Lane::Schedule(self.goal_epoch));
        let query_owned = app_query;
        tokio::spawn(async move {
            match cua::close_app_windows(&query_owned).await {
                Ok(outcome) if outcome.closed == 0 && outcome.remaining == 0 => {
                    emit(json!({
                        "op": "assistant",
                        "message": tr!("ui.guide.close_app_not_running", app = query_owned),
                    }));
                }
                Ok(outcome) if outcome.remaining == 0 => {
                    emit(json!({
                        "op": "assistant",
                        "message": tr!("ui.guide.closed_app", app = outcome.app_name),
                    }));
                }
                Ok(outcome) => {
                    emit(json!({
                        "op": "assistant",
                        "message": tr!("ui.guide.close_app_prompt", app = outcome.app_name),
                    }));
                }
                Err(err) => {
                    emit(json!({
                        "op": "warning",
                        "message": tr!("ui.guide.close_app_failed", app = query_owned, error = format!("{err:#}")),
                    }));
                }
            }
        });
    }
    fn guide_write_reply(
        &mut self,
        title: &str,
        body: &str,
        status: Option<&str>,
        ttl_secs: Option<u64>,
    ) {
        if self.screen_note_active() {
            return;
        }
        let Some(clean) = guide_readable_text(body) else {
            if let Some(st) = status.and_then(guide_readable_text) {
                self.guide_update_status(title, st);
            }
            return;
        };
        let clean = clean.to_owned();
        if let Some(writer) = self.ensure_desktop_guide() {
            writer.write_reply(title, &clean, status);
            self.desktop_guide_clear_at = ttl_secs.map(|s| Instant::now() + Duration::from_secs(s));
        }
    }
    fn guide_stream_reply(&mut self, title: &str, body: &str, status: Option<&str>) {
        if self.screen_note_active() {
            return;
        }
        let Some(clean) = guide_readable_text(body) else {
            return;
        };
        let clean = clean.to_owned();
        if let Some(writer) = self.ensure_desktop_guide() {
            writer.stream_reply(title, &clean, status);
            self.desktop_guide_clear_at = None;
        }
    }
    fn guide_update_status(&mut self, title: &str, status: &str) {
        if self.screen_note_active() {
            return;
        }
        let Some(clean) = guide_readable_text(status) else {
            return;
        };
        let clean = clean.to_owned();
        if let Some(writer) = self.ensure_desktop_guide() {
            writer.update_status(title, &clean);
            self.desktop_guide_clear_at = None;
        }
    }
    fn guide_finish_stream(
        &mut self,
        title: &str,
        final_text: Option<&str>,
        ttl_secs: Option<u64>,
    ) {
        if self.screen_note_active() {
            return;
        }
        let clean = final_text.and_then(guide_readable_text).map(str::to_owned);
        if let Some(writer) = self.desktop_guide.as_ref() {
            writer.finish_stream(title, clean.as_deref());
            self.desktop_guide_clear_at = ttl_secs.map(|s| Instant::now() + Duration::from_secs(s));
        } else if let Some(text) = clean {
            self.guide_write_reply(title, &text, None, ttl_secs);
        }
    }
    fn guide_clear(&mut self, reason: guidekit::presentation::CancelReason) {
        self.desktop_guide_clear_at = None;
        self.screen_note_until = None;
        self.live_reply_buf.clear();
        if let Some(writer) = self.desktop_guide.as_ref() {
            writer.clear(reason);
        }
    }
    /// Skydive-style `< 10 ms` local fast-path for instant desktop actions that
    /// should never wait 5–25s on CueMesh/LLM turns or freeze a running task:
    /// 1. Explicit on-screen handwriting / clear ink (`"手写 DCC MCP"`, `"手写的那种"`,
    ///    `"把 DCC MCP 写在屏幕上"`, `"擦掉"`) -> 60fps GuideKit GPU ink overlay
    /// 2. Explicit close/quit ANY desktop app (`"关闭 Discord"`, `"关闭飞书"`,
    ///    `"关闭 Slack"`, `"退出 Maya"`) -> universal native `WM_CLOSE`
    /// 3. Mid-turn parallel launch of another app (`"打开 Maya"` while Blender is busy)
    ///    or instant mid-turn enqueue for a multi-step task on another app.
    fn try_handle_instant_action(&mut self, text: &str, utterance_id: Option<&str>) -> bool {
        // 1a. Clear on-screen GuideKit ink/note ("擦掉", "清屏").
        if (self.screen_note_active() || self.desktop_guide_clear_at.is_some())
            && duplex::is_clear_screen_ink(text)
        {
            if let Some(id) = utterance_id {
                self.parallel_dispatched_utterance = Some(id.to_owned());
            }
            self.guide_clear(guidekit::presentation::CancelReason::Stop);
            self.show(json!({
                "op": "assistant",
                "message": tr!("ui.guide.screen_cleared"),
            }));
            return true;
        }
        // 1b. Follow-up handwriting style request ("呃,手写的那种", "改成手写").
        if duplex::is_handwrite_followup(text)
            && let Some(prev) = self.last_screen_note.clone()
        {
            if let Some(id) = utterance_id {
                self.parallel_dispatched_utterance = Some(id.to_owned());
            }
            diag::record(
                "live.screen_handwrite_followup",
                json!({
                    "utterance_id": utterance_id,
                    "text": diag::preview(&prev, 80),
                }),
            );
            self.guide_handwrite_screen_note(&prev, 18);
            self.show(json!({
                "op": "assistant",
                "message": tr!("ui.guide.screen_handwritten", text = prev),
            }));
            return true;
        }
        // 1c. On-screen handwriting via GuideKit 60fps GPU ink overlay (works during active tasks!).
        if let Some(req) = duplex::parse_screen_write_request(text) {
            if let Some(id) = utterance_id {
                self.parallel_dispatched_utterance = Some(id.to_owned());
            }
            diag::record(
                "live.screen_write",
                json!({
                    "utterance_id": utterance_id,
                    "handwrite": req.handwrite,
                    "text": diag::preview(&req.text, 80),
                }),
            );
            self.last_screen_note = Some(req.text.clone());
            self.guide_handwrite_screen_note(&req.text, 18);
            self.show(json!({
                "op": "assistant",
                "message": tr!("ui.guide.screen_handwritten", text = req.text),
            }));
            return true;
        }
        if !self.files.is_empty() || self.consent.locked() {
            return false;
        }
        // 2. Universal native fast close (`WM_CLOSE` / `osascript`, including minimized apps!)
        // without redundant AI V-ask confirmation.
        if let Some(app_query) = duplex::parse_close_app(text) {
            if let Some(id) = utterance_id {
                self.parallel_dispatched_utterance = Some(id.to_owned());
            }
            self.run_close_app(app_query);
            return true;
        }
        // 3. Mid-turn parallel background launch or instant enqueue for a DIFFERENT app
        // without calling `extra.hold()` or stalling the running task.
        if self.busy
            && self.prefs.direct
            && (self.prefs.computer || self.computer_active())
            && !self.pending
            && let Some(fast) = duplex::fast_local_execute(text, &[])
            && !fast.app.is_empty()
        {
            let active_proc = self
                .target
                .as_ref()
                .map(|t| decision::process(&t.app_name))
                .unwrap_or_default();
            let req_proc = decision::process(&fast.app);
            if !req_proc.is_empty() && req_proc != active_proc {
                if let Some(id) = utterance_id {
                    self.parallel_dispatched_utterance = Some(id.to_owned());
                }
                if fast.launch && duplex::is_pure_launch_goal(&fast.goal, &fast.app) {
                    let app_label = fast.app.clone();
                    self.guide_write_reply(
                        &tr!("ui.guide.reply_ack"),
                        &tr!("ui.guide.launching_bg", app = app_label),
                        None,
                        Some(6),
                    );
                    let emit = self.callback(Lane::Schedule(self.goal_epoch));
                    let host = self.agent.host.clone();
                    tokio::spawn(async move {
                        match cua::launch_app_detached(&app_label).await {
                            Ok((resolved, _pid)) => {
                                host.register_launched_app_in_background(
                                    resolved.clone(),
                                    Some(app_label.clone()),
                                );
                                emit(json!({
                                    "op": "assistant",
                                    "message": tr!("ui.guide.launched_bg", app = resolved),
                                }));
                            }
                            Err(err) => {
                                emit(json!({
                                    "op": "warning",
                                    "message": tr!("ui.guide.launch_bg_failed", app = app_label, error = format!("{err:#}")),
                                }));
                            }
                        }
                    });
                    return true;
                }
                self.enqueue_routed_task(fast.goal, Some(fast.app), fast.launch, fast.observe_only);
                return true;
            }
        }
        false
    }
    fn handle_schedule_intent(&mut self, cls: duplex::TurnDecision, raw: &str) {
        if self.consent.locked() {
            self.warn(&tr!("app.schedule.offline"));
            return;
        }
        if cls.has_mixed_reminder() {
            let reminder = duplex::TurnDecision {
                kind: duplex::DuplexKind::Schedule,
                schedule: cls.schedule,
                ..Default::default()
            };
            self.handle_schedule_intent(reminder, raw);
            if cls.tasks.is_empty() {
                let app = (!cls.app.is_empty()).then_some(cls.app);
                self.enqueue_routed_task(cls.goal, app, cls.launch, cls.observe_only);
            } else {
                for goal in cls.tasks {
                    self.enqueue_routed_task(goal, None, false, cls.observe_only);
                }
            }
            self.drain_task_queue();
            return;
        }
        let intent = cls.schedule.unwrap_or_default();
        match intent.op.as_str() {
            "list" => {
                let pending: Vec<&dcc_skydive::cuemesh::ScheduleItem> = self
                    .schedules
                    .iter()
                    .filter(|s| s.enabled && s.status == "pending")
                    .collect();
                let msg = if pending.is_empty() {
                    tr!("app.schedule.list_empty")
                } else {
                    let items = pending
                        .iter()
                        .take(4)
                        .map(|s| s.title.as_str())
                        .collect::<Vec<_>>()
                        .join(" / ");
                    tr!(
                        "app.schedule.list_header",
                        count = pending.len(),
                        items = items
                    )
                };
                self.show(json!({"op":"assistant","message":msg}));
            }
            "cancel" => {
                let needle = intent.cancel_query.trim().to_ascii_lowercase();
                let target = self
                    .schedules
                    .iter()
                    .find(|s| {
                        s.enabled
                            && s.status == "pending"
                            && !needle.is_empty()
                            && (s.title.to_ascii_lowercase().contains(&needle)
                                || s.prompt.to_ascii_lowercase().contains(&needle))
                    })
                    .or_else(|| {
                        self.schedules
                            .iter()
                            .find(|s| s.enabled && s.status == "pending")
                    })
                    .cloned();
                if let Some(item) = target {
                    let host = self.agent.host.clone();
                    let emit = self.callback(Lane::Schedule(self.goal_epoch));
                    let confirm_msg = tr!("app.schedule.cancelled", title = item.title);
                    tokio::spawn(async move {
                        let result = async {
                            let client = host.connect().await?;
                            client.delete_schedule(&item.id).await?;
                            let items = client.list_schedules().await.ok();
                            Ok::<_, anyhow::Error>(items)
                        }
                        .await;
                        match result {
                            Ok(Some(items)) => {
                                emit(json!({"op":"schedule_snapshot","items":items}));
                                emit(json!({"op":"assistant","message":confirm_msg}));
                            }
                            Ok(None) => {
                                emit(json!({"op":"schedule_cancelled","id":item.id}));
                                emit(json!({"op":"assistant","message":confirm_msg}));
                            }
                            Err(err) => emit(json!({
                                "op": "warning",
                                "message": tr!("app.schedule.cancel_failed", error = format!("{err:#}")),
                            })),
                        }
                    });
                } else {
                    self.show(json!({"op":"assistant","message":tr!("app.schedule.not_found")}));
                }
            }
            _ => {
                let prompt = if intent.prompt.trim().is_empty() {
                    if cls.goal.trim().is_empty() {
                        raw.to_owned()
                    } else {
                        cls.goal
                    }
                } else {
                    intent.prompt
                };
                let kind = if intent.kind == "execute" {
                    "execute".to_string()
                } else {
                    "remind".to_string()
                };
                let title =
                    (!intent.title.trim().is_empty()).then(|| intent.title.trim().to_string());
                let target_app = (!intent.target_app.trim().is_empty())
                    .then(|| intent.target_app.trim().to_string())
                    .or_else(|| (!cls.app.is_empty()).then_some(cls.app));
                let req = dcc_skydive::cuemesh::CreateScheduleRequest {
                    title: title.clone(),
                    kind: Some(kind.clone()),
                    prompt: prompt.clone(),
                    target_app,
                    requires_confirm: Some(
                        kind == "execute" || intent.requires_confirm.unwrap_or(false),
                    ),
                    delay_seconds: intent.delay_seconds,
                    run_at: None,
                    cron: intent.cron.filter(|s| !s.trim().is_empty()),
                    one_shot: None,
                };
                let host = self.agent.host.clone();
                let emit = self.callback(Lane::Schedule(self.goal_epoch));
                let display_title =
                    title.unwrap_or_else(|| prompt.chars().take(28).collect::<String>());
                let delay = intent.delay_seconds;
                let confirm_msg = match delay {
                    Some(sec) if sec >= 60 && sec % 60 == 0 => {
                        tr!(
                            "app.schedule.created_in",
                            minutes = sec / 60,
                            title = display_title
                        )
                    }
                    Some(sec) => {
                        tr!(
                            "app.schedule.created_sec",
                            seconds = sec,
                            title = display_title
                        )
                    }
                    None => tr!("app.schedule.created", title = display_title),
                };
                tokio::spawn(async move {
                    let result = async {
                        let client = host.connect().await?;
                        let created = client.create_schedule(&req).await?;
                        Ok::<_, anyhow::Error>(created)
                    }
                    .await;
                    match result {
                        Ok(created) => {
                            emit(json!({"op":"schedule_created","schedule":created}));
                            emit(json!({"op":"assistant","message":confirm_msg}));
                        }
                        Err(err) => emit(json!({
                            "op": "warning",
                            "message": tr!("app.schedule.create_failed", error = format!("{err:#}")),
                        })),
                    }
                });
            }
        }
    }
    fn enter_exec_island(&mut self) {
        if self.exec_docked {
            return;
        }
        self.saved_panel_pos = panel_position::dock_top_center(&self.panel);
        let allow_hud_capture = std::env::var("DCC_BUDDY_HUD_ALLOW_CAPTURE")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"));
        if !allow_hud_capture {
            platform::set_capture_excluded(&self.panel, true);
        }
        self.exec_docked = true;
        if !self.yielded && !self.hidden_for_input {
            platform::rejoin_topmost(&self.panel);
        }
        self.show(json!({"op":"exec_island","active":true}));
    }
    fn exit_exec_island(&mut self) {
        if !self.exec_docked {
            return;
        }
        self.exec_docked = false;
        platform::set_capture_excluded(&self.panel, false);
        if let Some(prev) = self.saved_panel_pos.take() {
            self.panel.set_outer_position(prev);
            place_on_screen(&self.panel, false);
        }
        self.show(json!({"op":"exec_island","active":false}));
    }
    fn start_schedule_listener(&mut self) {
        if self.schedule_listener_started || self.consent.locked() || !self.files.is_empty() {
            return;
        }
        self.schedule_listener_started = true;
        let host = self.agent.host.clone();
        let emit = self.callback(Lane::Schedule(self.goal_epoch));
        let stagger = self.prefs.computer || self.prefs.controls_call() || self.prefs.share_text;
        tokio::spawn(async move {
            if stagger {
                tokio::time::sleep(Duration::from_secs(4)).await;
            }
            let mut backoff_secs = 2u64;
            loop {
                let connected = match host.connect().await {
                    Ok(client) => client,
                    Err(_) => {
                        tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                        backoff_secs = (backoff_secs * 2).min(10);
                        continue;
                    }
                };
                let mut resp = match connected.open_schedule_events().await {
                    Ok(resp) => {
                        backoff_secs = 2;
                        resp
                    }
                    Err(_) => {
                        tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                        backoff_secs = (backoff_secs * 2).min(10);
                        continue;
                    }
                };
                let mut sse = decision::SseBuffer::default();
                loop {
                    let chunk = match resp.chunk().await {
                        Ok(Some(bytes)) => bytes,
                        Ok(None) | Err(_) => break,
                    };
                    for (event_name, raw) in sse.push(&chunk) {
                        if let Some(msg) = parse_schedule_sse_event(&event_name, &raw) {
                            emit(msg);
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                backoff_secs = (backoff_secs * 2).min(10);
            }
        });
    }
    fn clear(&mut self) {
        self.hide = None;
        self.hud_active = false;
        self.hud_rect = None;
        self.guide_yielded = false;
        let _ = self.overlay.evaluate_script("jarvis({clear:true})");
        platform::overlay(&self.guide, None);
    }
    fn stop_voice(&mut self, mode: Mode) {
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
    fn clear_draft(&mut self) {
        if self.consent.clear() {
            self.show(json!({"op":"draft_cleared"}))
        }
    }
    fn binding(&self) -> Option<cua::Binding> {
        self.only
            .or_else(|| self.target.as_ref().map(|t| (t.pid, t.window_id)))
            .or(self.prior)
    }
    fn resume(&mut self, id: u64, computer_once: bool) -> Result<()> {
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
    fn revoke_for_replacement(&mut self, already_stopped: bool) {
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
    fn offer_replacement(&mut self, new_request: &str, file: bool) -> Result<()> {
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
    fn reset(&mut self) {
        self.cut_early = false;
        self.visual_goal = None;
        self.withdraw(false, false)
    }
    fn withdraw(&mut self, keep_input: bool, paused: bool) {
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
        self.goal_epoch += 1;
        self.goal_aliases = Default::default();
        self.goal_submitted_hints = Default::default();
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
    fn start(&mut self, input: Source) -> Result<()> {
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

    fn agent_target(&mut self) -> Result<Option<u32>> {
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
    fn dial(&mut self, device: String, sample: Option<PathBuf>) -> Result<()> {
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
    fn listen(&mut self, device: String) -> Result<()> {
        if self.prefs.speech == preferences::Speech::Codex {
            self.dial(device, None)
        } else {
            self.start(Source::Local(device))
        }
    }
    fn trigger_undo(&mut self, steps: usize, followup: Option<String>) -> Result<()> {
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
    fn submit(&mut self, text: &str, file: bool) -> Result<()> {
        self.submit_input(text, file, None, false)
    }
    fn submit_input(
        &mut self,
        text: &str,
        file: bool,
        audio: Option<String>,
        voice_final: bool,
    ) -> Result<()> {
        ensure!(
            !text.trim().is_empty() && text.len() <= 2048,
            "{}",
            tr!("app.err.describe_action")
        );
        use interruption::Request;
        let cut = voice_final && std::mem::take(&mut self.cut_early);
        let mut replacement = false;
        let text = match interruption::parse(text) {
            Some(Request::Quiet) => {
                self.command(Command::Interrupt)?;
                return Ok(());
            }
            Some(Request::Hangup) => {
                self.command(Command::Hangup)?;
                return Ok(());
            }
            Some(req @ (Request::Stop | Request::Pause)) => {
                if !cut {
                    self.withdraw(false, req == Request::Pause);
                }
                return Ok(());
            }
            Some(Request::Replace(next)) => {
                self.revoke_for_replacement(cut);
                if !self.task_queue.is_empty() {
                    self.task_queue.clear();
                    self.show(json!({"op":"task_queue","count":0}));
                }
                timing::mark("replacement_received");
                if !file && self.try_handle_instant_action(next, None) {
                    return Ok(());
                }
                if self.prefs.direct
                    && (self.prefs.computer || self.prefs.share_text)
                    && !file
                    && !self.consent.locked()
                {
                    let routing = decision::Routing {
                        known: None,
                        only: self.only,
                        allow_model: true,
                        from_file: false,
                        replacement: false,
                    };
                    self.plan_with_permission(
                        decision::Goal::Text(next.to_owned()),
                        routing,
                        self.prefs.computer,
                    );
                    return Ok(());
                }
                if self.prefs.computer || self.visual_goal.is_some() {
                    return self.offer_replacement(next, file);
                }
                replacement = true;
                next
            }
            None if cut => {
                self.warn(&tr!("app.warn.paused_unclear"));
                return Ok(());
            }
            None => text,
        };
        let cmd = intent::parse(text);
        if cmd == Some(Intent::Stop) {
            self.reset();
            return Ok(());
        }
        let allow_in_call_typing =
            allow_in_call_typing(file, self.remote, self.voice_kind, self.computer_active());
        ensure!(
            !self.remote
                || allow_in_call_typing
                || matches!(cmd, Some(Intent::Confirm | Intent::Cancel | Intent::Clear)),
            "{}",
            tr!("app.err.finish_call_or_task")
        );
        if self.consent.waiting() && cmd == Some(Intent::Cancel) {
            self.clear_draft();
            return Ok(());
        }
        if cmd == Some(Intent::Cancel) && self.busy {
            self.reset();
            return Ok(());
        }
        if self.busy {
            if !file && self.try_handle_instant_action(text, None) {
                self.show(json!({"op":"user","text":text}));
                return Ok(());
            }
            if !file
                && let Some(extra) = &self.computer_updates
                && extra.pending_takeover()
            {
                if extra.answer_takeover_speech(text) {
                    self.show(json!({"op":"user","text":text}));
                }
                return Ok(());
            }
            if !file
                && let Some(extra) = &self.computer_updates
                && extra.pending_safety()
            {
                if extra.answer_safety_speech(text) {
                    self.show(json!({"op":"user","text":text}));
                } else {
                    self.show(json!({"op":"status","transient":true,"message":tr!("computer.review_needed", purpose = text)}));
                }
                return Ok(());
            }
            if file {
                if let Some(extra) = &self.computer_updates {
                    ensure!(
                        self.armed_fixture && self.only.is_some(),
                        "{}",
                        tr!("app.err.fixture_auth_required")
                    );
                    self.armed_fixture = false;
                    extra.add(text)?;
                    self.show(json!({"op":"armed","value":false}));
                    timing::mark("visual_goal_updated");
                    self.show(json!({"op":"user","text":text}));
                    self.show(
                        json!({"op":"computer_status","message":tr!("app.status.amend_retained")}),
                    );
                    return Ok(());
                }
                bail!("{}", tr!("app.err.busy_command_not_queued"));
            }
            if self.consent.locked() {
                bail!("{}", tr!("app.err.busy_command_not_queued"));
            }
            if duplex::is_pure_breath_filler(text) {
                return Ok(());
            }
            self.show(json!({"op":"user","text":text}));
            self.show(json!({"op":"status","transient":true,"message":tr!("app.duplex.thinking")}));
            let (d_epoch, mut rx) = self.duplex.begin();
            let emit = self.callback(Lane::Duplex(d_epoch));
            let agent = self.agent.clone();
            let utterance = text.to_owned();
            let active_app = self
                .target
                .as_ref()
                .map(|t| t.app_name.clone())
                .unwrap_or_default();
            let active_goal = self.visual_goal.clone().unwrap_or_default();
            tokio::spawn(async move {
                let windows = duplex::snapshot_windows_fast().await;
                let active_brief = Some(duplex::ActiveTaskBrief {
                    app: active_app,
                    goal: active_goal,
                });
                match duplex::classify_turn(
                    &agent,
                    &utterance,
                    &windows,
                    active_brief,
                    None,
                    &mut rx,
                    &emit,
                )
                .await
                {
                    Ok(decision) => emit(json!({
                        "op": "duplex_mid_turn",
                        "ok": true,
                        "decision": decision,
                        "raw": utterance,
                    })),
                    Err(err) => emit(json!({
                        "op": "duplex_mid_turn",
                        "ok": false,
                        "error": format!("{err:#}"),
                        "raw": utterance,
                    })),
                }
            });
            return Ok(());
        }
        ensure!(
            !file || cmd != Some(Intent::Confirm),
            "{}",
            tr!("app.err.recording_cannot_confirm")
        );
        if let Some(intent @ (Intent::Confirm | Intent::Cancel | Intent::Clear)) = cmd {
            ensure!(self.bound, "{}", tr!("app.err.no_pending_action"));
            if intent == Intent::Confirm {
                ensure!(self.pending, "{}", tr!("app.err.no_pending_action"))
            }
            self.pending = false;
            if intent == Intent::Confirm {
                timing::mark("confirmation_received")
            }
            return self.submit_window(intent, text);
        }
        ensure!(!self.pending, "{}", tr!("app.err.resolve_pending_first"));
        if !file
            && audio.is_none()
            && let Some(undo_cmd) = rollback::parse_undo_command(text)
        {
            self.clear_draft();
            self.show(json!({"op":"user","text":text}));
            return match undo_cmd {
                rollback::UndoCommand::Pure { steps } => self.trigger_undo(steps, None),
                rollback::UndoCommand::WithFollowup { steps, followup } => {
                    self.trigger_undo(steps, Some(followup))
                }
            };
        }
        self.clear_draft();
        self.show(json!({"op":"user","text":text}));
        if !file && audio.is_none() && self.try_handle_instant_action(text, None) {
            return Ok(());
        }
        self.guide_write_reply(
            &tr!("ui.guide.reply_working"),
            text,
            Some(&tr!("ui.guide.starting_parallel")),
            None,
        );
        let is_audio = audio.is_some();
        if is_audio {
            self.consent.require_network()?;
            ensure!(
                self.prefs.speech == preferences::Speech::Helium
                    && helium::selected(&self.agent.choice),
                "{}",
                tr!("app.err.no_raw_audio_route")
            );
        }
        let routing = decision::Routing {
            known: self.binding(),
            only: if replacement {
                self.binding()
            } else {
                self.only
            },
            allow_model: !self.consent.locked()
                && (is_audio || self.prefs.share_text || self.prefs.computer),
            from_file: file,
            replacement,
        };
        let goal = audio
            .map(|wave| decision::Goal::Audio {
                wave,
                transcript: text.to_owned(),
            })
            .unwrap_or_else(|| decision::Goal::Text(text.to_owned()));
        if allow_in_call_typing {
            self.plan_with_permission(goal, routing, true);
        } else {
            self.plan(goal, routing);
        }
        Ok(())
    }
    fn plan(&mut self, goal: decision::Goal, routing: decision::Routing) {
        self.plan_with_permission(goal, routing, false);
    }
    /// Line up an additional independent task without disturbing the running one.
    /// Physical keyboard/mouse input is a single shared resource, so tasks run
    /// back-to-back, but the user never has to wait to speak the next request.
    fn enqueue_task(&mut self, goal: String) {
        self.enqueue_routed_task(goal, None, false, false);
    }
    fn enqueue_routed_task(
        &mut self,
        goal: String,
        app: Option<String>,
        launch: bool,
        observe_only: bool,
    ) {
        let goal = goal.trim().to_owned();
        if goal.is_empty() {
            return;
        }
        match task_queue::push_task(
            &mut self.task_queue,
            task_queue::QueuedTask {
                goal: goal.clone(),
                app,
                launch,
                observe_only,
            },
        ) {
            Some(position) => {
                diag::record(
                    "task_queue.enqueued",
                    json!({"position": position, "goal": diag::preview(&goal, 72)}),
                );
                self.show(json!({"op":"task_queue","count":self.task_queue.len(),"added":goal,"position":position}));
            }
            None => self.warn(&tr!("app.queue.full_or_duplicate")),
        }
    }
    fn drain_task_queue(&mut self) {
        if self.task_queue.is_empty()
            || self.busy
            || self.pending
            || self.planning.is_some()
            || self.consent.waiting()
            || (self.remote && !self.computer_active())
            || self.closing.is_some()
        {
            return;
        }
        let Some(queued) = self.task_queue.pop_front() else {
            return;
        };
        diag::record(
            "task_queue.started",
            json!({"goal": diag::preview(&queued.goal, 72), "remaining": self.task_queue.len()}),
        );
        self.show(json!({"op":"task_queue","count":self.task_queue.len(),"started":queued.goal}));
        let routing = decision::Routing {
            known: None,
            only: self.only,
            allow_model: !self.consent.locked() && (self.prefs.share_text || self.prefs.computer),
            from_file: false,
            replacement: false,
        };
        let goal = queued_task_goal(queued);
        if self.prefs.direct && (self.prefs.computer || self.prefs.share_text) {
            self.plan_with_permission(goal, routing, self.prefs.computer);
        } else {
            self.plan(goal, routing);
        }
    }
    fn plan_with_permission(
        &mut self,
        goal: decision::Goal,
        routing: decision::Routing,
        computer_once: bool,
    ) {
        self.run_direct = self.prefs.direct
            && (!routing.replacement || computer_once)
            && (!routing.from_file
                || ((self.armed_fixture || (computer_once && routing.replacement))
                    && (self.only.is_some()
                        || (computer::exchange::enabled()
                            && matches!(&goal, decision::Goal::VisualCall { .. })))));
        if routing.from_file && routing.allow_model || !matches!(goal, decision::Goal::Text(_)) {
            self.armed_fixture = false;
            self.show(json!({"op":"armed","value":false}));
        }
        self.plan_epoch += 1;
        let epoch = self.plan_epoch;
        let (tx, rx) = tokio::sync::watch::channel(Mode::Listen);
        let esc_mode_tx = tx.clone();
        self.planning = Some(tx);
        self.busy = true;
        let goal_text = match &goal {
            decision::Goal::Text(words)
            | decision::Goal::Routed { text: words, .. }
            | decision::Goal::VisualCall { text: words, .. }
            | decision::Goal::Audio {
                transcript: words, ..
            } => words.clone(),
            decision::Goal::Live(_) => String::new(),
        };
        self.show(json!({"op":"working","goal":goal_text}));
        let proxy = self.proxy.clone();
        let speak = self.callback(Lane::Plan(epoch));
        let mut agent = self.agent.clone();
        let visual = (self.prefs.computer
            || computer_once
            || (matches!(&goal, decision::Goal::VisualCall { .. }) && self.computer_active()))
            && !self.consent.locked();
        agent.computer |= visual;
        self.visual_goal = visual.then_some(goal_text);
        let authorized = self.run_direct;
        self.computer_updates =
            visual.then(|| computer::Updates::with_tts_speaking(Arc::clone(&self.tts_speaking)));
        self.work_area = None;
        self.yielded = false;
        let updates = self.computer_updates.clone();
        let preview = self.preview.take();
        if visual {
            self.window_epoch += 1;
            self.session = None;
            self.bound = false;
            self.scope = None;
            self.clear();
        }
        let esc_watcher_enabled = visual && !routing.from_file;
        self.workers += 1;
        tokio::spawn(async move {
            let _double_esc = esc_watcher_enabled.then(|| {
                let esc_proxy = proxy.clone();
                computer::takeover::DoubleEscWatcher::start(esc_mode_tx, move || {
                    let _ = esc_proxy.send_event(EventMsg::DoubleEscStop(epoch));
                })
            });
            let result = if let Some(updates) = updates {
                if !authorized {
                    Err(anyhow::anyhow!("{}", tr!("app.err.unpermitted_input")))
                } else if computer::exchange::enabled() {
                    let mut rx = rx;
                    computer::exchange::run(goal, routing, &agent, updates, &mut rx, &speak)
                        .await
                        .map(decision::Decision::Computer)
                } else if let Some((name, cmd, caption)) = computer::spoken_edit(&goal) {
                    timing::mark("live_field_selected");
                    async {
                        let mut route = decision::route(name, cmd, caption, routing, &rx).await?;
                        if let decision::Decision::Route(t, scope, Intent::Act(action), _, read) =
                            &mut route
                        {
                            decision::allowed_application(&t.app_name)?;
                            *scope = session::FieldRead::scope(action)?;
                            if *scope == cua::Scope::Form {
                                timing::mark("live_form_selected");
                            }
                            if let Some(p) = preview {
                                *read = p.field(t).await?;
                            }
                        }
                        ensure!(
                            !rx.has_changed().unwrap_or(true),
                            "{}",
                            tr!("app.err.field_stopped")
                        );
                        ensure!(
                            updates.seal_if_idle(),
                            "{}",
                            tr!("app.err.field_paused_by_update")
                        );
                        Ok(route)
                    }
                    .await
                } else {
                    let mut rx = rx;
                    computer::run_decision(goal, routing, &agent, updates, &mut rx, &speak, preview)
                        .await
                }
            } else {
                decision::resolve(goal, routing, agent, rx, &speak).await
            };
            let _ = proxy.send_event(EventMsg::Decision(epoch, result));
        });
    }
    fn dispatch(&mut self, epoch: u64, result: Result<decision::Decision>) -> Result<()> {
        self.workers = self.workers.saturating_sub(1);
        if epoch != self.plan_epoch {
            return Ok(());
        }
        self.planning = None;
        self.visual_goal = None;
        self.busy = false;
        if self.computer_updates.is_some() || self.yielded {
            platform::yield_pointer(&self.panel, false);
            self.yielded = false;
        }
        self.guide_yielded = false;
        self.computer_updates = None;
        self.executing = false;
        self.exit_exec_island();
        self.last_computer_activity = Some(Instant::now());
        match result {
            Ok(decision::Decision::Computer(outcome)) => {
                diag::record(
                    "plan.completed",
                    json!({
                        "app": outcome.target.app_name,
                        "observed": outcome.observed,
                        "actions": outcome.actions,
                    }),
                );
                memory::record_turn(
                    &self.live_goal,
                    &outcome.target.app_name,
                    &self.live_goal,
                    &outcome.message,
                    outcome.observed,
                );
                self.prior = Some((outcome.target.pid, outcome.target.window_id));
                if outcome.actions > 0 {
                    self.journal.record(
                        outcome.target.clone(),
                        outcome.message.clone(),
                        outcome.actions,
                    );
                }
                let can_undo = self.journal.can_undo_for(self.only);
                self.target = Some(outcome.target);
                self.armed_fixture = false;
                self.run_direct = false;
                timing::mark(if outcome.observed {
                    "screen_result_observed"
                } else {
                    "screen_needs_review"
                });
                if self.hud_active {
                    let done_payload = json!({
                        "phase": if outcome.observed { "done" } else { "error" },
                        "note": outcome.message,
                        "stepStatus": if outcome.observed { "done" } else { "error" },
                    });
                    let _ = self
                        .overlay
                        .evaluate_script(&format!("jarvis({done_payload})"));
                    if let Some(rect) = self.hud_rect {
                        platform::overlay(&self.guide, Some(rect));
                    }
                    self.hud_active = false;
                    self.hide = Some(
                        Instant::now() + Duration::from_secs(if outcome.observed { 4 } else { 5 }),
                    );
                }
                if !self.hidden_for_input {
                    platform::ensure_topmost(&self.panel);
                }
                let guide_title = if outcome.observed {
                    tr!("ui.guide.reply_done")
                } else {
                    tr!("ui.guide.reply_error")
                };
                self.guide_write_reply(&guide_title, &outcome.message, None, Some(6));
                self.show(json!({"op":"result","message":outcome.message,"visual":true,"actions":outcome.actions,"warning":!outcome.observed,"can_undo":can_undo}));
                if let Some(binding) = self.only
                    && self.voice_kind == "rtc"
                    && self.remote
                    && self.computer_active()
                    && !self.consent.locked()
                    && self.files.is_empty()
                    && self.preview.is_none()
                    && self.session.is_none()
                    && !self.pending
                {
                    self.preview = Some(computer::Preview::begin(
                        binding,
                        self.callback(Lane::Voice(self.voice_epoch)),
                    ));
                }
            }
            Ok(decision::Decision::NeedsModel(text, routing)) => {
                let event = match self.consent.offer(
                    epoch,
                    &text,
                    routing,
                    self.window_epoch,
                    &self.agent.choice,
                ) {
                    consent::Prompt::Locked => json!({"op":"local_limit"}),
                    consent::Prompt::Ask => {
                        json!({"op":"request_consent","text":text,"id":epoch,"agent":self.agent.choice.agent,"computer":self.run_direct})
                    }
                };
                self.show(event);
            }
            Ok(decision::Decision::Route(t, scope, cmd, caption, read)) => {
                self.armed_fixture = false;
                self.run_direct = preferences::direct(&cmd, self.run_direct, false, false);
                ensure!(
                    self.only.is_none_or(|b| b == (t.pid, t.window_id)),
                    "{}",
                    tr!("app.err.outside_authorized_window")
                );
                if self.bound
                    && self.scope == Some(scope)
                    && self
                        .target
                        .as_ref()
                        .is_some_and(|old| old.pid == t.pid && old.window_id == t.window_id)
                {
                    return self.submit_window(cmd, &caption);
                }
                self.clear();
                self.window_epoch += 1;
                self.bound = false;
                self.queued = Some((cmd, caption));
                self.scope = Some(scope);
                self.workers += 1;
                self.busy = true;
                self.target = Some(t.clone());
                self.show(json!({"op":"binding","name":t.title,"pid":t.pid}));
                self.session = Some(session::Session::start(
                    t,
                    scope,
                    self.callback(Lane::Window(self.window_epoch)),
                    read,
                ));
            }
            other => {
                self.armed_fixture = false;
                self.run_direct = false;
                self.window_epoch += 1;
                self.session = None;
                self.scope = None;
                self.bound = false;
                self.target = None;
                match other {
                    Ok(decision::Decision::Ignored) => {
                        self.clear();
                        self.show(json!({"op":"ignored"}));
                    }
                    Ok(decision::Decision::Hangup) => {
                        self.clear();
                        self.command(Command::Hangup)?;
                    }
                    Ok(decision::Decision::Schedule { decision, raw }) => {
                        self.clear();
                        if !self.hidden_for_input {
                            platform::ensure_topmost(&self.panel);
                        }
                        self.handle_schedule_intent(*decision, &raw);
                    }
                    Ok(decision::Decision::Reply(message)) => {
                        self.clear();
                        if !self.hidden_for_input {
                            platform::ensure_topmost(&self.panel);
                        }
                        self.guide_write_reply(
                            &tr!("ui.guide.reply_speaking"),
                            &message,
                            None,
                            Some(8),
                        );
                        self.show(json!({"op":"result","message":message,"unbound":true}))
                    }
                    Ok(decision::Decision::ScreenWrite(text)) => {
                        self.clear();
                        if !self.hidden_for_input {
                            platform::ensure_topmost(&self.panel);
                        }
                        self.guide_handwrite_screen_note(&text, 20);
                        let msg = tr!("ui.guide.screen_handwritten", text = text);
                        self.show(json!({"op":"result","message":msg,"unbound":true}))
                    }
                    Ok(decision::Decision::ClearScreen) => {
                        self.clear();
                        self.guide_clear(guidekit::presentation::CancelReason::Stop);
                        let msg = tr!("ui.guide.screen_cleared");
                        self.show(json!({"op":"result","message":msg,"unbound":true}))
                    }
                    Ok(decision::Decision::CloseApp(app_query)) => {
                        self.clear();
                        if !self.hidden_for_input {
                            platform::ensure_topmost(&self.panel);
                        }
                        if self.files.is_empty() && !self.consent.locked() {
                            self.run_close_app(app_query);
                        }
                    }
                    Err(e) => {
                        timing::mark("plan_failed");
                        let err_text = format!("{e:#}");
                        diag::record(
                            "plan.failed",
                            json!({"error": diag::preview(&err_text, 160)}),
                        );
                        self.guide_write_reply(
                            &tr!("ui.guide.reply_error"),
                            &err_text,
                            None,
                            Some(5),
                        );
                        if self.hud_active
                            && let Some(rect) = self.hud_rect
                        {
                            let err_payload = json!({"phase":"error","error":err_text});
                            let _ = self
                                .overlay
                                .evaluate_script(&format!("jarvis({err_payload})"));
                            platform::overlay(&self.guide, Some(rect));
                            self.hud_active = false;
                            self.hide = Some(Instant::now() + Duration::from_secs(5));
                        } else {
                            self.clear();
                        }
                        if !self.hidden_for_input {
                            platform::ensure_topmost(&self.panel);
                        }
                        self.show(json!({"op":"plan_failed","message":err_text}))
                    }
                    _ => unreachable!(),
                }
            }
        }
        Ok(())
    }
    fn submit_window(&mut self, intent: Intent, caption: &str) -> Result<()> {
        let edit = intent == Intent::Confirm;
        let hide = intent == Intent::Confirm && self.scope == Some(Scope::Pointer);
        self.session
            .as_ref()
            .context(tr!("app.err.reconnect_target"))?
            .submit(intent, caption.to_owned())?;
        self.executing = edit;
        if hide {
            self.panel.set_visible(false);
            self.hidden_for_input = true;
        }
        self.busy = true;
        self.clear();
        self.show(json!({"op":"working","goal":caption}));
        Ok(())
    }
    fn restore_panel(&mut self) {
        if self.hidden_for_input {
            self.hidden_for_input = false;
            platform::show_without_activation(&self.panel);
        }
    }
    fn hotkey(&mut self, id: u32, pressed: bool) -> Result<()> {
        use hotkeys::Function::*;
        let Some(action) = self.shortcuts.action(id) else {
            return Ok(());
        };
        if action == PushToTalk {
            if pressed {
                if self.voice_kind == "ptt" {
                    return Ok(());
                }
                ensure!(self.voice.is_none(), "{}", tr!("app.err.hangup_before_ptt"));
                self.start(Source::Push(self.device.clone()))?;
            } else if self.voice_kind == "ptt"
                && let Some(v) = &self.voice
            {
                v.signal(Mode::Release)
            }
            return Ok(());
        }
        if !pressed {
            return Ok(());
        }
        match action {
            Stop => self.reset(),
            Hangup => self.command(Command::Hangup)?,
            Interrupt => self.command(Command::Interrupt)?,
            Approve | Cancel
                if self
                    .computer_updates
                    .as_ref()
                    .is_some_and(computer::Updates::pending_takeover) =>
            {
                if let Some(current) = &self.computer_updates {
                    current.answer_takeover_ui(None, action == Approve, None);
                }
            }
            Approve | Cancel
                if self
                    .computer_updates
                    .as_ref()
                    .is_some_and(computer::Updates::pending_safety) =>
            {
                if let Some(current) = &self.computer_updates {
                    current.answer_safety_ui(None, action == Approve);
                }
            }
            Approve | Cancel
                if self
                    .computer_updates
                    .as_ref()
                    .is_some_and(computer::Updates::pending_focus) =>
            {
                if let Some(current) = &self.computer_updates {
                    current.answer_focus(None, action == Approve);
                }
            }
            Approve | Cancel if self.pending => self.submit(
                &if action == Approve {
                    tr!("app.action.confirm")
                } else {
                    tr!("app.action.cancel")
                },
                false,
            )?,
            Approve | Cancel => (),
            _ => {
                if matches!(action, Chat | NewChat | Messages | Settings) {
                    self.reveal_panel();
                }
                self.show(json!({"op":"shortcut","action":action}));
            }
        }
        Ok(())
    }
    fn command(&mut self, cmd: Command) -> Result<()> {
        match cmd {
            Command::Hotkeys { bindings } => {
                ensure!(
                    self.voice_kind != "ptt",
                    "{}",
                    tr!("app.err.release_ptt_key")
                );
                let result = self.shortcuts.save(bindings);
                self.show(json!({"op":"keys","hotkeys":self.shortcuts.info(),"error":result.err().map(|e|e.to_string())}));
            }
            Command::Limit => {
                ensure!(
                    !self.busy && !self.pending && !self.remote && self.planning.is_none(),
                    "{}",
                    tr!("app.err.wait_current_task")
                );
                let t = self
                    .target
                    .as_ref()
                    .context(tr!("app.err.say_app_or_task_first"))?;
                let binding = (t.pid, t.window_id);
                self.only = Some(binding);
                self.journal.retain_target(binding);
                self.clear_draft();
                self.show(json!({"op":"limited","only":self.only,"can_undo":self.journal.can_undo_for(self.only)}));
            }
            Command::NewChat => {
                ensure!(
                    !self.busy && !self.pending && !self.remote,
                    "{}",
                    tr!("app.err.stop_before_new_chat")
                );
                self.reset();
                self.guide_clear(guidekit::presentation::CancelReason::Stop);
                self.parallel_dispatched_utterance = None;
                self.journal.clear();
                self.agent.new_chat();
                if !self.limit_from_host {
                    self.only = None;
                }
                self.show(json!({"op":"new_session","only":self.only}));
            }
            Command::Device { name } => self.device = name,
            Command::Painted { stage } => match stage.as_str() {
                "starting" => timing::mark("start_rendered"),
                "partial" => timing::mark("partial_rendered"),
                "rtc_caption" => timing::mark("rtc_caption_rendered"),
                "user" => timing::mark("transcript_rendered"),
                "live_final" => timing::mark("live_transcript_rendered"),
                "visual_result" => timing::mark("visual_result_rendered"),
                "approval" => timing::mark("approval_rendered"),
                "verified" => timing::mark("verified_rendered"),
                _ => (),
            },
            Command::Ready => {
                timing::mark("ready");
                platform::ensure_topmost(&self.panel);
                let input_info = if self.files.is_empty() {
                    audio_io::input_details()
                } else {
                    Vec::new()
                };
                let inputs: Vec<String> = input_info.iter().map(|d| d.name.clone()).collect();
                diag::record(
                    "app.ready",
                    json!({
                        "version": env!("CARGO_PKG_VERSION"),
                        "build": build_info(),
                        "speech": self.prefs.speech,
                        "media": self.prefs.media,
                        "computer": self.prefs.computer,
                        "call_control": self.prefs.call_control,
                        "choice": self.agent.choice,
                        "inputs": input_info,
                    }),
                );
                let names: Vec<_> = self
                    .files
                    .iter()
                    .filter_map(|p| p.file_name())
                    .map(|n| n.to_string_lossy())
                    .collect();
                self.show(
                    json!({"op":"ready","build":build_info(),"inputs":inputs,"files":names,"hotkeys":self.shortcuts.info(),
                    "available":recognizer::model_dir().join("tokens.txt").is_file(),
                    "choice":self.agent.choice,"prefs":self.prefs,"outputMuted":self.output_muted.load(std::sync::atomic::Ordering::Acquire),
                    "localOnly":self.consent.locked(),"online":!self.consent.locked(),"only":self.only,
                    "heliumInstalled":helium::installed(),"canArm":!self.files.is_empty()&&self.fixture_scoped(),
                    "exchange":computer::exchange::description(),"canUndo":self.journal.can_undo_for(self.only)}),
                );
                if !self.consent.locked() {
                    if (self.prefs.computer || self.prefs.controls_call() || self.prefs.share_text)
                        && self.initial_prompt.is_none()
                    {
                        self.agent.computer = self.prefs.computer || self.prefs.controls_call();
                        self.agent.warm_in_background();
                    }
                    if self.files.is_empty() {
                        cua::warm_apps_in_background();
                        dcc_ecosystem::warm_in_background();
                        let host = self.agent.host.clone();
                        let choice = self.agent.choice.clone();
                        let emit = self.callback(Lane::View);
                        let defer_catalog = self.prefs.computer
                            || self.prefs.controls_call()
                            || self.prefs.share_text;
                        tokio::spawn(async move {
                            // Let standalone native-voice CueMesh prewarm finish without
                            // competing against a second embedded catalog server at t = 0.
                            if defer_catalog {
                                tokio::time::sleep(Duration::from_secs(4)).await;
                            }
                            if let Ok(data) = host.catalog(&choice).await {
                                emit(data);
                            }
                        });
                        self.start_schedule_listener();
                    }
                }
                if let Some(prompt) = self.initial_prompt.take()
                    && self.only.is_some()
                    && self.prefs.direct
                    && self.prefs.computer
                    && !self.consent.locked()
                {
                    let trimmed = prompt.trim().to_owned();
                    if !trimmed.is_empty() {
                        self.show(json!({"op":"user","text":trimmed}));
                        let routing = decision::Routing {
                            known: None,
                            only: self.only,
                            allow_model: true,
                            from_file: false,
                            replacement: false,
                        };
                        self.plan_with_permission(decision::Goal::Text(trimmed), routing, true);
                    }
                }
                if std::mem::take(&mut self.start_listening) {
                    if inputs.is_empty() {
                        self.show(json!({"op":"shortcut","action":"chat"}));
                        self.warn(&tr!("app.warn.mic_unavailable_text_open"));
                    } else {
                        self.listen(String::new())?;
                    }
                }
            }
            Command::Catalog { agent } => {
                self.consent.require_network()?;
                let mut choice = self.agent.choice.clone();
                if choice.agent != agent {
                    choice = if agent == helium::AGENT {
                        helium::choice()
                    } else {
                        host::Choice {
                            agent,
                            ..Default::default()
                        }
                    }
                }
                let host = self.agent.host.clone();
                let emit = self.callback(Lane::View);
                tokio::spawn(async move {
                    match host.catalog(&choice).await {
                        Ok(data) => emit(data),
                        Err(err) => emit(json!({"op":"warning","message":err.to_string()})),
                    }
                });
            }
            Command::ArmFixture => {
                ensure!(
                    self.fixture_scoped()
                        && !self.files.is_empty()
                        && self.prefs.direct
                        && (!self.busy || self.computer_updates.is_some())
                        && !self.pending
                        && self.voice.is_none(),
                    "{}",
                    tr!("app.err.fixture_scope_required")
                );
                self.armed_fixture = !self.armed_fixture;
                self.show(json!({"op":"armed","value":self.armed_fixture}));
            }
            Command::Configure { mut prefs } => {
                ensure!(
                    !self.busy && self.voice.is_none() && !self.pending,
                    "{}",
                    tr!("app.err.limit_before_switch_config")
                );
                prefs.validate()?;
                if self.consent.locked() {
                    ensure!(
                        prefs.speech == preferences::Speech::Local
                            && !prefs.computer
                            && !prefs.call_control
                            && !prefs.share_text
                            && prefs.choice == self.agent.choice,
                        "{}",
                        tr!("app.err.local_only_no_remote")
                    );
                } else if prefs.choice.agent == "codex" {
                    prefs.choice.effort =
                        host::sanitize_codex_effort(&prefs.choice.model, &prefs.choice.effort);
                }
                let language_changed = prefs.language != self.prefs.language;
                let next_locale = i18n::detect(Some(&prefs.language));
                let locale_changed = next_locale != i18n::locale();
                if self.files.is_empty()
                    && !self.consent.locked()
                    && self.agent.host.desktop.is_none()
                {
                    prefs.store()?;
                }
                self.clear_draft();
                self.armed_fixture = false;
                self.agent.choose(prefs.choice.clone());
                self.prefs = prefs;
                if !self.consent.locked()
                    && self.files.is_empty()
                    && (self.prefs.computer || self.prefs.controls_call() || self.prefs.share_text)
                {
                    self.agent.computer = self.prefs.computer || self.prefs.controls_call();
                    self.agent.warm_in_background();
                }
                if language_changed || locale_changed {
                    i18n::set_locale(next_locale);
                    self.guide.set_title(&tr!("common.window.guide"));
                    let _ = self.hud.load_html(&render_hud_html());
                    let _ = self.overlay.load_html(&render_overlay_html());
                } else {
                    self.show(
                        json!({"op":"configured","choice":self.agent.choice,"prefs":self.prefs}),
                    );
                }
            }
            Command::Undo => {
                self.trigger_undo(1, None)?;
            }
            Command::ExpandIsland => {
                self.exit_exec_island();
            }
            Command::ScheduleCancel { id } => {
                self.pending_fired_schedules.remove(&id);
                if self.consent.locked() {
                    self.warn(&tr!("app.schedule.offline"));
                } else {
                    let host = self.agent.host.clone();
                    let emit = self.callback(Lane::Schedule(self.goal_epoch));
                    tokio::spawn(async move {
                        let result = async {
                            let client = host.connect().await?;
                            client.delete_schedule(&id).await?;
                            let items = client.list_schedules().await.ok();
                            Ok::<_, anyhow::Error>(items)
                        }
                        .await;
                        match result {
                            Ok(Some(items)) => {
                                emit(json!({"op":"schedule_snapshot","items":items}));
                            }
                            Ok(None) => {
                                emit(json!({"op":"schedule_cancelled","id":id}));
                            }
                            Err(err) => emit(json!({
                                "op": "warning",
                                "message": tr!("app.schedule.cancel_failed", error = format!("{err:#}")),
                            })),
                        }
                    });
                }
            }
            Command::ScheduleFire { id } => {
                if self.consent.locked() {
                    self.warn(&tr!("app.schedule.offline"));
                } else {
                    let host = self.agent.host.clone();
                    let emit = self.callback(Lane::Schedule(self.goal_epoch));
                    tokio::spawn(async move {
                        let result = async {
                            let client = host.connect().await?;
                            client.fire_schedule(&id).await?;
                            Ok::<_, anyhow::Error>(())
                        }
                        .await;
                        if let Err(err) = result {
                            emit(json!({
                                "op": "warning",
                                "message": tr!("app.schedule.fire_failed", error = format!("{err:#}")),
                            }));
                        }
                    });
                }
            }
            Command::ScheduleDismiss { id } => {
                self.pending_fired_schedules.remove(&id);
                if !self.busy && self.pending_fired_schedules.is_empty() {
                    self.exit_exec_island();
                }
            }
            Command::GoalSubmit {
                goal_id,
                content,
                idempotency_key,
                alias,
                silent,
            } => {
                if self.consent.locked() {
                    self.warn(&tr!("app.schedule.offline"));
                } else {
                    let host = self.agent.host.clone();
                    let agent_id = self.agent.choice.agent.clone();
                    let goal_aliases = Arc::clone(&self.goal_aliases);
                    let goal_submitted_hints = Arc::clone(&self.goal_submitted_hints);
                    let emit = self.callback(Lane::Schedule(self.goal_epoch));
                    tokio::spawn(async move {
                        let observed_goal_id = goal_id.clone();
                        let known_aliases =
                            goal_aliases.lock().map(|m| m.clone()).unwrap_or_default();
                        let result = async {
                            let client = host.connect().await?;
                            let authority =
                                personal_goal::GoalAuthority::from_client(&client, &agent_id)?;
                            let goal = personal_agent_core::policy::Goal {
                                id: goal_id.clone(),
                                scope: "personal.goal".into(),
                                active: true,
                                allow_proactive: true,
                            };
                            let trigger = personal_agent_core::policy::Trigger {
                                id: format!("trig-{idempotency_key}"),
                                goal_id,
                                idempotency_key,
                                requested_scope: "personal.goal".into(),
                                actionable: true,
                            };
                            let user_task = Some(personal_agent_core::http_adapter::UserTaskHint {
                                intent: personal_agent_core::http_adapter::UserTaskIntent::New,
                                alias,
                                target_id: None,
                                summary: None,
                            });
                            authority
                                .submit_goal_checked_with_hints(
                                    personal_goal::GoalSubmitRequest {
                                        goal,
                                        trigger,
                                        content,
                                        notification: personal_goal::notification_mode_for_evidence(
                                            silent,
                                        ),
                                        user_task,
                                    },
                                    &known_aliases,
                                    &goal_submitted_hints,
                                )
                                .await
                                .map_err(anyhow::Error::from)
                        }
                        .await;
                        match result {
                            Ok((receipt, resolved_hint)) => {
                                // Record alias ownership from the hint actually sent upstream
                                // (which may come from idempotent retry replay), never from
                                // unvalidated retry input.
                                if let (Some(a), Some(task_id)) = (
                                    resolved_hint.as_ref().and_then(|h| h.alias.as_deref()),
                                    receipt.user_task_id.as_deref(),
                                ) {
                                    let key = a.trim().to_ascii_lowercase();
                                    if !key.is_empty()
                                        && let Ok(mut map) = goal_aliases.lock()
                                    {
                                        map.entry(key).or_insert_with(|| {
                                            personal_goal::ObservedAlias {
                                                user_task_id: task_id.to_string(),
                                                goal_id: observed_goal_id.clone(),
                                            }
                                        });
                                    }
                                }
                                if receipt.goal_id.as_deref() == Some(observed_goal_id.as_str()) {
                                    emit(json!({
                                        "op": "goal_receipt",
                                        "receipt": receipt,
                                    }))
                                }
                            }
                            Err(err) => emit(json!({
                                "op": "warning",
                                "message": format!("{err:#}"),
                            })),
                        }
                    });
                }
            }
            Command::GoalCancel {
                run_id,
                idempotency_key,
            } => {
                if self.consent.locked() {
                    self.warn(&tr!("app.schedule.offline"));
                } else {
                    let host = self.agent.host.clone();
                    let agent_id = self.agent.choice.agent.clone();
                    let emit = self.callback(Lane::Schedule(self.goal_epoch));
                    tokio::spawn(async move {
                        let result = async {
                            let client = host.connect().await?;
                            let authority =
                                personal_goal::GoalAuthority::from_client(&client, &agent_id)?;
                            authority
                                .cancel_run(run_id.clone(), idempotency_key)
                                .await
                                .map_err(anyhow::Error::from)
                        }
                        .await;
                        match result {
                            Ok(status) => emit(json!({
                                "op": "goal_receipt",
                                "receipt": {
                                    "run_id": run_id,
                                    "status": status,
                                },
                            })),
                            Err(err) => emit(json!({
                                "op": "warning",
                                "message": format!("{err:#}"),
                            })),
                        }
                    });
                }
            }
            Command::GoalResume {
                user_task_id,
                content,
                idempotency_key,
                existing_status,
                alias,
            } => {
                if self.consent.locked() {
                    self.warn(&tr!("app.schedule.offline"));
                } else {
                    let host = self.agent.host.clone();
                    let agent_id = self.agent.choice.agent.clone();
                    let goal_submitted_hints = Arc::clone(&self.goal_submitted_hints);
                    let emit = self.callback(Lane::Schedule(self.goal_epoch));
                    tokio::spawn(async move {
                        let result = async {
                            let client = host.connect().await?;
                            let authority =
                                personal_goal::GoalAuthority::from_client(&client, &agent_id)?;
                            authority
                                .resume_or_reopen_with_hints(
                                    None,
                                    content,
                                    idempotency_key,
                                    user_task_id,
                                    &existing_status,
                                    alias,
                                    &goal_submitted_hints,
                                )
                                .await
                                .map_err(anyhow::Error::from)
                        }
                        .await;
                        match result {
                            Ok((receipt, _)) => emit(json!({
                                "op": "goal_receipt",
                                "receipt": receipt,
                            })),
                            Err(err) => emit(json!({
                                "op": "warning",
                                "message": format!("{err:#}"),
                            })),
                        }
                    });
                }
            }
            Command::GoalPause {
                schedule_id,
                name,
                schedule_expr,
                prompt,
                expected_revision,
            } => {
                if self.consent.locked() {
                    self.warn(&tr!("app.schedule.offline"));
                } else {
                    let host = self.agent.host.clone();
                    let agent_id = self.agent.choice.agent.clone();
                    let emit = self.callback(Lane::Schedule(self.goal_epoch));
                    tokio::spawn(async move {
                        let result = async {
                            let client = host.connect().await?;
                            let authority =
                                personal_goal::GoalAuthority::from_client(&client, &agent_id)?;
                            authority
                                .pause_schedule(
                                    personal_agent_core::http_adapter::ScheduleRequest {
                                        id: schedule_id,
                                        name,
                                        schedule_expr,
                                        prompt,
                                        enabled: false,
                                    },
                                    expected_revision,
                                )
                                .await
                                .map_err(anyhow::Error::from)
                        }
                        .await;
                        match result {
                            Ok(record) => emit(json!({
                                "op": "goal_receipt",
                                "receipt": {
                                    "schedule_id": record.id,
                                    "schedule_revision": record.revision,
                                    "enabled": record.enabled,
                                },
                            })),
                            Err(err) => emit(json!({
                                "op": "warning",
                                "message": format!("{err:#}"),
                            })),
                        }
                    });
                }
            }
            Command::ScheduleConfirm { id, approve } => {
                let item = self.pending_fired_schedules.remove(&id);
                if approve && self.consent.locked() {
                    self.warn(&tr!("app.schedule.offline"));
                }
                if approve
                    && !self.consent.locked()
                    && !self.consent.waiting()
                    && let Some(item) = item
                {
                    let app = item.target_app.filter(|s| !s.trim().is_empty());
                    self.enqueue_routed_task(item.prompt, app, true, false);
                    self.drain_task_queue();
                } else if !self.busy && self.pending_fired_schedules.is_empty() {
                    self.exit_exec_island();
                }
            }
            Command::QuickModel { agent, model } => {
                ensure!(
                    !self.busy && !self.pending && !self.remote,
                    "{}",
                    tr!("app.err.limit_before_switch_model")
                );
                self.consent.require_network()?;
                let mut next_prefs = self.prefs.clone();
                let next_choice = if agent == helium::AGENT {
                    helium::choice()
                } else if next_prefs.choice.agent == agent {
                    let mut c = next_prefs.choice.clone();
                    c.model = model;
                    if c.agent == "codex" {
                        c.effort = host::sanitize_codex_effort(&c.model, &c.effort);
                    }
                    c
                } else {
                    // Clear runtime-specific effort/tier when switching across
                    // agents so incompatible options never reject scoped_run.
                    host::Choice {
                        agent,
                        model,
                        effort: String::new(),
                        tier: String::new(),
                    }
                };
                normalize_quick_model_prefs(&mut next_prefs, next_choice);
                next_prefs.validate()?;
                if self.files.is_empty()
                    && !self.consent.locked()
                    && self.agent.host.desktop.is_none()
                {
                    next_prefs.store()?;
                }
                self.clear_draft();
                self.armed_fixture = false;
                self.agent.choose(next_prefs.choice.clone());
                self.prefs = next_prefs;
                if self.files.is_empty() && (self.prefs.computer || self.prefs.share_text) {
                    self.agent.warm_in_background();
                }
                self.show(json!({"op":"configured","choice":self.agent.choice,"prefs":self.prefs,"quick":true}));
            }
            Command::Continue { id, computer } => self.resume(id, computer)?,
            Command::FocusReview { id, approve } => {
                if let Some(current) = &self.computer_updates {
                    current.answer_focus(Some(&id), approve);
                }
            }
            Command::SafetyReview { id, approve } => {
                if let Some(current) = &self.computer_updates {
                    current.answer_safety_ui(Some(&id), approve);
                }
            }
            Command::TakeoverResume {
                id,
                resume,
                instruction,
            } => {
                if let Some(current) = &self.computer_updates {
                    current.answer_takeover_ui(Some(&id), resume, instruction);
                }
            }
            Command::Review { id, approve } => {
                if self.pending && id == self.review_id {
                    self.submit(
                        &if approve {
                            tr!("app.action.confirm")
                        } else {
                            tr!("app.action.cancel")
                        },
                        false,
                    )?;
                }
            }
            Command::Dismiss { id } => {
                if self.consent.dismiss(id) {
                    self.show(json!({"op":"draft_cleared"}))
                }
            }
            Command::Shape { rects } => {
                platform::shape(&self.panel, &rects);
                self.shaped_rect = panel_position::shaped_bounds(&self.panel, &rects);
            }
            Command::Drag => {
                let _ = self.panel.drag_window();
            }
            Command::Stop => self.reset(),
            Command::Close => {
                diag::record(
                    "app.closing",
                    json!({
                        "busy": self.busy,
                        "executing": self.executing,
                        "voice_kind": self.voice_kind,
                        "workers": self.workers,
                    }),
                );
                self.closing = Some(Instant::now() + Duration::from_secs(12));
                self.stop_voice(Mode::Stop);
                self.reset();
                self.panel.set_visible(false);
            }
            Command::Submit { text } => self.submit(&text, false)?,
            Command::Listen { device } => self.listen(device)?,
            Command::Playback { index } => {
                ensure!(
                    !self.busy && !self.pending && !self.consent.waiting(),
                    "{}",
                    tr!("app.err.finish_current_task")
                );
                self.start(Source::Playback(
                    self.files
                        .get(index)
                        .context(tr!("app.err.preview_only_assigned"))?
                        .clone(),
                ))?;
            }
            Command::File { index } => {
                timing::mark("playback_requested");
                self.start(Source::File(
                    self.files
                        .get(index)
                        .context(tr!("app.err.audio_file_unavailable"))?
                        .clone(),
                ))?;
            }
            Command::Call { device } => self.dial(device, None)?,
            Command::TestCall { index } => {
                let f = self
                    .files
                    .get(index)
                    .context(tr!("app.err.no_synthetic_sample"))?
                    .clone();
                self.dial(String::new(), Some(f))?;
            }
            Command::RtcEvent { id, state, sdp } => {
                if id == self.voice_epoch
                    && state.len() <= 32
                    && let Some(tx) = &self.desktop_events
                {
                    if state == "connected" {
                        timing::mark("rtc_transport_connected");
                    }
                    let _ = tx.try_send(desktop_peer::Event { state, sdp });
                }
            }
            Command::RtcMetrics { id, metrics } => {
                if id == self.voice_epoch && metrics.is_object() {
                    diag::record("rtc.metrics", metrics);
                }
            }
            Command::Ask { text } => {
                ensure!(
                    !text.trim().is_empty() && text.len() <= 8192,
                    "{}",
                    tr!("app.err.enter_cuemesh_task")
                );
                let pid = self.agent_target()?;
                self.show(json!({"op":"user","text":text}));
                self.start(Source::Text(self.agent.clone(), pid, text))?;
            }
            Command::Hangup => {
                self.clear_draft();
                if !self.task_queue.is_empty() {
                    self.task_queue.clear();
                    self.show(json!({"op":"task_queue","count":0}));
                }
                self.duplex.cancel_all();
                if self.busy || self.planning.is_some() || self.computer_updates.is_some() {
                    self.withdraw(false, false);
                }
                self.exit_exec_island();
                if matches!(self.voice_kind, "rtc" | "ptt" | "mic" | "sample") {
                    self.stop_voice(Mode::Hangup)
                }
            }
            Command::Mute { muted } => {
                if muted {
                    self.preview = None;
                }
                if matches!(self.voice_kind, "mic" | "rtc" | "ptt")
                    && let Some(v) = &self.voice
                {
                    v.signal(if muted { Mode::Mute } else { Mode::Listen })
                }
            }
            Command::Output { muted } => {
                self.output_muted
                    .store(muted, std::sync::atomic::Ordering::Release);
                self.show(json!({"op":"output","muted":muted}));
                if self.desktop_events.is_some() {
                    self.show(json!({"op":"rtc_output","id":self.voice_epoch,"silent":muted}));
                }
            }
            Command::TtsState { speaking } => {
                self.tts_speaking
                    .store(speaking, std::sync::atomic::Ordering::Release);
            }
            Command::Interrupt => {
                if self.voice_kind == "rtc"
                    && let Some(v) = &self.voice
                {
                    v.signal(Mode::Quiet)
                }
                self.show(json!({"op":"tts_barge_in"}));
                if self.voice_kind == "sample" {
                    self.stop_voice(Mode::Hangup)
                }
            }
        }
        Ok(())
    }
    fn update(&mut self, lane: Lane, mut value: Value) -> Result<()> {
        let op = value["op"].as_str().unwrap_or_default();
        if matches!(op, "released" | "ended") {
            self.workers = self.workers.saturating_sub(1);
        }
        match lane {
            Lane::Plan(id) if id != self.plan_epoch => {
                if op == "backend" {
                    self.show(value)
                } else if op == "computer_yield"
                    && value["active"] == false
                    && (self.yielded || self.computer_updates.is_none())
                {
                    if self.yielded {
                        platform::yield_pointer(&self.panel, false);
                        self.yielded = false;
                    }
                    self.guide_yielded = false;
                    if !self.hidden_for_input {
                        platform::ensure_topmost(&self.panel);
                    }
                }
                return Ok(());
            }
            Lane::Voice(id) if id != self.voice_epoch => {
                if op == "backend" {
                    self.show(value)
                }
                return Ok(());
            }
            Lane::Window(id) if id != self.window_epoch => {
                if op == "released" {
                    self.show(value)
                }
                return Ok(());
            }
            Lane::Undo(id) if id != self.undo_epoch => {
                if op == "undo_done"
                    && let (Some(pid), Some(window), Some(entry_id), Some(applied)) = (
                        value["target_pid"].as_u64(),
                        value["target_window"].as_u64(),
                        value["entry_id"].as_u64(),
                        value["applied_steps"].as_u64(),
                    )
                    && applied > 0
                {
                    self.journal
                        .consume_applied((pid as u32, window), entry_id, applied as usize);
                }
                return Ok(());
            }
            Lane::Duplex(id) if !self.duplex.is_live(id) => return Ok(()),
            Lane::Schedule(id) if id != self.goal_epoch => return Ok(()),
            _ => (),
        }
        match op {
            "enqueue_tasks" => {
                if let Some(items) = value["tasks"].as_array() {
                    for item in items {
                        if let Some(goal) = item.as_str() {
                            self.enqueue_task(goal.to_owned());
                        }
                    }
                }
                return Ok(());
            }
            "island_mode" => {
                self.show(value);
                return Ok(());
            }
            "schedule_snapshot" => {
                if let Ok(items) = serde_json::from_value::<Vec<dcc_skydive::cuemesh::ScheduleItem>>(
                    value["items"].clone(),
                ) {
                    self.schedules = items;
                    self.show(json!({"op":"schedules","items":self.schedules}));
                }
                return Ok(());
            }
            "schedule_created" => {
                if let Ok(item) = serde_json::from_value::<dcc_skydive::cuemesh::ScheduleItem>(
                    value["schedule"].clone(),
                ) {
                    self.schedules.retain(|s| s.id != item.id);
                    self.schedules.insert(0, item);
                    self.show(json!({"op":"schedules","items":self.schedules}));
                }
                return Ok(());
            }
            "schedule_cancelled" => {
                if let Some(id) = value["id"].as_str() {
                    self.schedules.retain(|s| s.id != id);
                    self.pending_fired_schedules.remove(id);
                    self.show(json!({"op":"schedules","items":self.schedules}));
                }
                return Ok(());
            }
            "schedule_fired" => {
                if let Ok(item) = serde_json::from_value::<dcc_skydive::cuemesh::ScheduleItem>(
                    value["schedule"].clone(),
                ) {
                    self.schedules.retain(|s| s.id != item.id);
                    if !item.one_shot && item.enabled {
                        self.schedules.push(item.clone());
                    }
                    self.show(json!({"op":"schedules","items":self.schedules}));
                    let alert = schedule_alert(item, &mut self.pending_fired_schedules);
                    self.enter_exec_island();
                    self.show(alert);
                }
                return Ok(());
            }
            "computer_hud" => {
                if let Ok(rect) = serde_json::from_value::<[i32; 4]>(value["rect"].clone()) {
                    self.hud_rect = Some(rect);
                }
                if value["guidekit"] == true {
                    // GuideKit owns the 60fps D3D11/D2D/DComp GPU canvas directly
                    // with WDA_EXCLUDEFROMCAPTURE; keep the legacy WebView2 guide hidden.
                    if self.hud_active {
                        platform::overlay(&self.guide, None);
                        self.hud_active = false;
                    }
                    if !self.yielded && !self.hidden_for_input {
                        platform::ensure_topmost(&self.panel);
                    }
                    return Ok(());
                }
                self.hud_active = true;
                self.hide = None;
                let _ = self.overlay.evaluate_script(&format!("jarvis({value})"));
                if !self.guide_yielded
                    && let Some(rect) = self.hud_rect
                {
                    platform::overlay(&self.guide, Some(rect));
                    if !self.yielded && !self.hidden_for_input {
                        platform::ensure_topmost(&self.panel);
                    }
                }
                return Ok(());
            }
            "computer_yield" => {
                let active = value["active"] == true;
                self.last_computer_activity = Some(Instant::now());
                if let Some(updates) = &self.computer_updates {
                    if let Ok(rect) = serde_json::from_value::<[i32; 4]>(value["rect"].clone())
                        && let Some(live_area) = panel_position::Rect::from_rect(rect)
                    {
                        self.work_area = Some(live_area);
                    }
                    if active {
                        // Always hide the click-through guide overlay during physical
                        // input yield — even during post-turn fade-out when `hud_active`
                        // is already false — so dcc-cua's occlusion fence never sees
                        // `DCC Buddy · 指引` above the target window.
                        platform::overlay(&self.guide, None);
                        self.guide_yielded = true;
                    } else if self.guide_yielded {
                        self.guide_yielded = false;
                        if self.hud_active
                            && let Some(rect) = self.hud_rect
                        {
                            platform::overlay(&self.guide, Some(rect));
                        }
                    }
                    let action_pt = serde_json::from_value::<[i32; 2]>(value["point"].clone()).ok();
                    let yield_now = active
                        && panel_position::needs_yield_for_action(
                            &self.panel,
                            self.shaped_rect,
                            self.work_area,
                            action_pt,
                            self.exec_docked,
                        );
                    if yield_now || yield_now != self.yielded {
                        platform::yield_pointer(&self.panel, yield_now);
                        self.yielded = yield_now;
                    }
                    if !active && !self.yielded && !self.hidden_for_input {
                        platform::ensure_topmost(&self.panel);
                    }
                    if let Some(seq) = value["seq"].as_u64() {
                        updates.acknowledge_yield(seq, yield_now);
                    }
                } else if !active {
                    if self.yielded {
                        platform::yield_pointer(&self.panel, false);
                        self.yielded = false;
                    }
                    if self.guide_yielded {
                        self.guide_yielded = false;
                        if self.hud_active
                            && let Some(rect) = self.hud_rect
                        {
                            platform::overlay(&self.guide, Some(rect));
                            if !self.hidden_for_input {
                                platform::ensure_topmost(&self.panel);
                            }
                        }
                    }
                }
                return Ok(());
            }
            "computer_dispatch" => {
                self.executing = true;
                self.last_computer_activity = Some(Instant::now());
                return Ok(());
            }
            "computer_bound" => {
                self.work_area =
                    serde_json::from_value::<cua::WindowBounds>(value["bounds"].clone())
                        .ok()
                        .and_then(|bounds| {
                            (bounds.width > 0 && bounds.height > 0)
                                .then(|| {
                                    panel_position::Rect::from_rect([
                                        bounds.x?,
                                        bounds.y?,
                                        bounds.width as i32,
                                        bounds.height as i32,
                                    ])
                                })
                                .flatten()
                        });
                self.enter_exec_island();
                if let (Some(pid), Some(window)) = (value["pid"].as_u64(), value["window"].as_u64())
                {
                    self.prior = Some((pid as u32, window))
                }
            }
            "focus_review" => {
                self.exit_exec_island();
            }
            "human_takeover_paused" => {
                self.enter_exec_island();
                if !self.yielded && !self.hidden_for_input {
                    platform::rejoin_topmost(&self.panel);
                }
                let pause_msg = value["message"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&tr!("computer.human_takeover_paused_hint"))
                    .to_owned();
                self.guide_write_reply(&tr!("ui.guide.reply_paused"), &pause_msg, None, None);
            }
            "computer_status" => {
                if !self.yielded && !self.hidden_for_input {
                    platform::ensure_topmost(&self.panel);
                }
                if let Some(msg) = value["message"].as_str() {
                    self.guide_update_status(&tr!("ui.guide.reply_working"), msg);
                }
            }
            "listening" => {
                if !self.yielded && !self.hidden_for_input {
                    platform::ensure_topmost(&self.panel);
                }
            }
            "assistant" => {
                if let Some(msg) = value["message"].as_str() {
                    self.guide_write_reply(&tr!("ui.guide.reply_speaking"), msg, None, Some(6));
                }
            }
            "screen_answer" => {
                if let Some(text) = value["text"].as_str().filter(|s| !s.trim().is_empty()) {
                    let title = value["title"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| tr!("ui.guide.screen_note_title"));
                    duplex::remember_screen_note(text);
                    self.last_screen_note = Some(text.to_owned());
                    if let Some(writer) = self.ensure_desktop_guide() {
                        writer.write_reply(&title, text, None);
                        let until = Instant::now() + Duration::from_secs(24);
                        self.screen_note_until = Some(until);
                        self.desktop_guide_clear_at = Some(until);
                    }
                    self.show(json!({"op":"assistant","message":text}));
                }
                return Ok(());
            }
            "screen_handwrite" => {
                if let Some(text) = value["text"].as_str().filter(|s| !s.trim().is_empty()) {
                    self.guide_handwrite_screen_note(text, 20);
                    self.show(json!({
                        "op": "assistant",
                        "message": tr!("ui.guide.screen_handwritten", text = text),
                    }));
                }
                return Ok(());
            }
            "screen_clear" => {
                self.screen_note_until = None;
                self.desktop_guide_clear_at = None;
                if let Some(writer) = &self.desktop_guide {
                    writer.clear(guidekit::presentation::CancelReason::Stop);
                }
                self.show(json!({
                    "op": "assistant",
                    "message": tr!("ui.guide.screen_cleared"),
                }));
                return Ok(());
            }
            "live"
                if self.remote
                    && (helium::selected(&self.agent.choice) || self.computer_active()) =>
            {
                match value["event"].as_str() {
                    Some("live.transcript.done") => {
                        let raw_text = value["data"]["text"].as_str().unwrap_or_default();
                        let script = diag::classify_script(raw_text);
                        diag::record(
                            "live.transcript",
                            json!({
                                "utterance_id": value["data"]["utteranceId"],
                                "script": script,
                                "chars": raw_text.chars().count(),
                                "preview": diag::preview(raw_text, 80),
                            }),
                        );
                        if script.is_likely_drift() {
                            diag::record(
                                "transcript.script_anomaly",
                                json!({
                                    "dominant": script.dominant,
                                    "unexpected": script.unexpected,
                                    "preview": diag::preview(raw_text, 80),
                                }),
                            );
                            // Drop pure foreign-script noise hallucinations (e.g. Hindi Devanagari
                            // on quiet remote mic static) before they can trigger bogus actions.
                            if script.cjk == 0 && script.latin == 0 {
                                diag::record(
                                    "transcript.script_dropped",
                                    json!({"dominant": script.dominant}),
                                );
                                return Ok(());
                            }
                            self.warn(&tr!("app.warn.transcript_drift"));
                        }
                        let normalized_owned = duplex::normalize_asr_transcript(raw_text);
                        let text = normalized_owned.as_str();
                        if text != raw_text.trim() {
                            diag::record(
                                "transcript.asr_normalized",
                                json!({
                                    "raw": diag::preview(raw_text, 64),
                                    "normalized": diag::preview(text, 64),
                                }),
                            );
                        }
                        use interruption::Request;
                        let cut = std::mem::take(&mut self.cut_early);
                        if !cut
                            && (self.busy || self.computer_updates.is_some())
                            && duplex::is_isolated_fragment(text)
                        {
                            diag::record(
                                "live.fragment_ignored",
                                json!({"preview": diag::preview(text, 32)}),
                            );
                            return Ok(());
                        }
                        if !cut
                            && self.files.is_empty()
                            && (self.busy || self.computer_updates.is_some())
                            && duplex::is_correction_utterance(text)
                            && let Some(extra) = &self.computer_updates
                        {
                            // Mid-turn correction ("是DCC-MCP啊" / "不是，是..."): amend the
                            // active task immediately and drop stale queued copies instead of
                            // piling up duplicate tasks behind the wrong search.
                            if !self.task_queue.is_empty() {
                                self.task_queue.clear();
                                self.show(json!({"op":"task_queue","count":0}));
                            }
                            diag::record(
                                "live.mid_turn_correction_applied",
                                json!({"correction": diag::preview(text, 80)}),
                            );
                            let _ = extra.accept(text);
                            self.guide_write_reply(&tr!("ui.guide.reply_ack"), text, None, Some(3));
                            return Ok(());
                        }
                        match interruption::parse(text) {
                            Some(action @ (Request::Stop | Request::Pause)) => {
                                if !self.task_queue.is_empty() {
                                    self.task_queue.clear();
                                    self.show(json!({"op":"task_queue","count":0}));
                                }
                                self.duplex.cancel_all();
                                if !cut {
                                    self.withdraw(true, action == Request::Pause);
                                }
                                return Ok(());
                            }
                            Some(Request::Replace(next)) => {
                                self.revoke_for_replacement(cut);
                                if !self.task_queue.is_empty() {
                                    self.task_queue.clear();
                                    self.show(json!({"op":"task_queue","count":0}));
                                }
                                self.duplex.cancel_all();
                                timing::mark("replacement_received");
                                let replace_utt = value["data"]["utteranceId"]
                                    .as_str()
                                    .filter(|s| !s.is_empty());
                                if self.files.is_empty()
                                    && self.try_handle_instant_action(next, replace_utt)
                                {
                                    return Ok(());
                                }
                                if self.prefs.direct
                                    && (self.prefs.computer || self.prefs.share_text)
                                    && self.files.is_empty()
                                    && !self.consent.locked()
                                {
                                    let routing = decision::Routing {
                                        known: None,
                                        only: self.only,
                                        allow_model: true,
                                        from_file: false,
                                        replacement: false,
                                    };
                                    self.plan_with_permission(
                                        decision::Goal::Text(next.to_owned()),
                                        routing,
                                        self.prefs.computer,
                                    );
                                    return Ok(());
                                }
                                return self.offer_replacement(next, !self.files.is_empty());
                            }
                            Some(Request::Quiet) => return self.command(Command::Interrupt),
                            Some(Request::Hangup) => return self.command(Command::Hangup),
                            None if cut => {
                                self.warn(&tr!("app.warn.paused_unclear"));
                                return Ok(());
                            }
                            None => (),
                        }
                        let id = value["data"]["utteranceId"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .context(tr!("app.err.missing_utterance_id"))?;
                        if self.live_utterance.as_deref() == Some(id) {
                            return Ok(());
                        }
                        if self.computer_active()
                            && self.live_utterance.is_some()
                            && self.parallel_dispatched_utterance.is_none()
                        {
                            ensure!(
                                self.live_goal.len() + text.len() <= 4096,
                                "{}",
                                tr!("app.err.task_too_long")
                            );
                            self.live_goal.push('\n');
                            self.live_goal.push_str(text);
                        } else {
                            self.live_goal = text.to_owned();
                        }
                        self.live_utterance = Some(id.into());
                        self.live_reply_buf.clear();
                        self.parallel_dispatched_utterance = None;
                        if self.files.is_empty() && self.try_handle_instant_action(text, Some(id)) {
                            return Ok(());
                        }
                        if let Some(extra) = &self.computer_updates {
                            extra.hold();
                        } else if let Some(preview) = self.preview.take() {
                            self.preview = Some(preview.prepare_field(&self.live_goal));
                        }
                        // Parallel Action-First Execution (Skydive-style): immediately kick
                        // off desktop commands at t = 0 ms straight into visual CUA instead
                        // of waiting 3–5s for a blind text router (which has no screenshot
                        // and often refuses with `{"ask":...}`).
                        if self.computer_active()
                            && self.files.is_empty()
                            && !self.pending
                            && !self.busy
                            && self.computer_updates.is_none()
                            && self.prefs.direct
                            && !self.consent.locked()
                        {
                            if let Some(fast) = duplex::fast_local_execute(text, &[]) {
                                self.parallel_dispatched_utterance = Some(id.to_owned());
                                diag::record(
                                    "live.parallel_dispatch",
                                    json!({
                                        "utterance_id": id,
                                        "mode": "fast_app",
                                        "app": fast.app,
                                        "launch": fast.launch,
                                        "goal": diag::preview(&fast.goal, 96),
                                    }),
                                );
                                self.guide_write_reply(
                                    &tr!("ui.guide.reply_ack"),
                                    text,
                                    Some(&tr!("ui.guide.starting_parallel")),
                                    None,
                                );
                                self.plan_with_permission(
                                    decision::Goal::Routed {
                                        app: fast.app,
                                        launch: fast.launch,
                                        text: fast.goal,
                                        observe_only: fast.observe_only,
                                    },
                                    decision::Routing {
                                        only: self.only,
                                        known: self.binding(),
                                        from_file: false,
                                        ..Default::default()
                                    },
                                    self.prefs.controls_call(),
                                );
                            } else if duplex::is_direct_visual_action(text) {
                                self.parallel_dispatched_utterance = Some(id.to_owned());
                                diag::record(
                                    "live.parallel_dispatch",
                                    json!({
                                        "utterance_id": id,
                                        "mode": "direct_visual",
                                        "goal": diag::preview(text, 96),
                                    }),
                                );
                                self.guide_write_reply(
                                    &tr!("ui.guide.reply_ack"),
                                    text,
                                    Some(&tr!("ui.guide.starting_parallel")),
                                    None,
                                );
                                self.plan(
                                    decision::Goal::Text(text.to_owned()),
                                    decision::Routing {
                                        only: self.only,
                                        known: self.binding(),
                                        allow_model: true,
                                        from_file: false,
                                        replacement: false,
                                    },
                                );
                            }
                        }
                    }
                    Some("live.approval.requested") if self.computer_active() => {
                        timing::mark("voice_approval_required");
                        self.withdraw(true, true);
                        self.warn(&tr!("app.warn.approval_required"));
                        return Ok(());
                    }
                    Some("live.interrupted" | "live.transcript.rejected") => {
                        self.preview = None;
                        self.live_utterance = None;
                        self.parallel_dispatched_utterance = None;
                        self.live_goal.clear();
                        self.guide_clear(guidekit::presentation::CancelReason::Stop);
                        if self
                            .computer_updates
                            .as_ref()
                            .is_some_and(computer::Updates::held)
                        {
                            self.withdraw(true, true);
                        }
                    }
                    Some("live.reply.delta") => {
                        if let Some(delta) = value["data"]["delta"].as_str()
                            && !delta.is_empty()
                            && self.live_reply_buf.len() < 2048
                        {
                            self.live_reply_buf.push_str(delta);
                            let buf = self.live_reply_buf.clone();
                            let title = if self.busy || self.computer_updates.is_some() {
                                tr!("ui.guide.reply_ack")
                            } else {
                                tr!("ui.guide.reply_speaking")
                            };
                            self.guide_stream_reply(&title, &buf, None);
                        }
                        return Ok(());
                    }
                    Some("live.reply.done") if value["proposal"].is_string() => {
                        let utt_str = value["utterance"].as_str().unwrap_or_default();
                        if !utt_str.is_empty()
                            && self.parallel_dispatched_utterance.as_deref() == Some(utt_str)
                        {
                            self.parallel_dispatched_utterance = None;
                            let _ = live_call::take_matching(
                                &mut self.live_utterance,
                                &value["utterance"],
                            );
                            self.live_goal.clear();
                            self.live_reply_buf.clear();
                            self.show(json!({"op":"live_plan"}));
                            return Ok(());
                        }
                        let reply_text = value["data"]["text"].as_str();
                        let still_running = self.busy || self.computer_updates.is_some();
                        let done_title = if still_running {
                            tr!("ui.guide.reply_ack")
                        } else {
                            tr!("ui.guide.reply_speaking")
                        };
                        self.guide_finish_stream(
                            &done_title,
                            reply_text,
                            (!still_running).then_some(6),
                        );
                        self.live_reply_buf.clear();
                        if !live_call::take_matching(&mut self.live_utterance, &value["utterance"])
                        {
                            timing::mark("stale_live_reply_dropped");
                            if self.live_utterance.is_none() {
                                self.show(json!({"op":"live_plan"}));
                            }
                            return Ok(());
                        }
                        timing::mark("live_plan_accepted");
                        self.show(json!({"op":"live_plan"}));
                        if let Some(extra) = &self.computer_updates
                            && self.files.is_empty()
                        {
                            let proposal = value["proposal"].as_str().unwrap_or_default();
                            let active_app = self.target.as_ref().map(|t| t.app_name.as_str());
                            if !computer::accepts_update(proposal, active_app) {
                                // Not an amendment of the running task: keep it
                                // running and answer or queue what was said.
                                extra.release();
                                self.live_goal.clear();
                                match computer::interjection(proposal, active_app) {
                                    computer::Interjection::Reply(text) => {
                                        self.guide_write_reply(
                                            &tr!("ui.guide.reply_speaking"),
                                            &text,
                                            None,
                                            Some(8),
                                        );
                                        self.show(json!({"op":"assistant","message":text}));
                                    }
                                    computer::Interjection::Tasks(list) => {
                                        for goal in list {
                                            self.enqueue_task(goal);
                                        }
                                    }
                                    computer::Interjection::NeedsSplit(goal) => {
                                        let (d_epoch, mut rx) = self.duplex.begin();
                                        let emit = self.callback(Lane::Duplex(d_epoch));
                                        let agent = self.agent.clone();
                                        let active_app_owned =
                                            active_app.unwrap_or_default().to_owned();
                                        let active_goal =
                                            self.visual_goal.clone().unwrap_or_default();
                                        tokio::spawn(async move {
                                            let windows = duplex::snapshot_windows_fast().await;
                                            let active_brief = Some(duplex::ActiveTaskBrief {
                                                app: active_app_owned,
                                                goal: active_goal,
                                            });
                                            match duplex::classify_turn(
                                                &agent,
                                                &goal,
                                                &windows,
                                                active_brief,
                                                None,
                                                &mut rx,
                                                &emit,
                                            )
                                            .await
                                            {
                                                Ok(decision) => emit(json!({
                                                    "op": "duplex_mid_turn",
                                                    "ok": true,
                                                    "decision": decision,
                                                    "raw": goal,
                                                })),
                                                Err(err) => emit(json!({
                                                    "op": "duplex_mid_turn",
                                                    "ok": false,
                                                    "error": format!("{err:#}"),
                                                    "raw": goal,
                                                })),
                                            }
                                        });
                                    }
                                    computer::Interjection::Ignore => {}
                                }
                                return Ok(());
                            }
                            return extra.accept(&std::mem::take(&mut self.live_goal));
                        }
                        ensure!(
                            !self.pending && !self.busy,
                            "{}",
                            tr!("app.err.active_operation_not_queued")
                        );
                        if !self.files.is_empty() && !(self.armed_fixture && self.fixture_scoped())
                        {
                            self.show(
                                json!({"op":"status","message":tr!("app.status.test_call_reply")}),
                            );
                            return Ok(());
                        }
                        let proposal = value["proposal"]
                            .as_str()
                            .context(tr!("app.err.live_call_no_decision"))?
                            .to_owned();
                        let input = if self.computer_active() {
                            decision::Goal::VisualCall {
                                text: std::mem::take(&mut self.live_goal),
                                route: proposal,
                            }
                        } else {
                            decision::Goal::Live(proposal)
                        };
                        self.plan(
                            input,
                            decision::Routing {
                                only: self.only,
                                known: self.binding(),
                                from_file: !self.files.is_empty(),
                                ..Default::default()
                            },
                        );
                        return Ok(());
                    }
                    Some("live.reply.done") => {
                        let cancelled = value["data"]["cancelled"] == true;
                        if cancelled {
                            self.guide_clear(guidekit::presentation::CancelReason::Stop);
                        } else {
                            let reply_text = value["data"]["text"].as_str();
                            let still_running = self.busy || self.computer_updates.is_some();
                            self.guide_finish_stream(
                                &tr!("ui.guide.reply_speaking"),
                                reply_text,
                                (!still_running).then_some(6),
                            );
                            self.live_reply_buf.clear();
                        }
                    }
                    _ => (),
                }
            }
            "live" if self.remote => match value["event"].as_str() {
                Some("live.transcript.done") => {
                    self.live_reply_buf.clear();
                }
                Some("live.interrupted" | "live.transcript.rejected") => {
                    self.guide_clear(guidekit::presentation::CancelReason::Stop);
                }
                Some("live.reply.delta") => {
                    if let Some(delta) = value["data"]["delta"].as_str()
                        && !delta.is_empty()
                        && self.live_reply_buf.len() < 2048
                    {
                        self.live_reply_buf.push_str(delta);
                        let buf = self.live_reply_buf.clone();
                        self.guide_stream_reply(&tr!("ui.guide.reply_speaking"), &buf, None);
                    }
                }
                Some("live.reply.done") => {
                    if value["data"]["cancelled"] == true {
                        self.guide_clear(guidekit::presentation::CancelReason::Stop);
                    } else {
                        let reply_text = value["data"]["text"].as_str();
                        self.guide_finish_stream(
                            &tr!("ui.guide.reply_speaking"),
                            reply_text,
                            Some(6),
                        );
                        self.live_reply_buf.clear();
                    }
                }
                _ => (),
            },
            "bound" => {
                self.bound = true;
                self.busy = false;
                self.show(value);
                if let Some((cmd, caption)) = self.queued.take() {
                    self.submit_window(cmd, &caption)?;
                }
                return Ok(());
            }
            "lost" => {
                self.reset();
            }
            "result" => {
                if value["pending"] == true && std::mem::take(&mut self.run_direct) {
                    ensure!(
                        self.bound && self.session.is_some(),
                        "{}",
                        tr!("app.err.permission_released")
                    );
                    timing::mark("direct_admitted");
                    self.show(json!({"op":"direct","message":value["message"]}));
                    return self
                        .submit_window(Intent::Confirm, &tr!("app.window.authorized_action"));
                }
                self.run_direct = false;
                self.executing = false;
                self.pending = value["pending"] == true;
                if value["pending"] == true {
                    self.review_id += 1;
                    value["review_id"] = json!(self.review_id);
                    timing::mark("preview_ready")
                }
                if value["verified"] == true {
                    timing::mark("readback_verified")
                }
                self.restore_panel();
                self.busy = false;
                self.clear();
                if value["pending"] != true
                    && value["unbound"] != true
                    && value["warning"] != true
                    && value["mutated"] == true
                    && let Some(t) = self.target.clone()
                {
                    let fallback = tr!("app.window.fallback_name");
                    let summary = value["message"].as_str().unwrap_or(&fallback).to_owned();
                    self.journal.record(t, summary, 1);
                }
                value["can_undo"] = json!(self.journal.can_undo_for(self.only));
                if let Some(overlay) = value.get("overlay") {
                    let grid = overlay["grid"] == true;
                    let rect = serde_json::from_value(overlay["rect"].clone())?;
                    self.overlay.evaluate_script(&format!("hint({grid})"))?;
                    platform::overlay(&self.guide, Some(rect));
                    self.hide =
                        Some(Instant::now() + Duration::from_secs(if grid { 30 } else { 5 }));
                }
            }
            "ended" => {
                self.preview = None;
                // The built-in engine could not open any audio path on this
                // network (typically UDP blocked). Fall back once to the
                // browser engine, remember it, and redial without a dead end.
                let fallback = self.voice_kind == "rtc"
                    && value["rtc_unreachable"] == true
                    && self.prefs.media == preferences::Media::Rust;
                if self.voice_kind == "rtc" {
                    self.live_goal.clear();
                    self.armed_fixture = false;
                    if self
                        .computer_updates
                        .as_ref()
                        .is_some_and(computer::Updates::held)
                    {
                        self.withdraw(true, true);
                    }
                }
                self.desktop_events = None;
                self.live_utterance = None;
                self.cut_early = false;
                self.voice_kind = "";
                self.voice = None;
                self.remote = false;
                if fallback {
                    diag::record("rtc.fallback_desktop", json!({"from": "rust"}));
                    self.prefs.media = preferences::Media::Desktop;
                    if let Err(e) = self.prefs.store() {
                        diag::record("prefs.store_failed", json!({"error": format!("{e:#}")}));
                    }
                    value["error"] = Value::Null;
                    self.show(value);
                    self.show(
                        json!({"op":"configured","choice":self.agent.choice,"prefs":self.prefs}),
                    );
                    self.show(
                        json!({"op":"status","message":tr!("app.status.rtc_fallback_desktop")}),
                    );
                    return self.dial(self.device.clone(), None);
                }
            }
            "duplex_mid_turn" => {
                if let Lane::Duplex(id) = lane {
                    self.duplex.finish(id);
                }
                let raw = value["raw"].as_str().unwrap_or_default().to_owned();
                if value["ok"] != true {
                    // Never lose what the user said: queue it and let the normal
                    // planner decide once the current task is done.
                    diag::record(
                        "duplex.fallback_enqueue",
                        json!({"error": diag::preview(value["error"].as_str().unwrap_or_default(), 140)}),
                    );
                    if !duplex::is_pure_breath_filler(&raw) {
                        self.enqueue_task(raw);
                        self.drain_task_queue();
                    }
                    return Ok(());
                }
                let Ok(cls) =
                    serde_json::from_value::<duplex::TurnDecision>(value["decision"].clone())
                else {
                    return Ok(());
                };
                if cls.has_mixed_reminder() {
                    self.handle_schedule_intent(cls, &raw);
                    return Ok(());
                }
                match cls.kind {
                    duplex::DuplexKind::Ignore => {
                        self.show(json!({
                            "op": "status",
                            "transient": true,
                            "message": tr!("app.duplex.ignored_side_talk"),
                        }));
                    }
                    duplex::DuplexKind::Reply => {
                        let msg = if cls.reply.is_empty() {
                            cls.goal
                        } else {
                            cls.reply
                        };
                        if !msg.is_empty() {
                            self.guide_write_reply(
                                &tr!("ui.guide.reply_speaking"),
                                &msg,
                                None,
                                Some(8),
                            );
                            self.show(json!({"op":"assistant","message":msg}));
                        }
                    }
                    duplex::DuplexKind::ScreenWrite => {
                        let text = if !cls.goal.is_empty() {
                            cls.goal
                        } else if !cls.reply.is_empty() {
                            cls.reply
                        } else {
                            self.last_screen_note
                                .clone()
                                .or_else(duplex::last_screen_note)
                                .unwrap_or(raw)
                        };
                        if !text.trim().is_empty() {
                            self.guide_handwrite_screen_note(&text, 20);
                            self.show(json!({
                                "op": "assistant",
                                "message": tr!("ui.guide.screen_handwritten", text = text),
                            }));
                        }
                    }
                    duplex::DuplexKind::ClearScreen => {
                        self.guide_clear(guidekit::presentation::CancelReason::Stop);
                        self.show(json!({
                            "op": "assistant",
                            "message": tr!("ui.guide.screen_cleared"),
                        }));
                    }
                    duplex::DuplexKind::CloseApp => {
                        let app_query = if !cls.app.is_empty() {
                            cls.app
                        } else if !cls.goal.is_empty() {
                            cls.goal
                        } else {
                            raw
                        };
                        if self.files.is_empty() && !self.consent.locked() {
                            self.run_close_app(app_query);
                        }
                    }
                    duplex::DuplexKind::Stop => {
                        self.withdraw(false, true);
                    }
                    duplex::DuplexKind::Hangup => {
                        let raw_utt = value["raw"].as_str().unwrap_or_default();
                        // Guard against the LLM router confusing an external app close
                        // request with hanging up the DCC Buddy voice call.
                        if self.files.is_empty() && self.try_handle_instant_action(raw_utt, None) {
                            return Ok(());
                        }
                        self.command(Command::Hangup)?;
                        return Ok(());
                    }
                    duplex::DuplexKind::Undo => {
                        self.withdraw(false, false);
                        let followup = (!cls.goal.is_empty()).then_some(cls.goal);
                        self.trigger_undo(cls.undo_steps.max(1), followup)?;
                    }
                    duplex::DuplexKind::Amend => {
                        let addition = if cls.goal.is_empty() {
                            value["raw"].as_str().unwrap_or_default().to_owned()
                        } else {
                            cls.goal
                        };
                        if let Some(extra) = &self.computer_updates
                            && !addition.trim().is_empty()
                        {
                            let _ = extra.add(&addition);
                            timing::mark("visual_goal_updated");
                            self.show(json!({
                                "op": "computer_status",
                                "message": tr!("app.duplex.merged_addition", addition = diag::preview(&addition, 42)),
                            }));
                        } else if !addition.trim().is_empty() {
                            // The task it amended already finished; run it next.
                            self.enqueue_task(addition);
                            self.drain_task_queue();
                        }
                    }
                    duplex::DuplexKind::Enqueue | duplex::DuplexKind::Execute => {
                        if !cls.tasks.is_empty() {
                            for item in cls.tasks {
                                self.enqueue_task(item);
                            }
                        } else {
                            let new_goal = if cls.goal.is_empty() {
                                value["raw"].as_str().unwrap_or_default().to_owned()
                            } else {
                                cls.goal
                            };
                            if cls.app.is_empty()
                                && self.files.is_empty()
                                && self.try_handle_instant_action(&new_goal, None)
                            {
                                return Ok(());
                            }
                            let app = (!cls.app.is_empty()).then_some(cls.app);
                            self.enqueue_routed_task(new_goal, app, cls.launch, cls.observe_only);
                        }
                        self.drain_task_queue();
                    }
                    duplex::DuplexKind::Schedule => {
                        self.handle_schedule_intent(cls, &raw);
                    }
                    duplex::DuplexKind::SwitchTask => {
                        let new_goal = if cls.goal.is_empty() {
                            value["raw"].as_str().unwrap_or_default().to_owned()
                        } else {
                            cls.goal
                        };
                        if !new_goal.trim().is_empty() {
                            self.revoke_for_replacement(false);
                            timing::mark("replacement_received");
                            if self.prefs.direct && (self.prefs.computer || self.prefs.share_text) {
                                let routing = decision::Routing {
                                    known: None,
                                    only: self.only,
                                    allow_model: !self.consent.locked(),
                                    from_file: false,
                                    replacement: false,
                                };
                                self.plan_with_permission(
                                    switch_task_goal(
                                        new_goal,
                                        cls.app,
                                        cls.launch,
                                        cls.observe_only,
                                    ),
                                    routing,
                                    self.prefs.computer,
                                );
                            } else {
                                return self.offer_replacement(&new_goal, false);
                            }
                        }
                    }
                }
                return Ok(());
            }
            "undo_done" => {
                self.undo_cancel = None;
                self.busy = false;
                if let (Some(pid), Some(window), Some(entry_id), Some(applied)) = (
                    value["target_pid"].as_u64(),
                    value["target_window"].as_u64(),
                    value["entry_id"].as_u64(),
                    value["applied_steps"].as_u64(),
                ) && applied > 0
                {
                    self.journal
                        .consume_applied((pid as u32, window), entry_id, applied as usize);
                }
                let ok = value["ok"] == true;
                let cancelled = value["cancelled"] == true;
                let fallback = tr!("app.rollback.default_done");
                let msg = value["message"].as_str().unwrap_or(&fallback).to_owned();
                let followup = value["followup"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                self.show(json!({
                    "op": if ok { "result" } else { "plan_failed" },
                    "message": msg,
                    "unbound": true,
                    "undone": ok,
                    "can_undo": self.journal.can_undo_for(self.only),
                }));
                if ok
                    && !cancelled
                    && let Some(next_goal) = followup
                {
                    return self.submit(&next_goal, false);
                }
                return Ok(());
            }
            "partial" | "rtc_caption" => {
                if op == "rtc_caption" {
                    if !self.remote || !self.computer_active() || self.voice_kind != "rtc" {
                        return Ok(());
                    }
                    timing::mark("rtc_caption_received");
                }
                if !self.cut_early
                    && (self.busy
                        || self.pending
                        || self.consent.waiting()
                        || self.live_utterance.is_some())
                    && value["text"].as_str().is_some_and(interruption::early)
                {
                    if self.visual_goal.is_none() && self.live_utterance.is_some() {
                        self.visual_goal = Some(self.live_goal.clone());
                    }
                    self.cut_early = true;
                    self.withdraw(true, true);
                    return Ok(());
                }
                // Speculative speech-overlap pre-warm: while the user is still
                // speaking (>= 4 chars), warm the CueMesh session and start
                // speculative target frame capture in parallel so handoff cost
                // is already paid before endpointing finishes.
                if op == "partial"
                    && !self.busy
                    && !self.pending
                    && !self.remote
                    && !self.consent.waiting()
                    && !self.consent.locked()
                    && self.files.is_empty()
                    && value["text"]
                        .as_str()
                        .is_some_and(|t| t.trim().chars().count() >= 4)
                    && self
                        .partial_warmed_at
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(6))
                {
                    self.partial_warmed_at = Some(Instant::now());
                    if self.prefs.computer || self.prefs.share_text {
                        self.agent.warm_in_background();
                    }
                    if self.prefs.computer
                        && self.preview.is_none()
                        && self.session.is_none()
                        && let Some(binding) = self.only.or(self.prior)
                    {
                        timing::mark("partial_speculative_prewarm");
                        self.preview = Some(computer::Preview::begin_speculative(
                            binding,
                            self.callback(Lane::View),
                        ));
                    }
                }
            }
            "final" => {
                timing::mark("asr_final");
                let text = value["text"].as_str().unwrap_or_default();
                if self.consent.waiting()
                    && value["file"] != true
                    && interruption::parse(text).is_none()
                    && !matches!(intent::parse(text), Some(Intent::Stop | Intent::Cancel))
                {
                    return Ok(());
                }
                return self.submit_input(
                    text,
                    value["file"] == true,
                    value["audio"].as_str().map(str::to_owned),
                    true,
                );
            }
            _ => (),
        }
        self.show(value);
        Ok(())
    }
}

fn schedule_alert(
    item: dcc_skydive::cuemesh::ScheduleItem,
    pending: &mut std::collections::HashMap<String, dcc_skydive::cuemesh::ScheduleItem>,
) -> Value {
    // A legacy false flag carries no user grant. Only ScheduleConfirm can queue work.
    let needs_confirm = item.kind == "execute";
    let message = if needs_confirm {
        let message = tr!("app.schedule.fired_confirm", title = item.title);
        pending.insert(item.id.clone(), item.clone());
        message
    } else {
        tr!("app.schedule.fired_remind", text = item.prompt)
    };
    json!({
        "op": "schedule_fired",
        "item": item,
        "needs_confirm": needs_confirm,
        "message": message,
    })
}

fn parse_schedule_sse_event(event_name: &str, raw: &str) -> Option<Value> {
    let payload = serde_json::from_str::<Value>(raw).ok()?;
    match event_name {
        "schedule.snapshot" => Some(json!({
            "op": "schedule_snapshot",
            "items": payload["schedules"].clone(),
        })),
        "schedule.created" => Some(json!({
            "op": "schedule_created",
            "schedule": payload["schedule"].clone(),
        })),
        "schedule.cancelled" => Some(json!({
            "op": "schedule_cancelled",
            "id": payload["id"].clone(),
        })),
        "schedule.fired" => Some(json!({
            "op": "schedule_fired",
            "schedule": payload["schedule"].clone(),
        })),
        _ => None,
    }
}

fn queued_task_goal(queued: task_queue::QueuedTask) -> decision::Goal {
    match queued.app {
        Some(app) => decision::Goal::Routed {
            app,
            launch: queued.launch,
            text: queued.goal,
            observe_only: queued.observe_only,
        },
        None if queued.observe_only => decision::Goal::Routed {
            app: String::new(),
            launch: queued.launch,
            text: queued.goal,
            observe_only: true,
        },
        None => decision::Goal::Text(queued.goal),
    }
}

fn switch_task_goal(goal: String, app: String, launch: bool, observe_only: bool) -> decision::Goal {
    if !app.is_empty() || observe_only {
        decision::Goal::Routed {
            app,
            launch,
            text: goal,
            observe_only,
        }
    } else {
        decision::Goal::Text(goal)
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

fn allow_in_call_typing(file: bool, remote: bool, voice_kind: &str, computer_active: bool) -> bool {
    !file && remote && voice_kind == "rtc" && computer_active
}

#[cfg(test)]
mod tests {
    use super::*;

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
                model: "gpt-6.1-terra".into(),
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
