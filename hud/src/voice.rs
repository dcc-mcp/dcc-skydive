use crate::{
    Emit,
    audio_io::{Capture, rms},
    live_call::Conversation,
    recognizer::{Recognizer, model_dir},
    webrtc_peer::RATE,
};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, MutexGuard, watch};

mod live_caption;
pub mod speaker_focus;
pub(crate) use live_caption::LiveCaption;
pub use speaker_focus::{SharedSpeakerFocus, SpeakerFocusMode};

static SPEAKER_FOCUS: std::sync::OnceLock<SharedSpeakerFocus> = std::sync::OnceLock::new();

/// Process-wide Speaker Diarization + Voiceprint Focus handle shared across
/// local Sherpa-ONNX dictation and live WebRTC/Realtime voice calls.
pub fn shared_speaker_focus() -> SharedSpeakerFocus {
    SPEAKER_FOCUS
        .get_or_init(|| SharedSpeakerFocus::new(SpeakerFocusMode::Adaptive))
        .clone()
}

// Retain expensive model weights, never a previous stream's samples or transcript.
static LOCAL_MODEL: Mutex<Option<Recognizer>> = Mutex::const_new(None);
pub async fn prepare() -> Result<MutexGuard<'static, Option<Recognizer>>> {
    let mut slot = LOCAL_MODEL.lock().await;
    if slot.is_none() {
        *slot = Some(tokio::task::spawn_blocking(|| Recognizer::load(&model_dir())).await??);
    }
    Ok(slot)
}

struct Decoder(MutexGuard<'static, Option<Recognizer>>);
impl Decoder {
    fn recognizer(&mut self) -> &mut Recognizer {
        self.0.as_mut().expect("prepared local recognizer")
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        self.recognizer().reset();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Listen,
    Mute,
    Interrupt,
    Quiet,
    Release,
    Hangup,
    Stop,
}
pub struct LiveVideoCall {
    pub provider: crate::realtime_cua::RealtimeProvider,
    pub host: crate::host::Host,
    pub target: crate::cua::Target,
    pub device: String,
    pub initial_prompt: Option<String>,
}

pub enum Source {
    Local(String),
    Push(String),
    File(PathBuf),
    Playback(PathBuf),
    Live(Conversation, Option<u32>, String),
    LiveVideo(Box<LiveVideoCall>),
    Desktop(Box<crate::desktop_peer::Dial>),
    Text(Conversation, Option<u32>, String),
}

pub struct Voice(watch::Sender<Mode>);
impl Voice {
    pub fn signal(&self, mode: Mode) {
        let _ = self.0.send(mode);
    }
    pub fn start(
        source: Source,
        emit: Emit,
        output: std::sync::Arc<std::sync::atomic::AtomicBool>,
        tts_speaking: std::sync::Arc<std::sync::atomic::AtomicBool>,
        send_audio: bool,
    ) -> Self {
        let (tx, rx) = watch::channel(Mode::Listen);
        // Keep CPAL streams and the Opus codec on their owning thread.
        let handle = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            handle.block_on(async move {
                let res = match source {
                    Source::Local(device) => {
                        local(device, false, send_audio, tts_speaking, rx, &emit).await
                    }
                    Source::Push(device) => {
                        local(device, true, send_audio, tts_speaking, rx, &emit).await
                    }
                    Source::File(path) => file(path, send_audio, rx, &emit).await,
                    Source::Playback(path) => sample(path, rx, &emit, output).await,
                    Source::Live(c, pid, device) => c.live(pid, device, rx, &emit, output).await,
                    Source::LiveVideo(call) => {
                        crate::realtime_cua::run_live_video_session(*call, rx, &emit, output).await
                    }
                    Source::Desktop(dial) => dial.run(rx, &emit, output).await,
                    Source::Text(c, pid, text) => c.text(pid, text, rx, &emit).await,
                };
                let rtc_unreachable = res.as_ref().err().is_some_and(|e| {
                    e.chain()
                        .any(|c| c.is::<crate::webrtc_peer::IceUnreachable>())
                });
                emit(json!({"op":"ended","error":res.err().map(|e|e.to_string()),"rtc_unreachable":rtc_unreachable}));
            })
        });
        Self(tx)
    }
}
const TTS_BARGE_IN_RMS: f32 = 0.075;
const TTS_TAIL_DURATION: Duration = Duration::from_millis(350);
const BARGE_CONFIRM_FRAMES: usize = 2;

