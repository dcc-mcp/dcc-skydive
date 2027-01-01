//! Reuse Desktop's @dcc-mcp/live-call over a private WebView IPC channel.
//! Only the Rust side negotiates with CueMesh and owns a microphone.
use crate::{
    Emit,
    audio_io::{Capture, rms},
    live_call::{self, Conversation},
    timing,
    voice::Mode,
    webrtc_peer::{FRAME, RATE},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use dcc_skydive::cuemesh::{Client, checked_id};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, watch},
    time::timeout,
};

pub struct Event {
    pub state: String,
    pub sdp: Option<String>,
}
pub struct Dial {
    pub id: u64,
    pub agent: Conversation,
    pub pid: Option<u32>,
    pub video_target: Option<crate::cua::Binding>,
    pub device: String,
    pub sample: Option<PathBuf>,
    pub events: mpsc::Receiver<Event>,
}
struct StreamSession<'a> {
    call: &'a str,
    session: &'a str,
    choice: crate::host::Choice,
}
fn send_frame(emit: &Emit, id: u64, pcm: &[f32]) {
    let mut bytes = [0u8; FRAME * 2];
    for (sample, slot) in pcm.iter().zip(bytes.as_chunks_mut::<2>().0) {
        slot.copy_from_slice(&((sample.clamp(-1., 1.) * 32767.) as i16).to_le_bytes());
    }
    emit(json!({"op":"rtc_frame","id":id,"data":STANDARD.encode(bytes)}))
}

