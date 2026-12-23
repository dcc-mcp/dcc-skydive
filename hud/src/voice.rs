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
    Hangup,
    Stop,
}
pub enum Source {
    Local(String),
    File(PathBuf),
    Live(Conversation, Option<u32>, String),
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
    ) -> Self {
        let (tx, rx) = watch::channel(Mode::Listen);
        // Keep CPAL streams and the Opus codec on their owning thread.
        let handle = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            handle.block_on(async move {
                let res = match source {
                    Source::Local(device) => local(device, rx, &emit).await,
                    Source::File(path) => file(path, rx, &emit).await,
                    Source::Live(c, pid, device) => c.live(pid, device, rx, &emit, output).await,
                    Source::Text(c, pid, text) => c.text(pid, text, rx, &emit).await,
                };
                emit(json!({"op":"ended","error":res.err().map(|e|e.to_string())}));
            })
        });
        Self(tx)
    }
}
async fn file(path: PathBuf, watch: watch::Receiver<Mode>, emit: &Emit) -> Result<()> {
    let mut decoder = Decoder(prepare().await?);
    ensure!(
        std::fs::metadata(&path)?.len() <= 4 * 1024 * 1024,
        "录音过大，请使用 30 秒以内的短指令"
    );
    let results = decoder.recognizer().transcribe(&path)?;
    ensure!(results.len() == 1, "请提供仅含一条清晰指令的音频");
    if !watch.has_changed().unwrap_or(true) {
        emit(json!({"op":"final","text":results[0],"file":true}));
    }
    Ok(())
}
async fn local(device: String, mut mode: watch::Receiver<Mode>, emit: &Emit) -> Result<()> {
    let mut decoder = Decoder(prepare().await?);
    let recognizer = decoder.recognizer();
    if mode.has_changed().unwrap_or(true) {
        return Ok(());
    }
    let mut mic = Capture::open(&device)?;
    let mut first = true;
    let mut level_at = Instant::now();
    loop {
        tokio::select! {
            biased;
            _=mode.changed()=>return Ok(()),
            data=tokio::time::timeout(Duration::from_secs(3),mic.frames.recv())=>{
                let pcm=data.context("麦克风没有音频，请检查设备权限")?.context("麦克风已断开")?;
                ensure!(!mic.failed.load(Ordering::Acquire),"音频已中断，未提交未完成的语音");
                if first{
                    emit(json!({"op":"listening","rtc":false}));
                    first=false;
                }
                if level_at.elapsed()>=Duration::from_millis(55){
                    emit(json!({"op":"level","value":rms(&pcm)}));level_at=Instant::now();
                }
                let heard=recognizer.push(RATE,&pcm)?;
                if let Some(heard)=heard && !mode.has_changed().unwrap_or(true) && !mic.failed.load(Ordering::Acquire) {
                    emit(json!({"op":if heard.complete{"final"}else{"partial"},"text":heard.text}));
                }
            }
        }
    }
}
