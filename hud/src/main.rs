#![cfg_attr(not(test), windows_subsystem = "windows")]

#[macro_use]
mod i18n;
mod actions;
mod audio_io;
mod computer;
mod consent;
mod cua;
mod decision;
mod desktop_peer;
mod diag;
mod duplex;
mod helium;
mod host;
mod hotkeys;
mod intent;
mod interruption;
mod live_call;
mod mandarin;
mod panel_position;
#[cfg(windows)]
#[path = "win_target.rs"]
mod platform;
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[path = "unix_target.rs"]
mod platform;
mod preferences;
mod recognizer;
mod rollback;
mod session;
mod task_queue;
mod timing;
use dcc_skydive::keyboard as shortcut;
mod voice;
mod webrtc_peer;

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
}
enum EventMsg {
    Ui(Command),
    Update(Lane, Value),
    Shortcut(u32, bool),
    Reopen(Arc<host::Desktop>),
    Decision(u64, Result<decision::Decision>),
    Foreground(Option<(u32, u64)>),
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
    duplex: duplex::Gate,
    task_queue: std::collections::VecDeque<String>,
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
    fn warn(&self, message: &str) {
        self.show(json!({"op":"warning","message":message}));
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
            && self
                .computer_updates
                .as_ref()
                .is_some_and(|u| u.held() || u.pending_focus());
        self.preview = None;
        if self.desktop_events.take().is_some() {
            self.show(json!({"op":"rtc_close","id":self.voice_epoch}))
        }
        self.live_utterance = None;
        self.live_goal.clear();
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
            "请等待当前任务结束"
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
            "通话中只可继续本轮改口"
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
            Some(old) => format!(
                "新要求：改成{new_request}\n已中断的上文（仅供理解指代，不要继续原步骤）：{old}"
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
        self.show(json!({"op":"stopped","uncertain":uncertain,"paused":paused}));
    }
    fn start(&mut self, input: Source) -> Result<()> {
        ensure!(self.voice.is_none(), "请先结束当前语音或任务");
        ensure!(
            !audio_io::disabled()
                || (!matches!(
                    &input,
                    Source::Local(_) | Source::Push(_) | Source::Live(..)
                ) && !matches!(&input,Source::Desktop(d) if d.sample.is_none())),
            "本次启动已禁用麦克风，请使用文字输入"
        );
        ensure!(
            self.files.is_empty()
                || !matches!(
                    &input,
                    Source::Local(_) | Source::Push(_) | Source::Live(..)
                ),
            "录音验收模式不使用麦克风，请从正常入口启动语音"
        );
        if let Source::Desktop(call) = &input {
            ensure!(
                self.files.is_empty() || call.sample.is_some(),
                "录音回放模式不能打开麦克风"
            );
        }
        let remote = matches!(
            &input,
            Source::Live(..) | Source::Text(..) | Source::Desktop(_)
        );
        if remote {
            self.consent.require_network()?;
            ensure!(!self.busy && self.session.is_none(), "请先结束本地窗口控制");
        }
        self.remote = remote;
        self.voice_epoch += 1;
        self.workers += 1;
        let kind = match input {
            Source::Live(..) | Source::Desktop(_) => "rtc",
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
            "请先结束本地语音或等待当前操作完成"
        );
        ensure!(self.planning.is_none(), "请先等待当前任务完成");
        ensure!(!self.pending, "请先确认或取消当前操作");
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
        if self.prefs.media == preferences::Media::Rust && sample.is_none() {
            return self.start(Source::Live(agent, target, device));
        }
        let (tx, events) = tokio::sync::mpsc::channel(32);
        let dial = desktop_peer::Dial {
            id: self.voice_epoch + 1,
            agent,
            pid: if sample.is_some() { None } else { target },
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
            "当前任务仍在执行，请先停止再撤回"
        );
        let entry = self
            .journal
            .pop_latest()
            .context("暂无可撤回的上一步操作")?;
        let can_undo_more = self.journal.can_undo();
        self.undo_epoch += 1;
        let epoch = self.undo_epoch;
        self.busy = true;
        self.show(json!({"op":"working","undo":true}));
        let emit = self.callback(Lane::Undo(epoch));
        tokio::spawn(async move {
            match rollback::execute_undo(&entry, steps).await {
                Ok(msg) => emit(json!({
                    "op": "undo_done",
                    "ok": true,
                    "message": msg,
                    "can_undo": can_undo_more,
                    "followup": followup,
                })),
                Err(err) => emit(json!({
                    "op": "undo_done",
                    "ok": false,
                    "message": format!("撤回未成功 · {err}"),
                    "can_undo": can_undo_more,
                })),
            }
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
            "请简短描述要执行的操作"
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
                timing::mark("replacement_received");
                if self.prefs.computer || self.visual_goal.is_some() {
                    return self.offer_replacement(next, file);
                }
                replacement = true;
                next
            }
            None if cut => {
                self.warn("已暂停，未听清新的要求。");
                return Ok(());
            }
            None => text,
        };
        let cmd = intent::parse(text);
        if cmd == Some(Intent::Stop) {
            self.reset();
            return Ok(());
        }
        ensure!(
            !self.remote || matches!(cmd, Some(Intent::Confirm | Intent::Cancel | Intent::Clear)),
            "请先结束实时通话或等待智能任务完成"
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
            if file {
                if let Some(extra) = &self.computer_updates {
                    ensure!(
                        self.armed_fixture && self.only.is_some(),
                        "请先授权这条补充录音"
                    );
                    self.armed_fixture = false;
                    extra.add(text)?;
                    self.show(json!({"op":"armed","value":false}));
                    timing::mark("visual_goal_updated");
                    self.show(json!({"op":"user","text":text}));
                    self.show(
                        json!({"op":"computer_status","message":"已保留补充要求，正在重新判断下一步"}),
                    );
                    return Ok(());
                }
                bail!("上一步仍在处理，此指令没有排队");
            }
            if self.consent.locked() {
                bail!("上一步仍在处理，此指令没有排队");
            }
            if duplex::is_pure_breath_filler(text) {
                return Ok(());
            }
            self.show(json!({"op":"user","text":text}));
            self.show(json!({"op":"status","transient":true,"message":"正在理解你的插话意图…"}));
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
            "录音不能确认操作，请检查后手动确认"
        );
        if let Some(intent @ (Intent::Confirm | Intent::Cancel | Intent::Clear)) = cmd {
            ensure!(self.bound, "没有等待确认的操作");
            if intent == Intent::Confirm {
                ensure!(self.pending, "没有等待确认的操作")
            }
            self.pending = false;
            if intent == Intent::Confirm {
                timing::mark("confirmation_received")
            }
            return self.submit_window(intent, text);
        }
        ensure!(!self.pending, "请先确认或取消当前操作");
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
        let is_audio = audio.is_some();
        if is_audio {
            self.consent.require_network()?;
            ensure!(
                self.prefs.speech == preferences::Speech::Helium
                    && helium::selected(&self.agent.choice),
                "当前语音路径不能接收原声"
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
        self.plan(
            audio
                .map(|wave| decision::Goal::Audio {
                    wave,
                    transcript: text.to_owned(),
                })
                .unwrap_or_else(|| decision::Goal::Text(text.to_owned())),
            routing,
        );
        Ok(())
    }
    fn plan(&mut self, goal: decision::Goal, routing: decision::Routing) {
        self.plan_with_permission(goal, routing, false);
    }
    /// Line up an additional independent task without disturbing the running one.
    /// Physical keyboard/mouse input is a single shared resource, so tasks run
    /// back-to-back, but the user never has to wait to speak the next request.
    fn enqueue_task(&mut self, goal: String) {
        let goal = goal.trim().to_owned();
        if goal.is_empty() {
            return;
        }
        match task_queue::push(&mut self.task_queue, goal.clone()) {
            Some(position) => {
                diag::record(
                    "task_queue.enqueued",
                    json!({"position": position, "goal": diag::preview(&goal, 72)}),
                );
                self.show(json!({"op":"task_queue","count":self.task_queue.len(),"added":goal,"position":position}));
            }
            None => self.warn("排队任务已满或重复，请等当前任务完成后再说"),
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
        let Some(goal) = self.task_queue.pop_front() else {
            return;
        };
        diag::record(
            "task_queue.started",
            json!({"goal": diag::preview(&goal, 72), "remaining": self.task_queue.len()}),
        );
        self.show(json!({"op":"task_queue","count":self.task_queue.len(),"started":goal}));
        let routing = decision::Routing {
            known: None,
            only: self.only,
            allow_model: !self.consent.locked() && (self.prefs.share_text || self.prefs.computer),
            from_file: false,
            replacement: false,
        };
        if self.prefs.direct && (self.prefs.computer || self.prefs.share_text) {
            self.plan_with_permission(decision::Goal::Text(goal), routing, self.prefs.computer);
        } else {
            self.plan(decision::Goal::Text(goal), routing);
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
        self.planning = Some(tx);
        self.busy = true;
        self.show(json!({"op":"working"}));
        let proxy = self.proxy.clone();
        let speak = self.callback(Lane::Plan(epoch));
        let agent = self.agent.clone();
        let visual = (self.prefs.computer
            || computer_once
            || (matches!(&goal, decision::Goal::VisualCall { .. }) && self.computer_active()))
            && !self.consent.locked();
        self.visual_goal = visual.then(|| match &goal {
            decision::Goal::Text(words)
            | decision::Goal::VisualCall { text: words, .. }
            | decision::Goal::Audio {
                transcript: words, ..
            } => words.clone(),
            decision::Goal::Live(_) => String::new(),
        });
        let authorized = self.run_direct;
        self.computer_updates = visual.then(computer::Updates::default);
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
        self.workers += 1;
        tokio::spawn(async move {
            let result = if let Some(updates) = updates {
                if !authorized {
                    Err(anyhow::anyhow!("本轮未获键鼠操作许可，未发送画面或执行"))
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
                        ensure!(!rx.has_changed().unwrap_or(true), "已停止，未执行字段操作");
                        ensure!(updates.seal_if_idle(), "目标有新补充，本次字段修改已暂停");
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
                self.prior = Some((outcome.target.pid, outcome.target.window_id));
                if outcome.actions > 0 {
                    self.journal.record(
                        outcome.target.clone(),
                        outcome.message.clone(),
                        outcome.actions,
                    );
                }
                let can_undo = self.journal.can_undo();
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
                    "请求超出了已授权窗口"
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
                    Ok(decision::Decision::Reply(message)) => {
                        self.clear();
                        if !self.hidden_for_input {
                            platform::ensure_topmost(&self.panel);
                        }
                        self.show(json!({"op":"result","message":message,"unbound":true}))
                    }
                    Err(e) => {
                        timing::mark("plan_failed");
                        let err_text = format!("{e:#}");
                        diag::record(
                            "plan.failed",
                            json!({"error": diag::preview(&err_text, 160)}),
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
            .context("请重新连接目标窗口")?
            .submit(intent, caption.to_owned())?;
        self.executing = edit;
        if hide {
            self.panel.set_visible(false);
            self.hidden_for_input = true;
        }
        self.busy = true;
        self.clear();
        self.show(json!({"op":"working"}));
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
                ensure!(self.voice.is_none(), "请先挂断连续语音，再使用按住说话");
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
                    .is_some_and(computer::Updates::pending_focus) =>
            {
                if let Some(current) = &self.computer_updates {
                    current.answer_focus(None, action == Approve);
                }
            }
            Approve | Cancel if self.pending => self.submit(
                if action == Approve {
                    "确认"
                } else {
                    "取消"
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
                ensure!(self.voice_kind != "ptt", "请先松开说话键");
                let result = self.shortcuts.save(bindings);
                self.show(json!({"op":"keys","hotkeys":self.shortcuts.info(),"error":result.err().map(|e|e.to_string())}));
            }
            Command::Limit => {
                ensure!(
                    !self.busy && !self.pending && !self.remote && self.planning.is_none(),
                    "请等待当前任务结束"
                );
                let t = self.target.as_ref().context("请先说出一个应用或任务")?;
                self.only = Some((t.pid, t.window_id));
                self.clear_draft();
                self.show(json!({"op":"limited","only":self.only}));
            }
            Command::NewChat => {
                ensure!(
                    !self.busy && !self.pending && !self.remote,
                    "请先停止任务、处理审批或挂断通话"
                );
                self.reset();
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
                    json!({"op":"ready","inputs":inputs,"files":names,"hotkeys":self.shortcuts.info(),
                    "available":recognizer::model_dir().join("tokens.txt").is_file(),
                    "choice":self.agent.choice,"prefs":self.prefs,"localOnly":self.consent.locked(),"online":!self.consent.locked(),"only":self.only,
                    "heliumInstalled":helium::installed(),"canArm":!self.files.is_empty()&&self.fixture_scoped(),
                    "exchange":computer::exchange::description(),"canUndo":self.journal.can_undo()}),
                );
                if !self.consent.locked() && self.files.is_empty() {
                    if self.prefs.computer || self.prefs.share_text {
                        self.agent.warm_in_background();
                    }
                    let host = self.agent.host.clone();
                    let choice = self.agent.choice.clone();
                    let emit = self.callback(Lane::View);
                    tokio::spawn(async move {
                        if let Ok(data) = host.catalog(&choice).await {
                            emit(data);
                        }
                    });
                }
                if std::mem::take(&mut self.start_listening) {
                    if inputs.is_empty() {
                        self.show(json!({"op":"shortcut","action":"chat"}));
                        self.warn("麦克风不可用，已打开文字输入");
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
                        let mut next = host::Choice {
                            agent,
                            ..Default::default()
                        };
                        if next.agent == "codex" {
                            preferences::apply_default_codex_model(
                                &mut next,
                                &host::local_models(),
                            );
                        }
                        next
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
                    "请先限定临时画布并停止回放"
                );
                self.armed_fixture = !self.armed_fixture;
                self.show(json!({"op":"armed","value":self.armed_fixture}));
            }
            Command::Configure { prefs } => {
                ensure!(
                    !self.busy && self.voice.is_none() && !self.pending,
                    "请在本轮任务和语音结束后切换配置"
                );
                prefs.validate()?;
                if self.consent.locked() {
                    ensure!(
                        prefs.speech == preferences::Speech::Local
                            && !prefs.computer
                            && !prefs.call_control
                            && !prefs.share_text
                            && prefs.choice == self.agent.choice,
                        "仅限本机，不能启用远程服务"
                    );
                }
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
                    && (self.prefs.computer || self.prefs.share_text)
                {
                    self.agent.warm_in_background();
                }
                self.show(json!({"op":"configured","choice":self.agent.choice,"prefs":self.prefs}));
            }
            Command::Undo => {
                self.trigger_undo(1, None)?;
            }
            Command::QuickModel { agent, model } => {
                ensure!(
                    !self.busy && !self.pending && !self.remote,
                    "请在本轮任务或实时通话结束后切换模型"
                );
                self.consent.require_network()?;
                let mut next_prefs = self.prefs.clone();
                let next_choice = if agent == helium::AGENT {
                    helium::choice()
                } else if next_prefs.choice.agent == agent {
                    let mut c = next_prefs.choice.clone();
                    c.model = model;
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
                next_prefs.choice = next_choice;
                if next_prefs.speech == preferences::Speech::Helium
                    && !helium::selected(&next_prefs.choice)
                {
                    next_prefs.speech = preferences::Speech::Local;
                }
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
            Command::Review { id, approve } => {
                if self.pending && id == self.review_id {
                    self.submit(if approve { "确认" } else { "取消" }, false)?;
                }
            }
            Command::Dismiss { id } => {
                if self.consent.dismiss(id) {
                    self.show(json!({"op":"draft_cleared"}))
                }
            }
            Command::Shape { rects } => platform::shape(&self.panel, &rects),
            Command::Drag => {
                let _ = self.panel.drag_window();
            }
            Command::Stop => self.reset(),
            Command::Close => {
                self.stop_voice(Mode::Stop);
                self.reset();
                self.closing = Some(Instant::now() + Duration::from_secs(12));
                self.panel.set_visible(false);
            }
            Command::Submit { text } => self.submit(&text, false)?,
            Command::Listen { device } => self.listen(device)?,
            Command::Playback { index } => {
                ensure!(
                    !self.busy && !self.pending && !self.consent.waiting(),
                    "请先处理当前任务"
                );
                self.start(Source::Playback(
                    self.files
                        .get(index)
                        .context("仅允许试听已指定的录音")?
                        .clone(),
                ))?;
            }
            Command::File { index } => {
                timing::mark("playback_requested");
                self.start(Source::File(
                    self.files.get(index).context("音频文件不可用")?.clone(),
                ))?;
            }
            Command::Call { device } => self.dial(device, None)?,
            Command::TestCall { index } => {
                let f = self.files.get(index).context("缺少合成样本")?.clone();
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
                    "请先输入要交给 CueMesh 的任务"
                );
                let pid = self.agent_target()?;
                self.show(json!({"op":"user","text":text}));
                self.start(Source::Text(self.agent.clone(), pid, text))?;
            }
            Command::Hangup => {
                self.clear_draft();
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
                if matches!(self.voice_kind, "mic" | "ptt") {
                    self.show(json!({"op":"tts_barge_in"}));
                }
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
            Lane::Undo(id) if id != self.undo_epoch => return Ok(()),
            Lane::Duplex(id) if !self.duplex.is_live(id) => return Ok(()),
            _ => (),
        }
        match op {
            "computer_hud" => {
                if let Ok(rect) = serde_json::from_value::<[i32; 4]>(value["rect"].clone()) {
                    self.hud_rect = Some(rect);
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
                    let yield_now =
                        active && panel_position::needs_yield(&self.panel, self.work_area);
                    if yield_now || yield_now != self.yielded {
                        platform::yield_pointer(&self.panel, yield_now);
                        self.yielded = yield_now;
                    }
                    if !active && !self.yielded && !self.hidden_for_input {
                        platform::ensure_topmost(&self.panel);
                    }
                    if let Some(seq) = value["seq"].as_u64() {
                        updates.acknowledge_yield(seq);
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
                return Ok(());
            }
            "computer_bound" => {
                self.work_area =
                    serde_json::from_value::<cua::WindowBounds>(value["bounds"].clone())
                        .ok()
                        .and_then(|bounds| panel_position::avoid(&self.panel, &bounds));
                if !self.yielded && !self.hidden_for_input {
                    platform::ensure_topmost(&self.panel);
                }
                if let (Some(pid), Some(window)) = (value["pid"].as_u64(), value["window"].as_u64())
                {
                    self.prior = Some((pid as u32, window))
                }
            }
            "computer_status" | "listening" => {
                if !self.yielded && !self.hidden_for_input {
                    platform::ensure_topmost(&self.panel);
                }
            }
            "live"
                if self.remote
                    && (helium::selected(&self.agent.choice) || self.computer_active()) =>
            {
                match value["event"].as_str() {
                    Some("live.transcript.done") => {
                        let text = value["data"]["text"].as_str().unwrap_or_default();
                        let script = diag::classify_script(text);
                        diag::record(
                            "live.transcript",
                            json!({
                                "utterance_id": value["data"]["utteranceId"],
                                "script": script,
                                "chars": text.chars().count(),
                                "preview": diag::preview(text, 80),
                            }),
                        );
                        if script.is_likely_drift() {
                            diag::record(
                                "transcript.script_anomaly",
                                json!({
                                    "dominant": script.dominant,
                                    "unexpected": script.unexpected,
                                    "preview": diag::preview(text, 80),
                                }),
                            );
                            self.warn("疑似环境噪声或回声导致转写语种漂移，请靠近麦克风用中文或英文再说一次");
                        }
                        use interruption::Request;
                        let cut = std::mem::take(&mut self.cut_early);
                        match interruption::parse(text) {
                            Some(action @ (Request::Stop | Request::Pause)) => {
                                if !cut {
                                    self.withdraw(true, action == Request::Pause);
                                }
                                return Ok(());
                            }
                            Some(Request::Replace(next)) => {
                                self.revoke_for_replacement(cut);
                                timing::mark("replacement_received");
                                return self.offer_replacement(next, !self.files.is_empty());
                            }
                            Some(Request::Quiet) => return self.command(Command::Interrupt),
                            Some(Request::Hangup) => return self.command(Command::Hangup),
                            None if cut => {
                                self.warn("已暂停，未听清新的要求。");
                                return Ok(());
                            }
                            None => (),
                        }
                        let id = value["data"]["utteranceId"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .context("缺少语音编号")?;
                        if self.live_utterance.as_deref() == Some(id) {
                            return Ok(());
                        }
                        if self.computer_active() && self.live_utterance.is_some() {
                            ensure!(
                                self.live_goal.len() + text.len() <= 4096,
                                "指令过长，暂停本轮任务"
                            );
                            self.live_goal.push('\n');
                            self.live_goal.push_str(text);
                        } else {
                            self.live_goal = text.to_owned();
                        }
                        self.live_utterance = Some(id.into());
                        if let Some(extra) = &self.computer_updates {
                            extra.hold();
                        } else if let Some(preview) = self.preview.take() {
                            self.preview = Some(preview.prepare_field(&self.live_goal));
                        }
                    }
                    Some("live.approval.requested") if self.computer_active() => {
                        timing::mark("voice_approval_required");
                        self.withdraw(true, true);
                        self.warn("智能体请求额外权限，本地电脑操作已暂停。请在原会话核对。");
                        return Ok(());
                    }
                    Some("live.interrupted" | "live.transcript.rejected") => {
                        self.preview = None;
                        self.live_utterance = None;
                        self.live_goal.clear();
                        if self
                            .computer_updates
                            .as_ref()
                            .is_some_and(computer::Updates::held)
                        {
                            self.withdraw(true, true);
                        }
                    }
                    Some("live.reply.delta") => return Ok(()),
                    Some("live.reply.done") if value["proposal"].is_string() => {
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
                            if !computer::accepts_update(proposal) {
                                // Not an amendment of the running task: keep it
                                // running and answer or queue what was said.
                                extra.release();
                                self.live_goal.clear();
                                match computer::interjection(proposal) {
                                    computer::Interjection::Reply(text) => {
                                        self.show(json!({"op":"assistant","message":text}));
                                    }
                                    computer::Interjection::Task(goal) => {
                                        self.enqueue_task(goal);
                                    }
                                    computer::Interjection::Ignore => {}
                                }
                                return Ok(());
                            }
                            return extra.accept(&std::mem::take(&mut self.live_goal));
                        }
                        ensure!(!self.pending && !self.busy, "已有操作在执行，此轮未排队");
                        if !self.files.is_empty() && !(self.armed_fixture && self.fixture_scoped())
                        {
                            self.show(json!({"op":"status","message":"测试通话已收到智能体回复，未操作窗口"}));
                            return Ok(());
                        }
                        let proposal = value["proposal"]
                            .as_str()
                            .context("实时任务没有决定")?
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
                    _ => (),
                }
            }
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
                    ensure!(self.bound && self.session.is_some(), "授权已释放，未执行");
                    timing::mark("direct_admitted");
                    self.show(json!({"op":"direct","message":value["message"]}));
                    return self.submit_window(Intent::Confirm, "已授权的可核验操作");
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
                    && let Some(t) = self.target.clone()
                {
                    let summary = value["message"].as_str().unwrap_or("窗口操作").to_owned();
                    self.journal.record(t, summary, 1);
                }
                value["can_undo"] = json!(self.journal.can_undo());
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
                    self.show(json!({"op":"status","message":"当前网络连不通内置通话引擎，已自动切换 Desktop WebRTC 并重新拨号"}));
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
                match cls.kind {
                    duplex::DuplexKind::Ignore => {
                        self.show(json!({
                            "op": "status",
                            "transient": true,
                            "message": "已识别为旁白，继续执行当前任务",
                        }));
                    }
                    duplex::DuplexKind::Reply => {
                        let msg = if cls.reply.is_empty() {
                            cls.goal
                        } else {
                            cls.reply
                        };
                        if !msg.is_empty() {
                            self.show(json!({"op":"assistant","message":msg}));
                        }
                    }
                    duplex::DuplexKind::Stop => {
                        self.withdraw(false, true);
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
                                "message": format!("已合并补充要求：{}", diag::preview(&addition, 42)),
                            }));
                        } else if !addition.trim().is_empty() {
                            // The task it amended already finished; run it next.
                            self.enqueue_task(addition);
                            self.drain_task_queue();
                        }
                    }
                    duplex::DuplexKind::Enqueue | duplex::DuplexKind::Execute => {
                        let new_goal = if cls.goal.is_empty() {
                            value["raw"].as_str().unwrap_or_default().to_owned()
                        } else {
                            cls.goal
                        };
                        self.enqueue_task(new_goal);
                        self.drain_task_queue();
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
                                    decision::Goal::Text(new_goal),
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
                self.busy = false;
                let ok = value["ok"] == true;
                let msg = value["message"].as_str().unwrap_or("已处理撤回").to_owned();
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
                    "can_undo": self.journal.can_undo(),
                }));
                if ok && let Some(next_goal) = followup {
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
        ensure!(pid != 0 && hwnd != 0, "无效的应用绑定");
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
                    | "--check-bundle"
                    | "--self-test"
                    | "--doctor"
            ),
        "无效的启动参数"
    );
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
        ensure!(only.is_none(), "不能同时使用桌面入口和命令行目标");
        Some(host::Desktop::read()?)
    } else {
        None
    };
    if args.first().is_some_and(|a| a == "--self-test") {
        return smoke(&args);
    }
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
    if desktop.is_none() && files.is_empty() && only.is_none() {
        let retired = platform::retire_previous_standalone("DCC Buddy · Voice");
        if !retired.is_empty() {
            diag::record("app.retired_previous", json!({"pids": retired}));
        }
    }
    let hot = proxy.clone();
    let shortcuts = hotkeys::Hotkeys::setup(move |id, pressed| {
        let _ = hot.send_event(EventMsg::Shortcut(id, pressed));
    });
    let panel = WindowBuilder::new().with_title("DCC Buddy · Voice");
    #[cfg(windows)]
    let panel = {
        let icon = Icon::from_resource(1, None).ok();
        panel
            .with_no_redirection_bitmap(true)
            .with_window_icon(icon.clone())
            .with_taskbar_icon(icon)
    };
    let panel = panel
        .with_decorations(false)
        .with_visible(false)
        .with_transparent(true)
        .with_always_on_top(true)
        .with_resizable(false)
        .with_inner_size(LogicalSize::new(WIDTH, OPEN))
        .build(&event_loop)?;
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
    let i18n_script = i18n_script();
    let html = include_str!("../assets/hud.html")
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
        .replace("__I18N__", &i18n_script);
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
    let hud = hud.build_gtk(panel.default_vbox().context("缺少 GTK 窗口容器")?)?;
    let overlay = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_html(
            include_str!("../assets/overlay.html")
                .replace("__TOKENS__", TOKENS)
                .replace("__I18N__", &i18n_script),
        )
        .with_transparent(true)
        .with_devtools(false);
    #[cfg(not(target_os = "linux"))]
    let overlay = overlay.build(&guide)?;
    #[cfg(target_os = "linux")]
    let overlay = overlay.build_gtk(guide.default_vbox().context("缺少 GTK 指引容器")?)?;
    platform::show_without_activation(&panel);
    let mut agent = live_call::Conversation::default();
    let start_listening = desktop.as_ref().is_some_and(|d| d.listen);
    let prefs = preferences::Preferences::load(desktop.as_deref(), host::local_only());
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
        start_listening,
        hidden_for_input: false,
        output_muted: Default::default(),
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
        duplex: Default::default(),
        task_queue: Default::default(),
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
                if changed && (app.busy || app.voice.is_some() || app.session.is_some()) {
                    app.stop_voice(Mode::Stop);
                    app.reset();
                    app.warn("桌面会话或实例已切换。原操作已停止，请再点一次开启语音。");
                    Ok(())
                } else if app.busy || app.voice.is_some() || app.session.is_some() {
                    app.warn("已唤出当前会话，正在进行的任务和目标保持不变");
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
                        app.warn("本次启动已禁用麦克风，已打开文字输入");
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
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => app.command(Command::Close),
            _ => Ok(()),
        };
        if let Err(err) = result {
            app.warn(&err.to_string())
        }
        if app.hide.is_some_and(|t| Instant::now() >= t) {
            app.clear()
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
        } else if let Some(t) = app.hide.into_iter().chain(app.consent.expires()).min() {
            ControlFlow::WaitUntil(t)
        } else {
            ControlFlow::Wait
        };
    });
}
