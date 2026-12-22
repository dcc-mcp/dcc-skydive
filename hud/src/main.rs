mod audio_io;
mod live_call;
mod session;
mod voice;
mod webrtc_peer;
mod win_target;

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use audio_io::LocalAudio;
use base64::Engine;
use live_call::{DccTarget, HttpLiveTransport, LiveCallClient};
use serde::Deserialize;
use session::{HudController, TargetWindow};
use voice::{VoiceController, VoicePhase, VoiceSnapshot};
use webrtc_peer::{IceBindOverride, PeerSession, PeerState};
use tao::dpi::{LogicalPosition, LogicalSize};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::{Window, WindowBuilder};
use wry::WebViewBuilder;

#[cfg(windows)]
use tao::platform::windows::WindowExtWindows;

const HUD_HTML: &str = include_str!("../assets/hud.html");
const OVERLAY_HTML: &str = include_str!("../assets/overlay.html");
const TARGET_HTML: &str = include_str!("../assets/target.html");

const AVATARS: &[(&str, &[u8])] = &[
    (
        "agent-buddy-256.png",
        include_bytes!("../assets/avatars/agent-buddy-256.png"),
    ),
    (
        "agent-buddy-classic-idle.png",
        include_bytes!("../assets/avatars/agent-buddy-classic-idle.png"),
    ),
    (
        "agent-buddy-classic-look.png",
        include_bytes!("../assets/avatars/agent-buddy-classic-look.png"),
    ),
    (
        "agent-buddy-classic-work.png",
        include_bytes!("../assets/avatars/agent-buddy-classic-work.png"),
    ),
    (
        "agent-buddy-classic-happy.png",
        include_bytes!("../assets/avatars/agent-buddy-classic-happy.png"),
    ),
    (
        "agent-buddy-classic-warn.png",
        include_bytes!("../assets/avatars/agent-buddy-classic-warn.png"),
    ),
];

const HUD_WIDTH: f64 = 396.0;
const HUD_HEIGHT_COLLAPSED: f64 = 80.0;
const HUD_HEIGHT_TRACE: f64 = 156.0;
const HUD_HEIGHT_EXPANDED: f64 = 446.0;

fn hud_html_with_avatars() -> String {
    let mut html = HUD_HTML.replace("__AVATAR_MAP__", &avatar_map_json());
    // No runtime asset dependencies: embed official Agent Buddy PNGs as data URIs.
    html = html.replace("__BUDDY_ICON__", &data_uri(AVATARS[0].1));
    html
}

fn avatar_map_json() -> String {
    let entries: Vec<String> = AVATARS
        .iter()
        .map(|(name, bytes)| format!("\"{name}\":\"{}\"", data_uri(bytes)))
        .collect();
    format!("{{{}}}", entries.join(","))
}

fn data_uri(bytes: &[u8]) -> String {
    format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum IpcMessage {
    Ready,
    DragWindow,
    SubmitPrompt { prompt: String },
    RequestListening,
    ClearOverlays,
    Pause,
    ResumeGuidance,
    Stop,
    ToggleExpanded,
    ToggleTrace,
    ToggleAvatar,
    ToggleReducedMotion,
    RequestControlMode,
    RefreshTargets,
    SelectTarget { hwnd: u64 },
    ObservedInput { x: f32, y: f32, label: String },
    StartVoiceCall,
    ToggleMute,
    Hangup,
    InterruptVoice,
    VoiceUtterance { text: String },
    ToggleVoiceExpanded,
}

enum UserEvent {
    Ipc(IpcMessage),
}

struct CliArgs {
    with_demo_target: bool,
    demo_target_only: bool,
    telemetry_path: Option<PathBuf>,
    live_origin: Option<String>,
    live_token: Option<String>,
    test_audio: bool,
}

fn parse_args() -> CliArgs {
    let mut with_demo_target = false;
    let mut demo_target_only = false;
    let mut telemetry_path = None;
    let mut live_origin = None;
    let mut live_token = None;
    let mut test_audio = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--with-demo-target" => with_demo_target = true,
            "--demo-target-only" => demo_target_only = true,
            "--test-audio" => test_audio = true,
            "--telemetry" => {
                if let Some(p) = args.next() {
                    telemetry_path = Some(PathBuf::from(p));
                }
            }
            "--live-origin" => {
                if let Some(v) = args.next() {
                    live_origin = Some(v);
                }
            }
            "--live-token" => {
                if let Some(v) = args.next() {
                    live_token = Some(v);
                }
            }
            _ => {}
        }
    }
    CliArgs {
        with_demo_target,
        demo_target_only,
        telemetry_path,
        live_origin,
        live_token,
        test_audio,
    }
}