fn diagnostic(event: &str) -> Result<()> {
    crate::diag::record("rtc.state", json!({"state": event}));
    match event {
        "track" => timing::mark("rtc_remote_track"),
        "output" => timing::mark("rtc_decoded_output"),
        "transcribed" => timing::mark("rtc_remote_transcription"),
        "speech_started" => timing::mark("rtc_speech_started"),
        "speech_stopped" => timing::mark("rtc_speech_stopped"),
        "audio_committed" => timing::mark("rtc_audio_committed"),
        "semantic_vad" => timing::mark("rtc_semantic_vad"),
        "server_vad" => timing::mark("rtc_server_vad"),
        "rtp" => timing::mark("rtc_inbound_packets"),
        "video_rtp" => timing::mark("rtc_video_outbound_packets"),
        "energy" => timing::mark("rtc_inbound_energy"),
        "cancel_idle" => timing::mark("rtc_cancel_idle"),
        "cancel_race" => timing::mark("rtc_cancel_race"),
        "cancel_sent" => timing::mark("rtc_cancel_sent"),
        "cancel_unsent" => timing::mark("rtc_cancel_unsent"),
        "renderer_blocked" => timing::mark("rtc_playback_blocked"),
        "backlog_recovered" => timing::mark("rtc_backlog_recovered"),
        "invalid_answer" => bail!("{}", tr!("voice.desktop.invalid_answer")),
        "unsupported" => bail!("{}", tr!("voice.desktop.unsupported")),
        "disconnected" => bail!("{}", tr!("voice.desktop.disconnected")),
        "backlog" => bail!("{}", tr!("voice.desktop.backlog")),
        "autoplay" => bail!("{}", tr!("voice.desktop.autoplay")),
        "provider_error" => bail!("{}", tr!("voice.desktop.provider_error")),
        _ => (),
    }
    Ok(())
}
impl Dial {
    pub async fn run(
        mut self,
        mut mode: watch::Receiver<Mode>,
        emit: &Emit,
        muted_output: Arc<AtomicBool>,
    ) -> Result<()> {
        let id = self.id;
        let video_on = self.video_target.is_some() && crate::realtime_cua::webrtc_video_enabled();
        timing::mark("desktop_peer_start");
        emit(
            json!({"op":"rtc_open","id":id,"silent":muted_output.load(Ordering::Acquire),"video":video_on}),
        );
        let result = self.negotiate(&mut mode, emit).await;
        emit(json!({"op":"rtc_close","id":id}));
        result
    }
    async fn negotiate(&mut self, mode: &mut watch::Receiver<Mode>, emit: &Emit) -> Result<()> {
        if matches!(*mode.borrow(), Mode::Stop | Mode::Hangup) {
            return Ok(());
        }
        // Prepare the silent offer while the local service checks the
        // session. The microphone still waits for both gates to succeed.
        let events = &mut self.events;
        let local_offer = async {
            let offer = timeout(Duration::from_secs(10), events.recv())
                .await
                .context(tr!("voice.desktop.init_timeout"))?
                .context(tr!("voice.desktop.window_closed"))?;
            diagnostic(&offer.state)?;
            let allow_video = crate::realtime_cua::webrtc_video_enabled();
            let sdp = offer
                .sdp
                .filter(|s| {
                    offer.state == "offer"
                        && s.starts_with("v=0")
                        && s.contains("m=audio")
                        && s.contains("m=application")
                        && (allow_video || !s.contains("m=video"))
                })
                .context(tr!("voice.desktop.channel_missing"))?;
            timing::mark("desktop_offer");
            Ok::<_, anyhow::Error>(sdp)
        };
        let (sdp, (client, session, target)) =
            tokio::try_join!(local_offer, self.agent.attach(self.pid, emit))?;
        timing::mark("call_identity_ready");
        if matches!(*mode.borrow(), Mode::Stop | Mode::Hangup) {
            return Ok(());
        }
        let body = self
            .agent
            .offer(&session, sdp, &target, self.sample.is_some());
        // Establish ICE in parallel with the remaining planner handshake.
        // The WebView starts with a silent source and a closed output gate.
        let id = self.id;
        let (answer, effort_stripped) = self
            .agent
            .negotiate_fast(&client, body, mode, emit, |reply| {
                if let Some(call) = reply["callId"].as_str().filter(|v| checked_id(v).is_ok())
                    && let Ok(sdp) = self.agent.verify_answer(reply, &session, &target, call)
                {
                    timing::mark("desktop_answer");
                    emit(json!({"op":"rtc_answer", "id":id, "sdp":sdp}));
                }
            })
            .await?;
        let effective_choice = self.agent.effective_choice(&answer, effort_stripped);
        let call = checked_id(
            answer["callId"]
                .as_str()
                .context(tr!("voice.call.call_id_missing"))?,
        )?;
        let media = async {
            self.agent.verify_answer(&answer, &session, &target, call)?;
            if matches!(*mode.borrow(), Mode::Stop | Mode::Hangup) {
                return Ok(());
            }
            let mut muted = matches!(*mode.borrow(), Mode::Mute);
            let deadline = tokio::time::sleep(Duration::from_secs(28));
            tokio::pin!(deadline);
            loop {
                tokio::select! {
                    biased;
                    change=mode.changed()=>{
                        if change.is_err(){return Ok(())}
                        match *mode.borrow_and_update(){
                            Mode::Stop|Mode::Hangup=>return Ok(()),
                            Mode::Mute=>muted=true,Mode::Listen=>muted=false,_=>()
                        }
                    }
                    _=&mut deadline=>bail!("{}",tr!("voice.desktop.connect_timeout")),
                    event=self.events.recv()=>{
                        let event=event.context(tr!("voice.desktop.window_closed"))?;
                        diagnostic(&event.state)?;
                        if event.state=="connected"{break}
                    }
                }
            }
            // A slow planner can leave both a successful ICE event and a
            // subsequent disconnect queued. Never open a device on that pair.
            while let Ok(event) = self.events.try_recv() {
                diagnostic(&event.state)?;
            }
            ensure!(
                !self.events.is_closed(),
                "{}",
                tr!("voice.desktop.window_closed")
            );
            if mode.has_changed().is_err() || matches!(*mode.borrow(), Mode::Stop | Mode::Hangup) {
                return Ok(());
            }
            emit(json!({"op":"rtc_admit","id":self.id}));
            timing::mark("desktop_connected");
            self.stream(
                &client,
                StreamSession {
                    call,
                    session: &session,
                    choice: effective_choice,
                },
                muted,
                mode,
                emit,
            )
            .await
        }
        .await;
        // Teardown the local media sinks before waiting on a network receipt.
        emit(json!({"op":"rtc_close","id":self.id}));
        let hung = live_call::finish(&client, call, emit, mode).await;
        emit(
            json!({"op":"backend","message":if hung.is_ok(){tr!("voice.call.ended")}else{tr!("voice.call.hangup_unconfirmed")}}),
        );
        media
    }
    async fn stream(
        &mut self,
        client: &Client,
        live: StreamSession<'_>,
        mut muted: bool,
        mode: &mut watch::Receiver<Mode>,
        emit: &Emit,
    ) -> Result<()> {
        let sample = if let Some(path) = &self.sample {
            ensure!(
                std::fs::metadata(path)?.len() < 2_000_000,
                "{}",
                tr!("voice.desktop.fixture_too_large")
            );
            let wav = sherpa_onnx::Wave::read(
                path.to_str()
                    .context(tr!("voice.desktop.fixture_path_invalid"))?,
            )
            .context(tr!("voice.desktop.fixture_unavailable"))?;
            ensure!(
                wav.sample_rate() == RATE as i32 && wav.samples().len() < RATE as usize * 16,
                "{}",
                tr!("voice.desktop.fixture_format")
            );
            let mut frames = vec![0.; RATE as usize / 2];
            frames.extend_from_slice(wav.samples());
            // Keep the test peer alive for the agent's verified receipt, not
            // for a short fixed tail. Never open a microphone for a fixture.
            frames.resize(frames.len().div_ceil(FRAME) * FRAME, 0.);
            Some(frames)
        } else {
            None
        };
        let mut mic = if sample.is_none() {
            Some(Capture::open(&self.device)?)
        } else {
            None
        };
        let speaker_focus = crate::voice::shared_speaker_focus();
        let mut last_focus_admitted = true;
        let last_voiced = sample
            .as_ref()
            .and_then(|frames| {
                frames
                    .as_chunks::<FRAME>()
                    .0
                    .iter()
                    .rposition(|frame| rms(frame) >= 0.005)
            })
            .map(|i| i * FRAME);
        let heard = Arc::new(AtomicBool::new(false));
        let settled = Arc::new(AtomicBool::new(false));
        let reply_seen = settled.clone();
        let seen = heard.clone();
        let (mut captions, notify) = crate::voice::LiveCaption::start(self.agent.computer, emit);
        let events = live_call::follow(
            client.clone(),
            live.call.into(),
            live.session.into(),
            live.choice,
            self.agent.computer,
            Arc::new(move |event| {
                if event["event"] == "live.transcript.done" {
                    seen.store(true, Ordering::Release);
                }
                if event["event"] == "live.reply.done" {
                    reply_seen.store(true, Ordering::Release);
                }
                notify(event)
            }),
        );
        tokio::pin!(events);
        let mut index = 0;
        let mut clock = tokio::time::interval(Duration::from_millis(20));
        let mut level = Instant::now();
        let mut mic_started = false;
        let mut output = false;
        let mut transcribed = false;
        // Hold live microphone transmission silent briefly right after connect so
        // the local connected chime and room decay never enter Realtime VAD as Turn 1.
        // Synthetic test fixtures keep zero blanking so benchmark timing is unchanged.
        const CHIME_BLANK_FRAMES: usize = 24; // 480 ms @ 20 ms/frame
        let silence = [0f32; FRAME];
        let mut health_at = Instant::now();
        let mut health_frames = 0u64;
        let mut health_rms_sum = 0.0f64;
        let mut health_peak = 0.0f32;
        let mut health_clipped = 0u64;
        let mut health_silent = 0u64;
        let mut silent_windows = 0u32;
        let mut silent_hint_sent = false;
        emit(json!({"op":"mute","muted":muted}));
        emit(json!({"op":"rtc_mute","id":self.id,"muted":muted}));

        let video_stop = Arc::new(AtomicBool::new(false));
        #[cfg(windows)]
        let _video_pump = if crate::realtime_cua::webrtc_video_enabled()
            && let Some((vpid, vhwnd)) = self.video_target
        {
            let stop_flag = video_stop.clone();
            let emit_v = emit.clone();
            let call_id = self.id;
            Some(std::thread::spawn(move || {
                let cfg = dcc_cua_sdk::native::NativeSessionConfig {
                    enable_human_takeover_hook: false,
                    enable_persistent_wgc: true,
                    ..Default::default()
                };
                let Ok(mut sess) = dcc_cua_sdk::native::NativeSession::open(vpid, vhwnd, cfg)
                else {
                    return;
                };
                let mut sent_first = false;
                while !stop_flag.load(Ordering::Acquire) {
                    if let Ok(frame) = sess.grab_frame(200)
                        && (!frame.reused_cached || !sent_first)
                        && let Ok(jpeg) = frame.encode_jpeg(0.70)
                    {
                        sent_first = true;
                        emit_v(json!({
                            "op": "rtc_video_frame",
                            "id": call_id,
                            "data": STANDARD.encode(&jpeg),
                        }));
                    }
                    for _ in 0..10 {
                        if stop_flag.load(Ordering::Acquire) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }))
        } else {
            None
        };

        loop {
            tokio::select! {
                biased;
                change=mode.changed()=>{
                    if change.is_err(){break}
                    let action=*mode.borrow_and_update();
                    match action{
                        Mode::Stop|Mode::Hangup=>break,
                        Mode::Mute|Mode::Listen=>{
                            muted=action==Mode::Mute;
                            captions.reset();
                            emit(json!({"op":"rtc_mute","id":self.id,"muted":muted}));
                            emit(json!({"op":"mute","muted":muted}));
                        }
                        Mode::Quiet|Mode::Interrupt=>{
                            if action==Mode::Interrupt { captions.reset(); }
                            emit(json!({"op":"rtc_quiet","id":self.id,"interrupt":action==Mode::Interrupt}));
                            emit(json!({"op":"quiet","message":if action==Mode::Quiet{tr!("voice.desktop.quiet_only")}else{tr!("voice.desktop.quiet_and_cancel")}}));
                            if action==Mode::Interrupt{
                                let (c,id,notify)=(client.clone(),live.call.to_owned(),emit.clone());
                                tokio::spawn(async move{live_call::interrupt(&c,&id,&notify).await;});
                            }
                        }
                        Mode::Release=>()
                    }
                },
                completed=&mut events=>return completed,
                event=self.events.recv()=>{
                    let event=event.context(tr!("voice.desktop.audio_channel_closed"))?;
                    diagnostic(&event.state)?;
                    output|=event.state=="output";
                    transcribed|=event.state=="transcribed";
                }
                pcm=async{
                    if let Some(m)=&mut mic{
                        let pcm=timeout(Duration::from_secs(3),m.frames.recv()).await.context(tr!("voice.desktop.no_audio"))?.context(tr!("voice.call.mic_disconnected"))?;
                        ensure!(!m.failed.load(Ordering::Acquire),"{}",tr!("voice.desktop.input_interrupted"));
                        Ok::<_,anyhow::Error>(Some(pcm))
                    }else{
                        clock.tick().await;
                        let samples=sample.as_ref().context(tr!("voice.desktop.fixture_audio_missing"))?;
                        if index == 0 {timing::mark("rtc_sample_begin")}
                        if Some(index)==last_voiced {timing::mark("rtc_last_voiced_frame")}
                        if index == samples.len() {timing::mark("rtc_sample_end")}
                        let tail=index.saturating_sub(samples.len());
                        let complete=settled.load(Ordering::Acquire)&&output&&tail>=RATE as usize*3;
                        let max_tail=if crate::computer::exchange::enabled(){1800}else{100};
                        if (complete && !self.agent.computer) || tail>=RATE as usize*max_tail {
                            if !complete {timing::mark("rtc_fixture_timeout")}
                            Ok(None)
                        }else{
                            Ok(Some(samples.get(index..index+FRAME).map_or_else(||vec![0.;FRAME], |s|s.to_vec())))
                        }
                    }
                }=>{
                    let Some(mut frame)=pcm? else{
                        let text=if transcribed||heard.load(Ordering::Acquire){tr!("voice.desktop.fixture_transcript")}else{tr!("voice.desktop.fixture_no_transcript")};
                        let sound=if output{tr!("voice.desktop.fixture_sound")}else{tr!("voice.desktop.fixture_no_sound")};
                        emit(json!({"op":"backend","message":tr!("voice.desktop.fixture_summary", transcript = text, sound = sound)}));
                        break
                    };
                    index+=FRAME;
                    if !mic_started{
                        emit(json!({"op":"listening","rtc":true,"fixture":sample.is_some()}));
                        mic_started=true
                    }
                    if !muted{
                        let live_frame_idx = index / FRAME;
                        let blanking = sample.is_none() && live_frame_idx <= CHIME_BLANK_FRAMES;
                        let frame_rms = rms(&frame);
                        let frame_peak = frame.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
                        health_frames += 1;
                        health_rms_sum += f64::from(frame_rms);
                        health_peak = health_peak.max(frame_peak);
                        if frame_peak >= 0.99 {
                            health_clipped += 1;
                        }
                        if frame_rms < 0.0015 {
                            health_silent += 1;
                        }
                        if health_at.elapsed() >= Duration::from_secs(5) && health_frames > 0 {
                            let device_name = mic
                                .as_ref()
                                .map(|m| m.info.name.as_str())
                                .unwrap_or("fixture");
                            crate::diag::record("audio.health", json!({
                                "frames": health_frames,
                                "rms_avg": (health_rms_sum / health_frames as f64 * 10000.0).round() / 10000.0,
                                "peak": (f64::from(health_peak) * 10000.0).round() / 10000.0,
                                "clipped_frames": health_clipped,
                                "silent_frames": health_silent,
                                "downmix": mic.as_ref().map(|m| m.downmix_mode().as_str()).unwrap_or("fixture"),
                                "device": device_name,
                            }));
                            if sample.is_none() {
                                if health_peak < 0.0005 && health_silent == health_frames {
                                    silent_windows = silent_windows.saturating_add(1);
                                    if !silent_hint_sent
                                        && (health_peak == 0.0 || silent_windows >= 2)
                                    {
                                        silent_hint_sent = true;
                                        crate::diag::record(
                                            "audio.silent_mic_hint",
                                            json!({
                                                "device": device_name,
                                                "windows": silent_windows,
                                            }),
                                        );
                                        emit(json!({
                                            "op": "status",
                                            "message": tr!(
                                                "voice.desktop.mic_silent_hint",
                                                device = device_name
                                            )
                                        }));
                                    }
                                } else if health_peak >= 0.002 {
                                    silent_windows = 0;
                                    silent_hint_sent = false;
                                }
                            }
                            health_at = Instant::now();
                            health_frames = 0;
                            health_rms_sum = 0.0;
                            health_peak = 0.0;
                            health_clipped = 0;
                            health_silent = 0;
                        }
                        if blanking {
                            send_frame(emit, self.id, &silence);
                        } else {
                            if sample.is_none() {
                                let owner_active = speaker_focus.gate_live_frame(&mut frame, RATE);
                                if owner_active != last_focus_admitted {
                                    last_focus_admitted = owner_active;
                                    emit(json!({"op":"speaker_focus","admitted":owner_active,"live":true}));
                                }
                            }
                            if level.elapsed()>=Duration::from_millis(34){emit(json!({"op":"level","value":rms(&frame)}));level=Instant::now()}
                            send_frame(emit,self.id,&frame);
                            captions.feed(&frame);
                        }
                    }
                }
            }
        }
        video_stop.store(true, Ordering::Release);
        Ok(())
    }
}
