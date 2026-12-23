#![cfg_attr(not(test), windows_subsystem = "windows")]

mod actions;
mod audio_io;
mod cua;
mod decision;
mod host;
mod intent;
mod live_call;
#[cfg(windows)]
#[path = "win_target.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "mac_target.rs"]
mod platform;
mod recognizer;
mod session;
use dcc_skydive::keyboard as shortcut;
mod voice;
mod webrtc_peer;

use crate::{
    cua::{Scope, Target},
    intent::Intent,
    voice::{Mode, Source, Voice},
};
use anyhow::{Context, Result, ensure};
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
use wry::{WebView, WebViewBuilder};

type Emit = Arc<dyn Fn(Value) + Send + Sync>;
const TOKENS: &str = include_str!("../assets/tokens.css");
const WIDTH: f64 = 412.;
const OPEN: f64 = 546.;
const SMALL: f64 = 244.;
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Command {
    Ready,
    Catalog { agent: String },
    Configure { choice: host::Choice },
    Intelligence { enabled: bool },
    Drag,
    Resize { expanded: bool },
    Close,
    Stop,
    Hangup,
    Submit { text: String },
    Listen { device: String },
    File { index: usize },
    Call { device: String },
    Ask { text: String },
    Interrupt,
    Mute { muted: bool },
    Output { muted: bool },
}
#[derive(Copy, Clone)]
enum Lane {
    View,
    Voice(u64),
    Window(u64),
    Plan(u64),
}
enum EventMsg {
    Ui(Command),
    Update(Lane, Value),
    Shortcut(bool),
    Reopen(Arc<host::Desktop>),
    Decision(u64, Result<decision::Decision>),
    Foreground(Option<(u32, u64)>),
}

struct App {
    proxy: EventLoopProxy<EventMsg>,
    hud: WebView,
    overlay: WebView,
    panel: Window,
    guide: Window,
    prior: Option<(u32, u64)>,
    scope: Option<Scope>,
    queued: Option<(Intent, String)>,
    planning: Option<tokio::sync::watch::Sender<Mode>>,
    plan_epoch: u64,
    intelligent: bool,
    start_listening: bool,
    hidden_for_input: bool,
    output_muted: Arc<std::sync::atomic::AtomicBool>,
    target: Option<Target>,
    session: Option<session::Session>,
    voice: Option<Voice>,
    agent: live_call::Conversation,
    window_epoch: u64,
    voice_epoch: u64,
    bound: bool,
    busy: bool,
    remote: bool,
    files: Vec<PathBuf>,
    hide: Option<Instant>,
    shortcuts: (bool, bool),
    closing: Option<Instant>,
    workers: usize,
}