fn window_hwnd(window: &Window) -> u64 {
    #[cfg(windows)]
    {
        window.hwnd() as u64
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        0
    }
}

fn append_line(path: &Option<PathBuf>, line: serde_json::Value) {
    let Some(path) = path else { return };
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

fn append_telemetry(path: &Option<PathBuf>, controller: &HudController, event: &str) {
    let Some(path) = path else { return };
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let snap = controller.snapshot();
        let line = serde_json::json!({
            "event": event,
            "state": snap.state,
            "gate_mode": snap.gate_mode,
            "gate_generation": snap.gate_generation,
            "target_hwnd": snap.target.as_ref().map(|t| format!("0x{:X}", t.hwnd)),
            "callout_count": snap.callouts.len(),
            "step_count": snap.steps.len(),
            "feedback_ms": snap.last_feedback_ms,
            "audio_level": snap.audio_level,
            "sdk_status": snap.capabilities.sdk_status,
        });
        let _ = writeln!(file, "{line}");
    }
}

fn main() {
    let args = parse_args();
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    if args.demo_target_only {
        let target_window = WindowBuilder::new()
            .with_title("Skydive Disposable Target")
            .with_inner_size(LogicalSize::new(1380.0, 780.0))
            .with_position(LogicalPosition::new(80.0, 60.0))
            .build(&event_loop)
            .expect("failed to create disposable target window");

        let _target_webview = WebViewBuilder::new()
            .with_html(TARGET_HTML)
            .build(&target_window)
            .expect("failed to create disposable target webview");

        event_loop.run(move |event, _, control_flow| {
            *control_flow = ControlFlow::Wait;
            if let Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } = event
            {
                *control_flow = ControlFlow::Exit;
            }
        });
    }

    let target_window_opt = if args.with_demo_target {
        let win = WindowBuilder::new()
            .with_title("Skydive Disposable Target")
            .with_inner_size(LogicalSize::new(1380.0, 780.0))
            .with_position(LogicalPosition::new(80.0, 60.0))
            .build(&event_loop)
            .expect("failed to create disposable target window");
        Some(win)
    } else {
        None
    };

    let _target_webview = target_window_opt.as_ref().map(|win| {
        WebViewBuilder::new()
            .with_html(TARGET_HTML)
            .build(win)
            .expect("failed to create disposable target webview")
    });

    let hud_window = WindowBuilder::new()
        .with_title("Skydive HUD")
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top(true)
        .with_resizable(false)
        .with_inner_size(LogicalSize::new(HUD_WIDTH, HUD_HEIGHT_COLLAPSED))
        .with_position(LogicalPosition::new(80.0, 850.0))
        .build(&event_loop)
        .expect("failed to create HUD window");

    let overlay_window = WindowBuilder::new()
        .with_title("Skydive Overlay")
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top(true)
        .with_visible(false)
        .with_inner_size(LogicalSize::new(320.0, 200.0))
        .with_position(LogicalPosition::new(0.0, 0.0))
        .build(&event_loop)
        .expect("failed to create overlay window");

    let hud_hwnd = window_hwnd(&hud_window);
    let overlay_hwnd = window_hwnd(&overlay_window);

    win_target::make_hud_no_taskbar_topmost(hud_hwnd);
    win_target::make_overlay_click_through(overlay_hwnd);

    let ipc_proxy = proxy.clone();
    let hud_webview = WebViewBuilder::new()
        .with_html(hud_html_with_avatars())
        .with_transparent(true)
        .with_ipc_handler(move |req| {
            if let Ok(msg) = serde_json::from_str::<IpcMessage>(req.body()) {
                let _ = ipc_proxy.send_event(UserEvent::Ipc(msg));
            }
        })
        .build(&hud_window)
        .expect("failed to create HUD webview");

    let overlay_webview = WebViewBuilder::new()
        .with_html(OVERLAY_HTML)
        .with_transparent(true)
        .build(&overlay_window)
        .expect("failed to create overlay webview");

    let mut own_hwnds = vec![hud_hwnd, overlay_hwnd];
    if let Some(win) = target_window_opt.as_ref() {
        own_hwnds.push(window_hwnd(win));
    }

    let mut controller = HudController::default();
    let mut cached_targets = win_target::list_own_disposable_targets(&own_hwnds);
    let mut last_poll = Instant::now();
    let mut pending_guide_at: Option<Instant> = None;
    let mut audio = LocalAudio::new(args.test_audio);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let mut peer_state = PeerState::default();
    let mut peer_session: Option<PeerSession> = None;

    let mut voice = VoiceController::default();
    let dcc_target = cached_targets.iter().find(|t| t.disposable).map(|disposable| DccTarget {
        app: "skydive-sandbox".to_string(),
        instance_id: format!("0x{:X}", disposable.hwnd),
        pid: disposable.pid,
    });
    if let Some(origin) = args.live_origin.as_deref()
        && let Ok(transport) = HttpLiveTransport::new(origin.to_string(), args.live_token.clone())
    {
        let client = LiveCallClient::new(Arc::new(transport));
        // Fail closed if the CueMesh Live Call service is not actually reachable.
        match client.config() {
            Ok(_) => {
                voice = VoiceController::default()
                    .with_client(client, dcc_target)
                    .with_test_audio(args.test_audio);
                controller.set_live_call_capability(origin);
            }
            Err(err) => {
                voice = VoiceController::default();
                voice.fail_call(&format!("CueMesh Live Call unreachable: {err}"));
                controller.set_live_call_unavailable();
            }
        }
    }
    let live_ready = voice.client().is_some();
    let telemetry_path = args.telemetry_path.clone();
    let append_voice_telemetry = |path: &Option<PathBuf>, event: &str, voice: &VoiceController| {
        let Some(path) = path else { return };
        let snap = voice.snapshot();
        let line = serde_json::json!({
            "event": event,
            "voice_phase": snap.phase,
            "voice_mode": snap.mode,
            "call_id": snap.call_id,
            "session_id": snap.session_id,
            "muted": snap.muted,
            "expanded": snap.expanded,
            "mic_amplitude": snap.mic_amplitude,
            "playback_amplitude": snap.playback_amplitude,
            "turns": snap.turns.len(),
            "interrupt_receipt": snap.interrupt_receipt,
            "hangup_receipt": snap.hangup_receipt,
            "first_feedback_ms": snap.first_feedback_ms,
            "first_response_audio_ms": snap.first_response_audio_ms,
            "stop_to_local_silence_ms": snap.stop_to_local_silence_ms,
            "backend_cancel_ms": snap.backend_cancel_ms,
            "status": snap.status,
            "error": snap.error,
            "transport_error": snap.transport_error,
            "test_audio": snap.test_audio,
        });
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{line}");
        }
    };

    let push_state = |ctrl: &HudController,
                      voice: &VoiceController,
                      live_ready: bool,
                      targets: &[TargetWindow],
                      hud_wv: &wry::WebView,
                      ov_wv: &wry::WebView,
                      ov_hwnd: u64,
                      hud_win: &Window| {
        let mut snap = ctrl.snapshot();
        let vsnap: VoiceSnapshot = voice.snapshot();
        if vsnap.mic_amplitude > snap.audio_level {
            snap.audio_level = vsnap.mic_amplitude;
        } else if vsnap.playback_amplitude > snap.audio_level {
            snap.audio_level = vsnap.playback_amplitude;
        }
        let snap_json = serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string());
        let voice_json = serde_json::to_string(&vsnap).unwrap_or_else(|_| "{}".to_string());
        let targets_json = serde_json::to_string(targets).unwrap_or_else(|_| "[]".to_string());
        let js = format!(
            "window.__liveReady = {live_ready}; window.__skydiveUpdate && window.__skydiveUpdate({snap_json}, {targets_json}, {voice_json});"
        );
        let _ = hud_wv.evaluate_script(&js);

        // Discrete mode heights avoid client-area churn during live capture while
        // keeping idle compact and hiding the empty trace panel.
        let height = if vsnap.expanded || snap.expanded {
            HUD_HEIGHT_EXPANDED
        } else if snap.trace_visible && !snap.steps.is_empty() {
            HUD_HEIGHT_TRACE
        } else {
            HUD_HEIGHT_COLLAPSED
        };
        let current = hud_win.inner_size();
        let expected = (height * hud_win.scale_factor()) as u32;
        if current.height != expected {
            hud_win.set_inner_size(LogicalSize::new(HUD_WIDTH, height));
        }

        let ov_visible = snap.scope_visible;
        if let Some(ref target) = snap.target {
            win_target::place_overlay_window(ov_hwnd, target.rect, ov_visible);
        } else {
            win_target::place_overlay_window(ov_hwnd, [0, 0, 1, 1], false);
        }
        let callouts_json =
            serde_json::to_string(&snap.callouts).unwrap_or_else(|_| "[]".to_string());
        let ov_js = format!(
            "window.__skydiveOverlay && window.__skydiveOverlay({callouts_json}, {});",
            snap.reduced_motion
        );
        let _ = ov_wv.evaluate_script(&ov_js);
    };

    if let Some(disposable) = cached_targets.iter().find(|t| t.disposable).cloned() {
        controller.select_target(disposable);
        append_telemetry(&telemetry_path, &controller, "auto_select_disposable");
    }

    event_loop.run(move |event, _, control_flow| {
        let next_tick = Instant::now() + Duration::from_millis(45);
        *control_flow = ControlFlow::WaitUntil(next_tick);

        match event {
            Event::UserEvent(UserEvent::Ipc(msg)) => {
                let event_name;
                match msg {
                    IpcMessage::Ready => {
                        cached_targets = win_target::list_own_disposable_targets(&own_hwnds);
                        if controller.target().is_none()
                            && let Some(t) = cached_targets.iter().find(|t| t.disposable).cloned()
                        {
                            controller.select_target(t);
                        }
                        event_name = "ready";
                    }
                    IpcMessage::DragWindow => {
                        let _ = hud_window.drag_window();
                        return;
                    }
                    IpcMessage::SubmitPrompt { prompt } => {
                        controller.submit_prompt(&prompt);
                        if controller.state() == session::HudState::Thinking {
                            pending_guide_at = Some(Instant::now() + Duration::from_millis(260));
                        }
                        event_name = "submit_prompt";
                    }
                    IpcMessage::RequestListening => {
                        controller.request_listening();
                        event_name = "request_listening";
                    }
                    IpcMessage::ClearOverlays => {
                        pending_guide_at = None;
                        controller.clear_overlays();
                        event_name = "clear_overlays";
                    }
                    IpcMessage::Pause => {
                        pending_guide_at = None;
                        controller.pause();
                        event_name = "pause";
                    }
                    IpcMessage::ResumeGuidance => {
                        controller.resume_guidance();
                        event_name = "resume_guidance";
                    }
                    IpcMessage::Stop => {
                        pending_guide_at = None;
                        controller.stop();
                        event_name = "stop";
                    }
                    IpcMessage::ToggleExpanded => {
                        controller.toggle_expanded();
                        event_name = "toggle_expanded";
                    }
                    IpcMessage::ToggleTrace => {
                        controller.toggle_trace();
                        event_name = "toggle_trace";
                    }
                    IpcMessage::ToggleAvatar => {
                        controller.toggle_avatar();
                        event_name = "toggle_avatar";
                    }
                    IpcMessage::ToggleReducedMotion => {
                        controller.toggle_reduced_motion();
                        event_name = "toggle_reduced_motion";
                    }
                    IpcMessage::RequestControlMode => {
                        controller.request_control_mode();
                        event_name = "request_control_mode";
                    }
                    IpcMessage::RefreshTargets => {
                        cached_targets = win_target::list_own_disposable_targets(&own_hwnds);
                        event_name = "refresh_targets";
                    }
                    IpcMessage::SelectTarget { hwnd } => {
                        pending_guide_at = None;
                        cached_targets = win_target::list_own_disposable_targets(&own_hwnds);
                        if let Some(found) = cached_targets.iter().find(|t| t.hwnd == hwnd).cloned()
                        {
                            controller.select_target(found);
                        }
                        event_name = "select_target";
                    }
                    IpcMessage::ObservedInput { x, y, label } => {
                        controller.record_observed_input(x, y, &label);
                        event_name = "observed_input";
                    }
                    IpcMessage::StartVoiceCall => {
                        audio.stop_capture();
                        audio.stop_playback();
                        peer_state = PeerState::default();
                        let (session, offer_sdp) =
                            match rt.block_on(webrtc_peer::create_offer(
                                Duration::from_millis(800),
                                peer_state.clone(),
                                IceBindOverride::Default,
                            )) {
                            Ok(negotiated) => negotiated,
                            Err(err) => {
                                voice.fail_call(&format!("WebRTC offer failed: {err}"));
                                append_voice_telemetry(&telemetry_path, "webrtc_offer_failed", &voice);
                                event_name = "webrtc_offer_failed";
                                append_telemetry(&telemetry_path, &controller, event_name);
                                push_state(
                                    &controller,
                                    &voice,
                                    live_ready,
                                    &cached_targets,
                                    &hud_webview,
                                    &overlay_webview,
                                    overlay_hwnd,
                                    &hud_window,
                                );
                                return;
                            }
                        };
                        peer_session = Some(session);
                        let call_result = voice.start_voice_call(&offer_sdp);
                        let setup_result = match call_result {
                            Ok(call_value) => {
                                let answer = call_value
                                    .get("sdp")
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or("");
                                let apply = match peer_session.as_ref() {
                                    Some(session) => rt.block_on(webrtc_peer::apply_answer(session, answer)),
                                    None => Err(webrtc_peer::PeerError("missing peer session".to_string())),
                                };
                                match apply {
                                    Ok(()) => audio
                                        .start_capture()
                                        .and_then(|()| audio.start_playback())
                                        .map_err(|err| format!("Audio device unavailable: {err}")),
                                    Err(err) => Err(format!("WebRTC answer rejected: {err}")),
                                }
                            }
                            Err(err) => Err(err.to_string()),
                        };
                        if let Err(reason) = setup_result {
                            let call_id = voice.call_id().map(str::to_string);
                            if let Some(session) = peer_session.take() {
                                rt.block_on(session.close());
                            }
                            audio.stop_capture();
                            audio.stop_playback();
                            if let Some(call_id) = call_id {
                                let _ = voice.hangup();
                                let _ = voice.client().map(|c| c.hangup(&call_id));
                            }
                            voice.fail_call(&reason);
                            append_voice_telemetry(&telemetry_path, "voice_setup_failed", &voice);
                        } else {
                            // Only verified ICE/DTLS `Connected` admits Listening.
                            match rt.block_on(webrtc_peer::wait_connected(
                                &peer_state,
                                Duration::from_millis(2500),
                            )) {
                                Ok(()) => {
                                    if let Some(session) = peer_session.as_ref() {
                                        rt.block_on(session.refresh_telemetry());
                                    }
                                    let t = peer_state.telemetry();
                                    append_line(
                                        &telemetry_path,
                                        serde_json::json!({
                                            "event": "webrtc_media_connected",
                                            "transport_type": t.transport_type,
                                            "selected_candidate_class": t.selected_candidate_class,
                                            "local_candidate_class": t.local_candidate_class,
                                            "opus_frames_encoded": t.media.opus_frames_encoded,
                                            "opus_packets_decoded": t.media.opus_packets_decoded,
                                            "rtp_packets_sent": t.media.rtp_packets_sent,
                                            "rtp_packets_received": t.media.rtp_packets_received,
                                            "pcm16_samples_decoded": t.media.pcm16_samples_decoded,
                                            "data_channel_messages": t.media.data_channel_messages,
                                        }),
                                    );
                                    voice.mark_transport_ready(args.test_audio);
                                }
                                Err(err) => {
                                    if let Some(session) = peer_session.take() {
                                        rt.block_on(session.close());
                                    }
                                    audio.stop_capture();
                                    audio.stop_playback();
                                    if let Some(call_id) = voice.call_id().map(str::to_string) {
                                        let _ = voice.hangup();
                                        let _ = voice.client().map(|c| c.hangup(&call_id));
                                    }
                                    voice.fail_call(&format!("WebRTC media not connected: {err}"));
                                    append_voice_telemetry(
                                        &telemetry_path,
                                        "webrtc_media_failed",
                                        &voice,
                                    );
                                }
                            }
                        }
                        controller.set_audio_level(0.0);
                        event_name = "start_voice_call";
                    }
                    IpcMessage::ToggleMute => {
                        let next = !voice.muted();
                        voice.set_muted(next);
                        if next {
                            audio.stop_capture();
                        } else if let Err(err) = audio.start_capture() {
                            voice.set_muted(true);
                            voice.apply_event(&live_call::LiveEvent {
                                seq: u64::MAX,
                                event: "live.session.warning".to_string(),
                                data: serde_json::json!({"error": err}),
                            });
                        }
                        event_name = "toggle_mute";
                    }
                    IpcMessage::Hangup => {
                        audio.stop_capture();
                        audio.stop_playback();
                        if let Some(session) = peer_session.take() {
                            rt.block_on(session.close());
                        }
                        peer_state = PeerState::default();
                        if let Err(err) = voice.hangup() {
                            voice.apply_event(&live_call::LiveEvent {
                                seq: u64::MAX,
                                event: "live.session.warning".to_string(),
                                data: serde_json::json!({"error": err.to_string()}),
                            });
                        }
                        controller.set_audio_level(0.0);
                        event_name = "hangup";
                    }
                    IpcMessage::InterruptVoice => {
                        audio.stop_playback();
                        if let Err(err) = voice.interrupt() {
                            voice.apply_event(&live_call::LiveEvent {
                                seq: u64::MAX,
                                event: "live.session.warning".to_string(),
                                data: serde_json::json!({"error": err.to_string()}),
                            });
                        }
                        controller.set_audio_level(0.0);
                        event_name = "interrupt_voice";
                    }
                    IpcMessage::VoiceUtterance { text } => {
                        let via_call = voice.submit_final_utterance(&text);
                        match via_call {
                            Ok(Some(_)) => {
                                event_name = "voice_utterance";
                            }
                            Ok(None) => {
                                controller.submit_prompt(&text);
                                if controller.state() == session::HudState::Thinking {
                                    pending_guide_at =
                                        Some(Instant::now() + Duration::from_millis(260));
                                }
                                event_name = "submit_prompt";
                            }
                            Err(err) => {
                                voice.fail_call(&err.to_string());
                                controller.submit_prompt(&text);
                                if controller.state() == session::HudState::Thinking {
                                    pending_guide_at =
                                        Some(Instant::now() + Duration::from_millis(260));
                                }
                                event_name = "submit_prompt_fallback";
                            }
                        }
                    }
                    IpcMessage::ToggleVoiceExpanded => {
                        voice.toggle_expanded();
                        controller.toggle_expanded();
                        event_name = "toggle_voice_expanded";
                    }
                }
                append_telemetry(&telemetry_path, &controller, event_name);
                append_voice_telemetry(&telemetry_path, event_name, &voice);
                push_state(
                    &controller,
                    &voice,
                    live_ready,
                    &cached_targets,
                    &hud_webview,
                    &overlay_webview,
                    overlay_hwnd,
                    &hud_window,
                );
            }
            Event::MainEventsCleared => {
                let mut state_changed = false;
                if let Some(due) = pending_guide_at
                    && Instant::now() >= due
                {
                    pending_guide_at = None;
                    controller.show_guidance_for_prompt();
                    append_telemetry(&telemetry_path, &controller, "show_guidance");
                    state_changed = true;
                }

                if voice.is_active() {
                    let samples = if voice.muted() {
                        Vec::new()
                    } else {
                        audio.capture_frame()
                    };
                    let mic_level = voice.capture_pcm16(&samples, 0.1);
                    if let Some(session) = peer_session.as_mut()
                        && !samples.is_empty()
                        && !voice.muted()
                    {
                        let _ = rt.block_on(session.outbound().send_pcm16(&samples, &peer_state));
                    }
                    let remote_pcm = peer_session
                        .as_ref()
                        .map(|s| s.take_remote_pcm16(1600))
                        .unwrap_or_default();
                    let has_remote_pcm = !remote_pcm.is_empty();
                    let out_samples = if remote_pcm.is_empty() {
                        audio.playback_frame()
                    } else {
                        audio.play_decoded(&remote_pcm);
                        remote_pcm
                    };
                    let playback_level = voice.playback_pcm16(&out_samples, 0.1);
                    if has_remote_pcm && voice.phase() == VoicePhase::Thinking {
                        voice.note_response_audio_started();
                    }
                    if let Some(session) = peer_session.as_ref() {
                        for raw in session.take_remote_events() {
                            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) {
                                voice.apply_realtime_event(&value);
                            }
                        }
                    }
                    controller.set_audio_level(mic_level.max(playback_level));
                    if mic_level > 0.001 || playback_level > 0.001 {
                        state_changed = true;
                    }
                    match voice.poll_events() {
                        Ok(accepted) if accepted > 0 => {
                            append_voice_telemetry(&telemetry_path, "voice_sse", &voice);
                            state_changed = true;
                        }
                        Ok(_) => {}
                        Err(err) => {
                            voice.fail_call(&format!("Live Call event stream failed: {err}"));
                            audio.stop_capture();
                            audio.stop_playback();
                            append_voice_telemetry(&telemetry_path, "voice_sse_error", &voice);
                            state_changed = true;
                        }
                    }
                } else {
                    controller.set_audio_level(0.0);
                }

                if last_poll.elapsed() >= Duration::from_millis(80) {
                    last_poll = Instant::now();
                    if let Some(target_hwnd) = controller.target().map(|t| t.hwnd) {
                        match win_target::query_target_rect(target_hwnd) {
                            Some(rect) => {
                                if controller.update_target_rect(rect)
                                    && !controller.callouts().is_empty()
                                {
                                    win_target::place_overlay_window(overlay_hwnd, rect, true);
                                }
                            }
                            None => {
                                pending_guide_at = None;
                                controller.invalidate_target();
                                append_telemetry(&telemetry_path, &controller, "target_invalid");
                                state_changed = true;
                            }
                        }
                    }
                }

                if voice.phase() == VoicePhase::Error && peer_state.failure_reason().is_some() {
                    // Connection failure becomes visible immediately in the expanded panel.
                    state_changed = true;
                }

                if state_changed {
                    push_state(
                        &controller,
                        &voice,
                        live_ready,
                        &cached_targets,
                        &hud_webview,
                        &overlay_webview,
                        overlay_hwnd,
                        &hud_window,
                    );
                }
            }
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
                ..
            } if window_id == hud_window.id()
                || target_window_opt
                    .as_ref()
                    .is_some_and(|w| w.id() == window_id) =>
            {
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}