#[derive(Default)]
struct TtsEchoGuard {
    was_tts: bool,
    tail_until: Option<Instant>,
    barge_buf: Vec<Vec<f32>>,
}

impl TtsEchoGuard {
    fn reset_barge(&mut self) {
        self.barge_buf.clear();
    }

    fn update_tts(&mut self, speaking_now: bool, now: Instant) {
        if speaking_now {
            self.was_tts = true;
            self.tail_until = None;
        } else if self.was_tts {
            self.was_tts = false;
            self.tail_until = Some(now + TTS_TAIL_DURATION);
        }
    }

    fn is_guarded(&self, speaking_now: bool, now: Instant) -> bool {
        speaking_now || self.tail_until.is_some_and(|until| now < until)
    }

    /// Evaluate an unmuted frame against the TTS echo guard.
    /// Returns `Some((barge_in, frames))` to feed into the recognizer and clip,
    /// or `None` when suppressed (with candidate loud frames retained until
    /// barge-in is confirmed).
    fn admit(
        &mut self,
        pcm: Vec<f32>,
        frame_rms: f32,
        speaking_now: bool,
        hold: bool,
        now: Instant,
    ) -> Option<(bool, Vec<Vec<f32>>)> {
        let echo_guarded = self.is_guarded(speaking_now, now);
        if echo_guarded && !hold {
            if frame_rms >= TTS_BARGE_IN_RMS {
                self.barge_buf.push(pcm);
                if self.barge_buf.len() >= BARGE_CONFIRM_FRAMES {
                    self.was_tts = false;
                    self.tail_until = None;
                    let frames = std::mem::take(&mut self.barge_buf);
                    return Some((true, frames));
                }
            } else {
                self.barge_buf.clear();
            }
            None
        } else {
            self.barge_buf.clear();
            Some((false, vec![pcm]))
        }
    }
}

// Explicit playback fixture. The first pass reads a local sample as the input
// meter only. The second pass reports actual device output. There is never a
// microphone, command, network connection or synthesized response in this path.
async fn sample(
    path: PathBuf,
    mut mode: watch::Receiver<Mode>,
    emit: &Emit,
    muted: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<()> {
    use crate::{audio_io::Speaker, timing::mark, webrtc_peer::FRAME};
    ensure!(
        std::fs::metadata(&path)?.len() <= 4 * 1024 * 1024,
        "{}",
        tr!("voice.local.sample_too_large")
    );
    let wav = sherpa_onnx::Wave::read(
        path.to_str()
            .context(tr!("voice.local.sample_path_invalid"))?,
    )
    .context(tr!("voice.local.sample_read_failed"))?;
    ensure!(
        wav.sample_rate() == RATE as i32 && wav.samples().len() < RATE as usize * 25,
        "{}",
        tr!("voice.local.sample_format")
    );
    let mut clock = tokio::time::interval(Duration::from_millis(20));
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
    emit(json!({"op":"listening","sample":true}));
    mark("sample_input");
    for frame in wav.samples().chunks(FRAME) {
        tokio::select! {
            biased;
            _=mode.changed()=>return Ok(()),
            _=clock.tick()=>{emit(json!({"op":"level","value":rms(frame)}));}
        }
    }
    emit(json!({"op":"sample_output"}));
    let out = Speaker::open(muted.clone())?;
    mark("sample_output");
    let mut audible = false;
    // The device drains this small bounded queue. Feeding from a late Windows
    // timer would insert silence between frames and stretch the utterance.
    let tail = vec![0.; FRAME];
    for frame in wav
        .samples()
        .chunks(FRAME)
        .chain(std::iter::repeat_n(tail.as_slice(), 12))
    {
        tokio::select! {
            biased;
            _=mode.changed()=>return Ok(()),
            result=tokio::time::timeout(Duration::from_secs(1),out.queue.send(frame.to_vec()))=>{
                result
                    .context(tr!("voice.local.speaker_timeout"))?
                    .context(tr!("voice.local.speaker_rejected"))?;
            }
        }
        ensure!(
            !out.failed.load(Ordering::Acquire),
            "{}",
            tr!("voice.local.sample_interrupted")
        );
        let value = out.meter.take();
        let playing = value > 0.003 && !muted.load(Ordering::Acquire);
        if playing != audible {
            mark(if playing { "audible" } else { "silent" });
            audible = playing;
        }
        if playing {
            emit(json!({"op":"level","output":true,"value":value}))
        }
    }
    mark("sample_end");
    Ok(())
}
/// Produce a mono PCM16 attachment. A bounded in-memory buffer is discarded on
/// every stop, mute, silence endpoint and disconnect. No microphone file is written.
fn wav_clip(samples: &[f32], rate: u32) -> Result<String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    ensure!(
        (8000..=RATE).contains(&rate) && !samples.is_empty() && samples.len() <= rate as usize * 30,
        "{}",
        tr!("voice.local.clip_too_short_or_long")
    );
    let stride = if rate == RATE { 3 } else { 1 };
    let hz = rate / stride as u32;
    let bytes = 2 * (samples.len() / stride) as u32;
    ensure!(
        bytes <= 1_040_000,
        "{}",
        tr!("voice.local.voice_audio_too_large")
    );
    let mut buffer = Vec::with_capacity(bytes as usize + 44);
    buffer.extend_from_slice(b"RIFF");
    buffer.extend_from_slice(&(36 + bytes).to_le_bytes());
    buffer.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    buffer.extend_from_slice(&hz.to_le_bytes());
    buffer.extend_from_slice(&(2 * hz).to_le_bytes());
    buffer.extend_from_slice(b"\x02\0\x10\0data");
    buffer.extend_from_slice(&bytes.to_le_bytes());
    for frame in samples.chunks_exact(stride) {
        let v = frame.iter().sum::<f32>() / stride as f32;
        buffer.extend_from_slice(&((v.clamp(-1., 1.) * 32767.) as i16).to_le_bytes());
    }
    Ok(STANDARD.encode(buffer))
}