impl App {
    fn callback(&self, lane: Lane) -> Emit {
        let proxy = self.proxy.clone();
        Arc::new(move |value| {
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
        platform::overlay(&self.guide, None);
    }
    fn stop_voice(&mut self, mode: Mode) {
        self.voice_epoch += 1;
        if let Some(v) = self.voice.take() {
            v.signal(mode);
        }
        self.remote = false;
        self.show(json!({"op":"ended"}));
    }
    fn reset(&mut self) {
        self.restore_panel();
        self.plan_epoch += 1;
        if let Some(cancel) = self.planning.take() {
            let _ = cancel.send(Mode::Stop);
        }
        self.queued = None;
        self.scope = None;
        self.session = None;
        self.bound = false;
        self.busy = false;
        self.target = None;
        self.window_epoch += 1;
        self.stop_voice(Mode::Stop);
        self.clear();
        self.show(json!({"op":"stopped"}));
    }
    fn start(&mut self, input: Source) -> Result<()> {
        ensure!(self.voice.is_none(), "请先结束当前语音或任务");
        ensure!(
            self.files.is_empty() || !matches!(&input, Source::Local(_) | Source::Live(..)),
            "录音验收模式不使用麦克风，请从正常入口启动语音"
        );
        self.remote = matches!(&input, Source::Live(..) | Source::Text(..));
        if self.remote {
            ensure!(!self.busy && self.session.is_none(), "请先结束本地窗口控制");
        }
        self.voice_epoch += 1;
        self.workers += 1;
        let kind = match input {
            Source::Live(..) => "rtc",
            Source::Local(_) => "mic",
            Source::File(_) => "file",
            Source::Text(..) => "text",
        };
        self.voice = Some(Voice::start(
            input,
            self.callback(Lane::Voice(self.voice_epoch)),
            self.output_muted.clone(),
        ));
        self.show(json!({"op":"starting","kind":kind}));
        Ok(())
    }

    fn agent_target(&mut self) -> Result<Option<u32>> {
        ensure!(
            self.voice.is_none() && !self.busy,
            "请先结束本地语音或等待当前操作完成"
        );
        ensure!(self.planning.is_none(), "请先等待当前任务完成");
        let pid = self.target.as_ref().map(|t| t.pid);
        self.window_epoch += 1;
        self.session = None;
        self.bound = false;
        self.clear();
        self.show(json!({"op":"agent","pid":pid}));
        Ok(pid)
    }
    fn submit(&mut self, text: &str, file: bool) -> Result<()> {
        ensure!(
            !text.trim().is_empty() && text.len() <= 2048,
            "请简短描述要执行的操作"
        );
        self.show(json!({"op":"user","text":text}));
        let cmd = intent::parse(text);
        if cmd == Some(Intent::Stop) {
            self.reset();
            return Ok(());
        }
        ensure!(!self.remote, "请先结束实时通话或等待智能任务完成");
        if cmd == Some(Intent::Cancel) && self.busy {
            self.reset();
            return Ok(());
        }
        ensure!(!self.busy, "上一步仍在处理，此指令没有排队");
        ensure!(
            !file || cmd != Some(Intent::Confirm),
            "录音不能确认操作，请检查后手动确认"
        );
        if let Some(intent @ (Intent::Confirm | Intent::Cancel | Intent::Clear)) = cmd {
            ensure!(self.bound, "没有等待确认的操作");
            return self.submit_window(intent, text);
        }
        self.plan_epoch += 1;
        let epoch = self.plan_epoch;
        let (tx, rx) = tokio::sync::watch::channel(Mode::Listen);
        self.planning = Some(tx);
        self.busy = true;
        self.show(json!({"op":"working"}));
        let proxy = self.proxy.clone();
        let speak = self.callback(Lane::Plan(epoch));
        let known = self
            .target
            .as_ref()
            .map(|t| (t.pid, t.window_id))
            .or(self.prior);
        let agent = self.agent.clone();
        let allow = self.intelligent;
        let text = text.to_owned();
        self.workers += 1;
        tokio::spawn(async move {
            let result = decision::resolve(text, known, agent, allow, file, rx, &speak).await;
            let _ = proxy.send_event(EventMsg::Decision(epoch, result));
        });
        Ok(())
    }
    fn dispatch(&mut self, epoch: u64, result: Result<decision::Decision>) -> Result<()> {
        self.workers = self.workers.saturating_sub(1);
        if epoch != self.plan_epoch {
            return Ok(());
        }
        self.planning = None;
        self.busy = false;
        match result {
            Ok(decision::Decision::Route(t, scope, cmd, caption)) => {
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
                ));
            }
            other => {
                self.window_epoch += 1;
                self.session = None;
                self.scope = None;
                self.bound = false;
                self.target = None;
                self.clear();
                if let decision::Decision::Reply(message) = other? {
                    self.show(json!({"op":"result","message":message}));
                }
            }
        }
        Ok(())
    }
    fn submit_window(&mut self, intent: Intent, caption: &str) -> Result<()> {
        let hide = intent == Intent::Confirm && self.scope == Some(Scope::Pointer);
        self.session
            .as_ref()
            .context("请重新连接目标窗口")?
            .submit(intent, caption.to_owned())?;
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
    fn command(&mut self, cmd: Command) -> Result<()> {
        match cmd {
            Command::Ready => {
                let inputs = if self.files.is_empty() {
                    audio_io::inputs()
                } else {
                    Vec::new()
                };
                let names: Vec<_> = self
                    .files
                    .iter()
                    .filter_map(|p| p.file_name())
                    .map(|n| n.to_string_lossy())
                    .collect();
                self.show(
                    json!({"op":"ready","inputs":inputs,"files":names,"hotkeys":self.shortcuts,
                    "available":recognizer::model_dir().join("tokens.txt").is_file(),
                    "choice":self.agent.choice,"intelligent":self.intelligent,"online":true}),
                );
                if std::mem::take(&mut self.start_listening) && !inputs.is_empty() {
                    self.start(Source::Local(String::new()))?;
                }
            }
            Command::Catalog { agent } => {
                let mut choice = self.agent.choice.clone();
                if choice.agent != agent {
                    choice = host::Choice {
                        agent,
                        ..Default::default()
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
            Command::Configure { choice } => {
                ensure!(!self.busy && !self.remote, "请在任务结束后切换模型");
                dcc_skydive::cuemesh::checked_id(&choice.agent)?;
                self.agent.choose(choice);
                self.show(json!({"op":"configured","choice":self.agent.choice}));
            }
            Command::Intelligence { enabled } => self.intelligent = enabled,
            Command::Resize { expanded } => {
                self.panel
                    .set_inner_size(LogicalSize::new(WIDTH, if expanded { OPEN } else { SMALL }));
                if expanded {
                    place_on_screen(&self.panel, false)
                }
            }
            Command::Drag => {
                let _ = self.panel.drag_window();
            }
            Command::Stop => self.reset(),
            Command::Close => {
                self.reset();
                self.closing = Some(Instant::now() + Duration::from_secs(12));
                self.panel.set_visible(false);
            }
            Command::Submit { text } => self.submit(&text, false)?,
            Command::Listen { device } => self.start(Source::Local(device))?,
            Command::File { index } => self.start(Source::File(
                self.files.get(index).context("音频文件不可用")?.clone(),
            ))?,
            Command::Call { device } => {
                let pid = self.agent_target()?;
                self.start(Source::Live(self.agent.clone(), pid, device))?;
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
            Command::Hangup => self.stop_voice(Mode::Hangup),
            Command::Mute { muted } => {
                if let Some(v) = &self.voice {
                    v.signal(if muted { Mode::Mute } else { Mode::Listen })
                }
            }
            Command::Output { muted } => {
                self.output_muted
                    .store(muted, std::sync::atomic::Ordering::Release);
                self.show(json!({"op":"output","muted":muted}));
            }
            Command::Interrupt => {
                if let Some(v) = &self.voice {
                    v.signal(Mode::Interrupt)
                }
            }
        }
        Ok(())
    }
    fn update(&mut self, lane: Lane, value: Value) -> Result<()> {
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
            _ => (),
        }
        match op {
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
                self.restore_panel();
                self.busy = false;
                self.clear();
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
                self.voice = None;
                self.remote = false;
            }
            "final" => {
                return self.submit(
                    value["text"].as_str().unwrap_or_default(),
                    value["file"] == true,
                );
            }
            _ => (),
        }
        self.show(value);
        Ok(())
    }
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
            origin = PhysicalPosition::new(max_x, pos.y + 64)
        }
        origin.x = origin.x.clamp(pos.x, max_x);
        origin.y = origin.y.clamp(pos.y, max_y);
        panel.set_outer_position(origin);
    }
}

fn smoke(args: &[String]) -> Result<()> {
    let _ = cua::verify_bundle()?;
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
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.as_slice() == ["--check-bundle"] {
        cua::verify_bundle()?;
        recognizer::Recognizer::load(&recognizer::model_dir())?;
        return Ok(());
    }
    let desktop = if args.as_slice() == ["--desktop"] {
        Some(Arc::new(host::Desktop::read()?))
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
        args[1..].iter().take(20).map(PathBuf::from).collect()
    } else {
        Vec::new()
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?;
    let _guard = runtime.enter();
    // Model initialization can overlap first paint. This opens no microphone or session.
    runtime.spawn(async {
        drop(voice::prepare().await);
    });
    let event_loop = EventLoopBuilder::<EventMsg>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    if desktop.is_some() {
        let wake = proxy.clone();
        std::thread::spawn(move || {
            while let Ok(context) = host::Desktop::read() {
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
        if let Ok(items) = cua::windows().await {
            let target = items
                .iter()
                .find(|w| w.is_foreground)
                .map(|t| (t.pid, t.window_id));
            let _ = prior.send_event(EventMsg::Foreground(target));
        }
    });
    let hot = proxy.clone();
    let shortcuts = platform::shortcuts(move |stop| {
        let _ = hot.send_event(EventMsg::Shortcut(stop));
    });
    let panel = WindowBuilder::new().with_title("DCC Buddy · Voice");
    #[cfg(windows)]
    let panel = {
        let icon = Icon::from_resource(1, None).ok();
        panel.with_window_icon(icon.clone()).with_taskbar_icon(icon)
    };
    let panel = panel
        .with_decorations(false)
        .with_visible(false)
        .with_transparent(true)
        .with_always_on_top(true)
        .with_resizable(false)
        .with_inner_size(LogicalSize::new(WIDTH, SMALL))
        .build(&event_loop)?;
    place_on_screen(&panel, true);
    let guide = WindowBuilder::new();
    #[cfg(windows)]
    let guide = guide.with_skip_taskbar(true);
    let guide = guide
        .with_title("DCC Buddy · 指引")
        .with_decorations(false)
        .with_visible(false)
        .with_transparent(true)
        .with_always_on_top(true)
        .with_resizable(false)
        .build(&event_loop)?;
    platform::configure_overlay(&guide);
    let ipc = proxy.clone();
    let html = include_str!("../assets/hud.html")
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
        );
    let hud = WebViewBuilder::new()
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
        })
        .build(&panel)?;
    let overlay = WebViewBuilder::new()
        .with_html(include_str!("../assets/overlay.html").replace("__TOKENS__", TOKENS))
        .with_transparent(true)
        .with_devtools(false)
        .build(&guide)?;
    panel.set_visible(true);
    let mut agent = live_call::Conversation::default();
    let start_listening = desktop.as_ref().is_some_and(|d| d.listen);
    agent.choose(
        desktop
            .as_ref()
            .map(|d| d.choice.clone())
            .unwrap_or_else(host::Choice::initial),
    );
    agent.host.desktop = desktop;
    let mut app = App {
        proxy,
        hud,
        overlay,
        panel,
        guide,
        queued: None,
        prior: None,
        scope: None,
        planning: None,
        plan_epoch: 0,
        start_listening,
        hidden_for_input: false,
        output_muted: Default::default(),
        intelligent: agent.host.desktop.is_some(),
        target: None,
        session: None,
        voice: None,
        agent,
        window_epoch: 0,
        voice_epoch: 0,
        bound: false,
        busy: false,
        remote: false,
        files,
        hide: None,
        shortcuts,
        closing: None,
        workers: 0,
    };
    event_loop.run(move |event, _, flow| {
        let result = match event {
            Event::UserEvent(EventMsg::Ui(cmd)) if app.closing.is_none() => app.command(cmd),
            Event::UserEvent(EventMsg::Update(lane, value)) => app.update(lane, value),
            Event::UserEvent(EventMsg::Decision(id, d)) => app.dispatch(id, d),
            Event::UserEvent(EventMsg::Reopen(context)) if app.closing.is_none() => {
                app.panel.set_minimized(false);
                app.panel.set_visible(true);
                app.panel.set_focus();
                if app.busy || app.voice.is_some() || app.session.is_some() {
                    app.warn("已唤出当前会话，正在进行的任务和目标保持不变");
                    Ok(())
                } else {
                    if app
                        .agent
                        .host
                        .desktop
                        .as_ref()
                        .is_none_or(|d| d.session != context.session || d.port != context.port)
                    {
                        app.agent = Default::default();
                        app.show(json!({"op":"new_session"}));
                    }
                    app.agent.choose(context.choice.clone());
                    app.agent.host.desktop = Some(context.clone());
                    app.show(json!({"op":"configured","choice":context.choice}));
                    if context.listen {
                        app.start(Source::Local(String::new()))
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
            Event::UserEvent(EventMsg::Shortcut(stop)) if app.closing.is_none() => {
                if stop {
                    app.reset()
                } else {
                    app.panel.set_minimized(false);
                    app.panel.set_visible(true);
                    app.panel.set_focus();
                }
                Ok(())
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
        *flow = if let Some(deadline) = app.closing {
            if app.workers == 0 || Instant::now() >= deadline {
                ControlFlow::Exit
            } else {
                ControlFlow::WaitUntil(deadline)
            }
        } else if let Some(t) = app.hide {
            ControlFlow::WaitUntil(t)
        } else {
            ControlFlow::Wait
        };
    });
}
