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
pub(crate) use live_caption::LiveCaption;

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
pub enum Source {
    Local(String),
    Push(String),
    File(PathBuf),
    Playback(PathBuf),
    Live(Conversation, Option<u32>, String),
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
        "样本过大"
    );
    let wav =
        sherpa_onnx::Wave::read(path.to_str().context("无效路径")?).context("无法读取音频样本")?;
    ensure!(
        wav.sample_rate() == RATE as i32 && wav.samples().len() < RATE as usize * 25,
        "试听需要 25 秒以内的 48 kHz 单声道样本"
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
                result.context("扬声器播放超时")?.context("扬声器未接收样本")?;
            }
        }
        ensure!(!out.failed.load(Ordering::Acquire), "样本播放中断");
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
        "请使用 30 秒以内的短语音"
    );
    let stride = if rate == RATE { 3 } else { 1 };
    let hz = rate / stride as u32;
    let bytes = 2 * (samples.len() / stride) as u32;
    ensure!(bytes <= 1_040_000, "原声音频太大，请缩短指令");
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
        "录音过大，请使用 30 秒以内的短指令"
    );
    let results = if crate::timing::enabled() {
        paced(&path, decoder.recognizer(), &watch, emit).await?
    } else {
        decoder.recognizer().transcribe(&path)?
    };
    ensure!(results.len() == 1, "请提供仅含一条清晰指令的音频");
    if !watch.has_changed().unwrap_or(true) {
        let audio = if send_audio {
            let wave = sherpa_onnx::Wave::read(path.to_str().context("录音路径无效")?)
                .context("无法打开录音")?;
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
    let wav = sherpa_onnx::Wave::read(path.to_str().context("无效录音路径")?)
        .context("无法读取测试录音")?;
    let rate = wav.sample_rate() as u32;
    ensure!(
        (8000..=RATE).contains(&rate) && wav.samples().len() < rate as usize * 27,
        "测试录音需要短于 27 秒"
    );
    let length = rate as usize / 50;
    let mut pcm = vec![0.; length * 20];
    pcm.extend_from_slice(wav.samples());
    let last = pcm
        .chunks(length)
        .enumerate()
        .rfind(|(_, frame)| rms(frame) >= 0.005)
        .map(|(i, _)| i)
        .context("未检测到语音")?;
    pcm.resize(pcm.len() + length * 120, 0.);
    let mut timer = tokio::time::interval(Duration::from_millis(20));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
    let mut result = vec![];
    mark("audio_begin");
    for (i, chunk) in pcm.chunks(length).enumerate() {
        timer.tick().await;
        ensure!(!stop.has_changed().unwrap_or(true), "已停止回放");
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
    let mut first = true;
    let mut muted = false;
    let mut finals = Vec::new();
    let mut clip = Vec::new();
    let began = Instant::now();
    let mut level_at = Instant::now();
    let mut was_tts = false;
    let mut tts_tail_until: Option<Instant> = None;
    let mut barge_frames: u8 = 0;
    const TTS_BARGE_IN_RMS: f32 = 0.075;
    loop {
        tokio::select! {
            biased;
            result=mode.changed()=>{
                if result.is_err(){return Ok(())}
                let signal=*mode.borrow_and_update();
                match signal{
                    Mode::Stop|Mode::Hangup=>return Ok(()),
                    Mode::Release if hold=>{
                        ensure!(!muted,"录音中断，未执行");
                        let mut frames=mic.finish()?;
                        while let Ok(frame)=frames.try_recv(){
                            if send_audio{clip.extend_from_slice(&frame)}
                            if let Some(t)=recognizer.push(RATE,&frame)? && t.complete {finals.push(t.text)}
                        }
                        if let Some(text)=recognizer.finish(RATE)? {finals.push(text)}
                        ensure!(finals.len()==1,"请按住说完一条指令再松开");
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
                        while mic.frames.try_recv().is_ok(){}
                        if signal!=Mode::Interrupt{muted=signal==Mode::Mute;}
                        emit(json!({"op":"mute","muted":muted}));
                    }
                }
            },
            data=tokio::time::timeout(Duration::from_secs(3),mic.frames.recv())=>{
                let pcm=data.context("麦克风没有音频，请检查设备权限")?.context("麦克风已断开")?;
                ensure!(!mic.failed.load(Ordering::Acquire),"音频已中断，未提交未完成的语音");
                ensure!(!hold || began.elapsed()<Duration::from_secs(30),"按住说话已超时，未发送");
                if muted {continue}
                if first{
                    emit(json!({"op":"listening","rtc":false}));
                    first=false;
                }
                let frame_rms = rms(&pcm);
                let speaking_now = tts_speaking.load(Ordering::Acquire);
                if speaking_now {
                    was_tts = true;
                    tts_tail_until = None;
                } else if was_tts {
                    was_tts = false;
                    tts_tail_until = Some(Instant::now() + Duration::from_millis(350));
                }
                let echo_guarded = speaking_now
                    || tts_tail_until.is_some_and(|until| Instant::now() < until);
                if echo_guarded && !hold {
                    if frame_rms >= TTS_BARGE_IN_RMS {
                        barge_frames = barge_frames.saturating_add(1);
                    } else {
                        barge_frames = 0;
                    }
                    if barge_frames >= 2 {
                        // Sustained close-talk voice breaks through local TTS immediately.
                        tts_speaking.store(false, Ordering::Release);
                        was_tts = false;
                        tts_tail_until = None;
                        barge_frames = 0;
                        emit(json!({"op":"tts_barge_in"}));
                    } else {
                        recognizer.reset();
                        clip.clear();
                        continue;
                    }
                } else {
                    barge_frames = 0;
                }
                if level_at.elapsed()>=Duration::from_millis(30){
                    emit(json!({"op":"level","value":frame_rms}));level_at=Instant::now();
                }
                if send_audio{
                    ensure!(clip.len()<RATE as usize*30,"原声指令太长，未发送");
                    clip.extend_from_slice(&pcm);
                }
                let heard=recognizer.push(RATE,&pcm)?;
                if let Some(heard)=heard && !mode.has_changed().unwrap_or(true) && !mic.failed.load(Ordering::Acquire) {
                    if hold && heard.complete{finals.push(heard.text.clone())}
                    let audio=(send_audio && heard.complete&&!hold).then(||wav_clip(&clip,RATE)).transpose()?;
                    emit(json!({"op":if heard.complete&&!hold{"final"}else{"partial"},"text":heard.text,"audio":audio}));
                }
                if !hold && recognizer.at_boundary(){clip.clear()}
            }
        }
    }
}