async fn file(
    path: PathBuf,
    send_audio: bool,
    watch: watch::Receiver<Mode>,
    emit: &Emit,
) -> Result<()> {
    let mut decoder = Decoder(prepare().await?);
    ensure!(
        std::fs::metadata(&path)?.len() <= 4 * 1024 * 1024,
        "{}",
        tr!("voice.local.file_too_large")
    );
    let results = if crate::timing::enabled() {
        paced(&path, decoder.recognizer(), &watch, emit).await?
    } else {
        decoder.recognizer().transcribe(&path)?
    };
    ensure!(
        results.len() == 1,
        "{}",
        tr!("voice.local.single_command_only")
    );
    if !watch.has_changed().unwrap_or(true) {
        let audio = if send_audio {
            let wave = sherpa_onnx::Wave::read(
                path.to_str()
                    .context(tr!("voice.local.file_path_invalid"))?,
            )
            .context(tr!("voice.local.file_open_failed"))?;
            Some(wav_clip(wave.samples(), wave.sample_rate() as u32)?)
        } else {
            None
        };
        emit(json!({"op":"final","text":results[0],"file":true,"audio":audio}));
    }
    Ok(())
}
/// Feed a test recording in real time with the same decoder and endpoint
/// detection used by the microphone. Never forward a partial utterance.
async fn paced(
    path: &std::path::Path,
    asr: &mut Recognizer,
    stop: &watch::Receiver<Mode>,
    emit: &Emit,
) -> Result<Vec<String>> {
    use crate::timing::mark;
    let wav = sherpa_onnx::Wave::read(
        path.to_str()
            .context(tr!("voice.local.file_path_invalid"))?,
    )
    .context(tr!("voice.local.test_read_failed"))?;
    let rate = wav.sample_rate() as u32;
    ensure!(
        (8000..=RATE).contains(&rate) && wav.samples().len() < rate as usize * 27,
        "{}",
        tr!("voice.local.test_too_short_or_long")
    );
    let length = rate as usize / 50;
    let mut pcm = vec![0.; length * 20];
    pcm.extend_from_slice(wav.samples());
    let last = pcm
        .chunks(length)
        .enumerate()
        .rfind(|(_, frame)| rms(frame) >= 0.005)
        .map(|(i, _)| i)
        .context(tr!("voice.local.no_speech"))?;
    pcm.resize(pcm.len() + length * 120, 0.);
    let mut timer = tokio::time::interval(Duration::from_millis(20));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
    let mut result = vec![];
    mark("audio_begin");
    for (i, chunk) in pcm.chunks(length).enumerate() {
        timer.tick().await;
        ensure!(
            !stop.has_changed().unwrap_or(true),
            "{}",
            tr!("voice.local.playback_stopped")
        );
        if i == last {
            mark("last_voiced_frame")
        }
        if let Some(t) = asr.push(rate, chunk)? {
            if t.complete {
                result.push(t.text);
                if i >= last {
                    break;
                }
            } else {
                emit(json!({"op":"partial","text":t.text}));
            }
        }
    }
    Ok(result)
}
async fn local(
    device: String,
    hold: bool,
    send_audio: bool,
    tts_speaking: std::sync::Arc<std::sync::atomic::AtomicBool>,
    mut mode: watch::Receiver<Mode>,
    emit: &Emit,
) -> Result<()> {
    let mut decoder = Decoder(prepare().await?);
    let recognizer = decoder.recognizer();
    if mode.has_changed().unwrap_or(true)
        && matches!(*mode.borrow(), Mode::Stop | Mode::Hangup | Mode::Release)
    {
        return Ok(());
    }
    let mut mic = Capture::open(&device)?;
    let speaker_focus = shared_speaker_focus();
    let mut utterance_pcm: Vec<f32> = Vec::new();
    let mut first = true;
    let mut muted = false;
    let mut finals = Vec::new();
    let mut clip = Vec::new();
    let began = Instant::now();
    let mut level_at = Instant::now();
    let mut guard = TtsEchoGuard::default();
    loop {
        tokio::select! {
            biased;
            result=mode.changed()=>{
                if result.is_err(){return Ok(())}
                let signal=*mode.borrow_and_update();
                match signal{
                    Mode::Stop|Mode::Hangup=>return Ok(()),
                    Mode::Release if hold=>{
                        ensure!(!muted,"{}",tr!("voice.local.ptt_interrupted"));
                        let mut frames=mic.finish()?;
                        while let Ok(frame)=frames.try_recv(){
                            if send_audio{clip.extend_from_slice(&frame)}
                            if let Some(t)=recognizer.push(RATE,&frame)? && t.complete {finals.push(t.text)}
                        }
                        if let Some(text)=recognizer.finish(RATE)? {finals.push(text)}
                        ensure!(finals.len()==1,"{}",tr!("voice.local.ptt_one_command"));
                        if !mode.has_changed().unwrap_or(true) {
                            let audio=send_audio.then(||wav_clip(&clip,RATE)).transpose()?;
                            emit(json!({"op":"final","text":finals[0],"audio":audio}));
                        }
                        return Ok(())
                    }
                    Mode::Release|Mode::Quiet=>(),
                    Mode::Listen|Mode::Mute|Mode::Interrupt=>{
                        if hold && signal!=Mode::Listen{return Ok(())}
                        recognizer.reset();
                        clip.clear();
                        utterance_pcm.clear();
                        guard.reset_barge();
                        while mic.frames.try_recv().is_ok(){}
                        if signal!=Mode::Interrupt{muted=signal==Mode::Mute;}
                        emit(json!({"op":"mute","muted":muted}));
                    }
                }
            },
            data=tokio::time::timeout(Duration::from_secs(3),mic.frames.recv())=>{
                let pcm=data.context(tr!("voice.local.mic_no_audio"))?.context(tr!("voice.call.mic_disconnected"))?;
                ensure!(!mic.failed.load(Ordering::Acquire),"{}",tr!("voice.desktop.input_interrupted"));
                ensure!(!hold || began.elapsed()<Duration::from_secs(30),"{}",tr!("voice.local.hold_timeout"));
                let now = Instant::now();
                let speaking_now = tts_speaking.load(Ordering::Acquire);
                // Keep tracking TTS completion while muted so a long mute never
                // starts a stale echo tail on the first unmuted frame.
                guard.update_tts(speaking_now, now);
                if muted {continue}
                if first{
                    emit(json!({"op":"listening","rtc":false}));
                    first=false;
                }
                let frame_rms = rms(&pcm);
                let Some((barge_in, frames)) = guard.admit(pcm, frame_rms, speaking_now, hold, now) else {
                    recognizer.reset();
                    clip.clear();
                    utterance_pcm.clear();
                    continue;
                };
                if barge_in {
                    // Sustained close-talk voice breaks through local TTS immediately.
                    tts_speaking.store(false, Ordering::Release);
                    emit(json!({"op":"tts_barge_in"}));
                }
                if level_at.elapsed()>=Duration::from_millis(30){
                    emit(json!({"op":"level","value":frame_rms}));level_at=Instant::now();
                }
                for frame in frames {
                    if send_audio {
                        ensure!(
                            clip.len() < RATE as usize * 30,
                            "{}",
                            tr!("voice.local.clip_too_long")
                        );
                        clip.extend_from_slice(&frame);
                    }
                    if !hold && utterance_pcm.len() < RATE as usize * 30 {
                        utterance_pcm.extend_from_slice(&frame);
                    }
                    let heard = recognizer.push(RATE, &frame)?;
                    if let Some(heard) = heard
                        && !mode.has_changed().unwrap_or(true)
                        && !mic.failed.load(Ordering::Acquire)
                    {
                        if hold && heard.complete {
                            finals.push(heard.text.clone())
                        }
                        if heard.complete && !hold {
                            let focus = speaker_focus.evaluate_utterance(&utterance_pcm, RATE);
                            utterance_pcm.clear();
                            emit(json!({
                                "op": "speaker_focus",
                                "admitted": focus.admitted,
                                "verdict": focus.verdict,
                                "similarity": focus.similarity,
                                "speaker_id": focus.speaker_id,
                                "owner_ratio": focus.owner_ratio,
                                "backend": focus.backend.as_str(),
                                "segments": focus.segments,
                            }));
                            if !focus.admitted {
                                crate::diag::record(
                                    "voice.speaker_focus_filtered",
                                    json!({
                                        "verdict": focus.verdict,
                                        "similarity": focus.similarity,
                                        "speaker_id": focus.speaker_id,
                                        "backend": focus.backend.as_str(),
                                        "segments": focus.segments.len(),
                                    }),
                                );
                                clip.clear();
                                continue;
                            }
                        }
                        let audio = (send_audio && heard.complete && !hold)
                            .then(|| wav_clip(&clip, RATE))
                            .transpose()?;
                        emit(json!({
                            "op": if heard.complete && !hold { "final" } else { "partial" },
                            "text": heard.text,
                            "audio": audio
                        }));
                    }
                    if !hold && recognizer.at_boundary() {
                        clip.clear();
                        utterance_pcm.clear();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tts_completion_tracked_while_muted_avoids_stale_tail_on_unmute() {
        let mut guard = TtsEchoGuard::default();
        let t0 = Instant::now();
        guard.update_tts(true, t0);
        // TTS stops during mute; tail starts immediately at t0 + 50 ms.
        guard.update_tts(false, t0 + Duration::from_millis(50));
        // Short mute (100 ms after TTS ended): tail is still active.
        assert!(guard.is_guarded(false, t0 + Duration::from_millis(150)));
        // Long mute (500 ms after TTS ended): tail has already expired.
        assert!(!guard.is_guarded(false, t0 + Duration::from_millis(550)));
        let soft = vec![0.02f32; 4];
        let admitted = guard.admit(
            soft.clone(),
            0.02,
            false,
            false,
            t0 + Duration::from_millis(550),
        );
        assert_eq!(admitted, Some((false, vec![soft])));
    }

    #[test]
    fn barge_in_retains_candidate_frame_and_emits_both_in_order() {
        let mut guard = TtsEchoGuard::default();
        let t0 = Instant::now();
        guard.update_tts(true, t0);
        let first_loud = vec![0.1f32; 4];
        let second_loud = vec![0.12f32; 4];
        let soft = vec![0.01f32; 4];

        // First loud frame is buffered (not admitted yet).
        assert!(
            guard
                .admit(first_loud.clone(), 0.1, true, false, t0)
                .is_none()
        );
        // A quiet frame cancels the pending candidate.
        assert!(guard.admit(soft, 0.01, true, false, t0).is_none());
        assert!(guard.barge_buf.is_empty());

        // Two consecutive loud frames confirm barge-in and return both in order.
        assert!(
            guard
                .admit(first_loud.clone(), 0.1, true, false, t0)
                .is_none()
        );
        let confirmed = guard.admit(second_loud.clone(), 0.12, true, false, t0);
        assert_eq!(confirmed, Some((true, vec![first_loud, second_loud])));
        assert!(!guard.is_guarded(false, t0));
    }
}
