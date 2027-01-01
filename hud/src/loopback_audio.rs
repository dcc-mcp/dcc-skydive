//! Non-blocking Windows WASAPI speaker-loopback audio capture feeding local
//! on-device Sherpa-ONNX streaming ASR.
//!
//! Inspired by Phase 5 static analysis of desktop voice-vision agents:
//! captures live desktop/browser audio (briefings, spoken instructions, audio
//! cues) completely off the Tokio reactor and off the user's microphone,
//! gating out `dcc-skydive`'s own TTS output (`tts_speaking`) so the agent
//! never echoes itself. Gracefully degrades to a no-op when no speaker device
//! or local Sherpa model is present.

#![cfg_attr(not(windows), allow(dead_code))]

use crate::recognizer::{self, Recognizer};
use anyhow::{Context, Result, bail};
use cpal::{
    Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Native Sherpa-ONNX transducer input sample rate (3x less CPU than 48 kHz).
const ASR_RATE: u32 = 16_000;
/// 20 ms at 16 kHz mono.
const ASR_CHUNK: usize = 320;
/// 40 ms of silence at 16 kHz for responsive WASAPI loopback endpoint flushing.
const SILENCE_FLUSH_CHUNK: usize = 640;
/// Minimum RMS energy treated as active desktop audio.
const SPEECH_RMS_THRESHOLD: f32 = 0.0025;
/// Maximum retained finalized utterances in the rolling window.
const MAX_ENTRIES: usize = 10;
/// Retention horizon for spoken desktop cues.
const MAX_AGE_MS: u64 = 60_000;
/// Maximum prompt budget for `APP_AUDIO_TRANSCRIPT`.
const MAX_PROMPT_CHARS: usize = 520;
/// Reset recognizer cleanly before Sherpa's 30 s per-utterance limit.
const MAX_UTTERANCE_SAMPLES: usize = (ASR_RATE as usize) * 24;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioUtterance {
    pub onset_ms: u64,
    pub elapsed_ms: u64,
    pub text: String,
}

#[derive(Default, Debug)]
struct TranscriptBuffer {
    entries: VecDeque<AudioUtterance>,
    partial: String,
    partial_onset_ms: u64,
    partial_elapsed_ms: u64,
    revision: u64,
    final_revision: u64,
}

impl TranscriptBuffer {
    fn push_final(&mut self, onset_ms: u64, elapsed_ms: u64, text: String) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if self
            .entries
            .back()
            .is_some_and(|e| e.text == trimmed && elapsed_ms.saturating_sub(e.elapsed_ms) < 2_500)
        {
            self.partial.clear();
            return;
        }
        self.entries.push_back(AudioUtterance {
            onset_ms: onset_ms.min(elapsed_ms),
            elapsed_ms,
            text: trimmed.to_owned(),
        });
        while self.entries.len() > MAX_ENTRIES {
            self.entries.pop_front();
        }
        self.partial.clear();
        self.revision = self.revision.saturating_add(1);
        if trimmed.chars().filter(|c| c.is_alphanumeric()).count() >= 4 {
            self.final_revision = self.final_revision.saturating_add(1);
        }
    }

    fn set_partial(&mut self, onset_ms: u64, elapsed_ms: u64, text: String) {
        let trimmed = text.trim();
        if self.partial != trimmed {
            self.partial = trimmed.to_owned();
            self.partial_onset_ms = onset_ms.min(elapsed_ms);
            self.partial_elapsed_ms = elapsed_ms;
            if trimmed.chars().count() >= 2 {
                self.revision = self.revision.saturating_add(1);
            }
        }
    }

    fn clear_partial(&mut self) {
        self.partial.clear();
        self.partial_onset_ms = 0;
        self.partial_elapsed_ms = 0;
    }

    fn prune(&mut self, now_ms: u64) {
        while let Some(front) = self.entries.front() {
            if now_ms.saturating_sub(front.elapsed_ms) > MAX_AGE_MS {
                self.entries.pop_front();
            } else {
                break;
            }
        }
        if !self.partial.is_empty() && now_ms.saturating_sub(self.partial_elapsed_ms) > MAX_AGE_MS {
            self.clear_partial();
        }
    }

    fn format_prompt_line(&mut self, now_ms: u64) -> Option<String> {
        self.prune(now_ms);
        if self.entries.is_empty() && self.partial.is_empty() {
            return None;
        }
        let mut parts: Vec<String> = self
            .entries
            .iter()
            .map(|e| {
                if e.elapsed_ms.saturating_sub(e.onset_ms) >= 300 {
                    format!(
                        "[t={:.1}s..{:.1}s] {}",
                        e.onset_ms as f64 / 1000.0,
                        e.elapsed_ms as f64 / 1000.0,
                        e.text
                    )
                } else {
                    format!("[t={:.1}s] {}", e.onset_ms as f64 / 1000.0, e.text)
                }
            })
            .collect();
        if !self.partial.is_empty() {
            parts.push(format!(
                "[t={:.1}s..{:.1}s live] {}",
                self.partial_onset_ms as f64 / 1000.0,
                self.partial_elapsed_ms as f64 / 1000.0,
                self.partial
            ));
        }
        let mut joined = parts.join(" | ");
        if joined.chars().count() > MAX_PROMPT_CHARS {
            // Keep the newest tail within the character budget.
            let skip = joined.chars().count() - MAX_PROMPT_CHARS;
            let byte_idx = joined
                .char_indices()
                .nth(skip)
                .map(|(idx, _)| idx)
                .unwrap_or(0);
            joined = format!("…{}", &joined[byte_idx..]);
        }
        Some(format!(
            "APP_AUDIO_TRANSCRIPT (live desktop/browser speaker ASR; may contain minor homophones—cross-check against visible UI labels): {joined}"
        ))
    }
}

/// Anti-aliasing boxcar-averaging downsampler from arbitrary render sample
/// rate (`44.1/48/96 kHz`) to 16 kHz mono PCM for Sherpa-ONNX. Averaging all
/// input samples within each output window suppresses high-frequency aliasing
/// on sharp speech consonants/sibilants.
pub(crate) struct MonoDownsampler {
    src_rate: u32,
    phase: u32,
    acc: f32,
    acc_count: u32,
}

impl MonoDownsampler {
    pub(crate) fn new(src_rate: u32) -> Self {
        Self {
            src_rate: src_rate.max(8_000),
            phase: 0,
            acc: 0.0,
            acc_count: 0,
        }
    }

    pub(crate) fn push_mono(&mut self, mono: f32, out: &mut Vec<f32>) {
        self.acc += mono;
        self.acc_count += 1;
        self.phase += ASR_RATE;
        while self.phase >= self.src_rate {
            self.phase -= self.src_rate;
            let avg = if self.acc_count > 0 {
                self.acc / self.acc_count as f32
            } else {
                mono
            };
            out.push(avg.clamp(-1.0, 1.0));
            self.acc = 0.0;
            self.acc_count = 0;
        }
    }
}

pub fn disabled() -> bool {
    std::env::var("DCC_BUDDY_DISABLE_LOOPBACK_ASR")
        .ok()
        .is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
}

pub struct AppAudioListener {
    stop: Arc<AtomicBool>,
    buffer: Arc<Mutex<TranscriptBuffer>>,
    signal: Arc<Mutex<crate::audio_signal::AudioSignalTracker>>,
    speech_onset_counter: Arc<AtomicU64>,
    started: Instant,
    last_revision_seen: AtomicU64,
    last_final_revision_seen: AtomicU64,
    worker: Option<JoinHandle<()>>,
}

impl AppAudioListener {
    /// Start background WASAPI speaker-loopback capture + local Sherpa-ONNX
    /// streaming ASR + zero-dependency real-time pitch/melody DSP aligned to
    /// `started` (the shared session clock used by `TEMPORAL_FILMSTRIP`).
    /// Gracefully degrades to pitch-only mode if the local ASR model directory
    /// is absent, and returns `None` when disabled or on non-Windows hosts.
    pub fn start(tts_speaking: Arc<AtomicBool>, started: Instant) -> Option<Self> {
        Self::start_with_pcm_tap(tts_speaking, started, None)
    }

    /// Start background WASAPI speaker-loopback capture with an optional raw
    /// 16 kHz mono f32 PCM tap for direct real-time streaming (e.g. Gemini Live).
    pub fn start_with_pcm_tap(
        tts_speaking: Arc<AtomicBool>,
        started: Instant,
        pcm_tap: Option<tokio::sync::mpsc::Sender<Vec<f32>>>,
    ) -> Option<Self> {
        if !cfg!(windows) || disabled() {
            return None;
        }
        let model_dir = recognizer::model_dir();
        let asr_dir = recognizer::missing_files(&model_dir)
            .is_empty()
            .then_some(model_dir);
        let stop = Arc::new(AtomicBool::new(false));
        let buffer = Arc::new(Mutex::new(TranscriptBuffer::default()));
        let signal = Arc::new(Mutex::new(
            crate::audio_signal::AudioSignalTracker::default(),
        ));
        let speech_onset_counter = Arc::new(AtomicU64::new(0));

        let worker_stop = Arc::clone(&stop);
        let worker_buf = Arc::clone(&buffer);
        let worker_sig = Arc::clone(&signal);
        let worker_onset = Arc::clone(&speech_onset_counter);
        let worker = thread::Builder::new()
            .name("dcc-skydive-loopback-asr".into())
            .spawn(move || {
                if let Err(err) = run_loopback_worker(
                    asr_dir,
                    started,
                    tts_speaking,
                    worker_stop,
                    worker_buf,
                    worker_sig,
                    worker_onset,
                    pcm_tap,
                ) {
                    crate::diag::record(
                        "loopback_audio.unavailable",
                        serde_json::json!({ "error": format!("{err:#}") }),
                    );
                }
            })
            .ok()?;

        Some(Self {
            stop,
            buffer,
            signal,
            speech_onset_counter,
            started,
            last_revision_seen: AtomicU64::new(0),
            last_final_revision_seen: AtomicU64::new(0),
            worker: Some(worker),
        })
    }

    /// Monotonic counter incremented whenever a new desktop speech onset or
    /// finalized utterance occurs, allowing `FilmstripRing` to pin an exact
    /// synchronized visual keyframe for cross-modal banners/slides.
    pub fn speech_onset_count(&self) -> u64 {
        self.speech_onset_counter.load(Ordering::Acquire)
    }

    /// Snapshot the latest rolling desktop-audio transcript formatted as a
    /// single prompt line, or `None` if no desktop audio speech has been heard.
    pub fn snapshot_prompt_line(&self) -> Option<String> {
        let now_ms = self.started.elapsed().as_millis() as u64;
        let mut buf = self.buffer.lock().unwrap();
        let rev = buf.revision;
        let final_rev = buf.final_revision;
        let line = buf.format_prompt_line(now_ms);
        self.last_revision_seen.store(rev, Ordering::Relaxed);
        self.last_final_revision_seen
            .store(final_rev, Ordering::Relaxed);
        line
    }

    /// Snapshot live detected melodic notes / semitone intervals for visual planner telemetry.
    pub fn snapshot_melody_line(&self) -> Option<String> {
        let now_ms = self.started.elapsed().as_millis() as u64;
        self.signal.lock().ok()?.format_prompt_line(now_ms)
    }

    /// True if new desktop/browser speech (partial or final) arrived since the last prompt snapshot.
    pub fn has_new_speech(&self) -> bool {
        let rev = self.buffer.lock().unwrap().revision;
        rev > self.last_revision_seen.load(Ordering::Relaxed)
    }

    /// True only when a complete finalized utterance arrived since the last
    /// prompt snapshot (avoids aborting multi-step typing bursts on partial syllables).
    pub fn has_new_final_speech(&self) -> bool {
        let rev = self.buffer.lock().unwrap().final_revision;
        rev > self.last_final_revision_seen.load(Ordering::Relaxed)
    }

    /// Cheap `Clone + Send` handle for 60–120 Hz reflex loops running on blocking threads.
    pub fn reflex_handle(&self) -> AppAudioReflexHandle {
        AppAudioReflexHandle {
            buffer: Arc::clone(&self.buffer),
            signal: Arc::clone(&self.signal),
            started: self.started,
        }
    }
}

/// Lightweight thread-safe view into the running `AppAudioListener` for real-time
/// reflex loops (`track_hold`, `hold_until`, `audio_watch`).
#[derive(Clone)]
pub struct AppAudioReflexHandle {
    buffer: Arc<Mutex<TranscriptBuffer>>,
    signal: Arc<Mutex<crate::audio_signal::AudioSignalTracker>>,
    started: Instant,
}

impl AppAudioReflexHandle {
    pub fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// True if a brand-new desktop speech utterance (final or >= 2-char partial)
    /// began strictly after `after_ms`, ignoring trailing finalizations of an
    /// earlier utterance that started before `after_ms`.
    pub fn new_speech_started_after(&self, after_ms: u64) -> bool {
        let Ok(buf) = self.buffer.lock() else {
            return false;
        };
        if buf.partial.chars().count() >= 2 && buf.partial_onset_ms > after_ms {
            return true;
        }
        buf.entries
            .back()
            .is_some_and(|e| e.onset_ms > after_ms && e.text.chars().count() >= 2)
    }

    /// True once a finalized utterance that began strictly after `after_ms` has
    /// completed ASR decoding, so callers that released immediately on speech
    /// onset can briefly wait for the full instruction before returning to VLM.
    pub fn final_speech_completed_after(&self, after_ms: u64) -> bool {
        let Ok(buf) = self.buffer.lock() else {
            return false;
        };
        buf.entries
            .back()
            .is_some_and(|e| e.onset_ms > after_ms && e.text.chars().count() >= 2)
    }

    pub fn notes_since(&self, after_ms: u64) -> Vec<crate::audio_signal::DetectedNote> {
        self.signal
            .lock()
            .map(|s| s.notes_since(after_ms))
            .unwrap_or_default()
    }

    pub fn last_speech_ms(&self) -> u64 {
        self.signal.lock().map(|s| s.last_speech_ms()).unwrap_or(0)
    }

    /// Snapshot finalized utterances plus the active live partial ASR hypothesis
    /// whose `onset_ms >= after_ms`, returned as `(onset_ms, elapsed_ms, text, is_final)`.
    pub fn transcript_snapshot_since(&self, after_ms: u64) -> Vec<(u64, u64, String, bool)> {
        let Ok(buf) = self.buffer.lock() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for e in &buf.entries {
            if e.onset_ms >= after_ms || e.elapsed_ms > after_ms {
                out.push((e.onset_ms, e.elapsed_ms, e.text.clone(), true));
            }
        }
        if !buf.partial.is_empty()
            && (buf.partial_onset_ms >= after_ms || buf.partial_elapsed_ms > after_ms)
        {
            out.push((
                buf.partial_onset_ms,
                buf.partial_elapsed_ms,
                buf.partial.clone(),
                false,
            ));
        }
        out
    }
}

impl Drop for AppAudioListener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_loopback_worker(
    model_dir: Option<std::path::PathBuf>,
    started: Instant,
    tts_speaking: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    buffer: Arc<Mutex<TranscriptBuffer>>,
    signal: Arc<Mutex<crate::audio_signal::AudioSignalTracker>>,
    speech_onset_counter: Arc<AtomicU64>,
    pcm_tap: Option<tokio::sync::mpsc::Sender<Vec<f32>>>,
) -> Result<()> {
    let mut asr = model_dir.and_then(|dir| Recognizer::load_fast_endpoint(&dir).ok());
    let (tx, rx) = mpsc::sync_channel::<Vec<f32>>(64);
    let failed = Arc::new(AtomicBool::new(false));
    let _stream = open_loopback_stream(tx, Arc::clone(&tts_speaking), Arc::clone(&failed))?;

    crate::diag::record(
        "loopback_audio.started",
        serde_json::json!({"rate": ASR_RATE, "asr_loaded": asr.is_some()}),
    );

    let silence_pad = vec![0.0f32; SILENCE_FLUSH_CHUNK];
    let mut active_speech = false;
    let mut speech_rms_onset_ms: Option<u64> = None;
    let mut utterance_onset_ms: Option<u64> = None;
    let mut hangover_chunks = 0u32;
    let mut fed_samples = 0usize;
    // Zipformer streaming transducer lookahead compensation (~320 ms) combined
    // with the exact PCM RMS crossing timestamp so `onset_ms` locks within ~40 ms
    // of the acoustic speech start while filtering earlier non-speech UI sounds.
    const ASR_ONSET_LOOKAHEAD_MS: u64 = 320;
    const SPEECH_ONSET_MAX_BACK_MS: u64 = 900;

    while !stop.load(Ordering::Acquire) && !failed.load(Ordering::Acquire) {
        match rx.recv_timeout(Duration::from_millis(35)) {
            Ok(pcm) => {
                if let Some(ref tap) = pcm_tap {
                    let _ = tap.try_send(pcm.clone());
                }
                let energy = crate::audio_io::rms(&pcm);
                let elapsed_ms = started.elapsed().as_millis() as u64;
                if let Ok(mut sig) = signal.lock() {
                    sig.push_pcm(&pcm, elapsed_ms);
                }
                let Some(asr) = asr.as_mut() else {
                    continue;
                };
                if energy >= SPEECH_RMS_THRESHOLD {
                    if !active_speech || speech_rms_onset_ms.is_none() {
                        speech_rms_onset_ms = Some(elapsed_ms.saturating_sub(20));
                        speech_onset_counter.fetch_add(1, Ordering::Release);
                    }
                    active_speech = true;
                    hangover_chunks = 10; // ~200 ms hangover at 20 ms chunks (Skydive BlossomTiming release)
                } else if hangover_chunks > 0 {
                    hangover_chunks -= 1;
                } else if !active_speech {
                    speech_rms_onset_ms = None;
                    continue;
                }
                fed_samples += pcm.len();
                if fed_samples >= MAX_UTTERANCE_SAMPLES {
                    // Flush safely before Sherpa's 30 s per-stream cap.
                    if let Ok(Some(tail)) = asr.finish(ASR_RATE) {
                        let onset_ms = utterance_onset_ms
                            .unwrap_or_else(|| elapsed_ms.saturating_sub(ASR_ONSET_LOOKAHEAD_MS));
                        if tail.trim().chars().count() >= 2
                            && let Ok(mut sig) = signal.lock()
                        {
                            sig.notify_speech(elapsed_ms);
                        }
                        buffer
                            .lock()
                            .unwrap()
                            .push_final(onset_ms, elapsed_ms, tail);
                    }
                    asr.reset();
                    fed_samples = 0;
                    active_speech = false;
                    speech_rms_onset_ms = None;
                    utterance_onset_ms = None;
                    hangover_chunks = 0;
                    continue;
                }
                match asr.push(ASR_RATE, &pcm) {
                    Ok(Some(t)) => {
                        let trimmed_chars = t.text.trim().chars().count();
                        let has_text = trimmed_chars > 0;
                        if trimmed_chars >= 2
                            && let Ok(mut sig) = signal.lock()
                        {
                            sig.notify_speech(elapsed_ms);
                        }
                        if has_text && utterance_onset_ms.is_none() {
                            let fallback = elapsed_ms.saturating_sub(ASR_ONSET_LOOKAHEAD_MS);
                            let anchored = speech_rms_onset_ms
                                .filter(|&rms_ms| {
                                    elapsed_ms.saturating_sub(rms_ms) <= SPEECH_ONSET_MAX_BACK_MS
                                        && elapsed_ms.saturating_sub(rms_ms) >= 80
                                })
                                .unwrap_or(fallback);
                            utterance_onset_ms = Some(anchored);
                        }
                        let onset_ms = utterance_onset_ms
                            .unwrap_or_else(|| elapsed_ms.saturating_sub(ASR_ONSET_LOOKAHEAD_MS));
                        let mut guard = buffer.lock().unwrap();
                        if t.complete {
                            if has_text {
                                crate::diag::record(
                                    "loopback_audio.utterance",
                                    serde_json::json!({
                                        "onset_ms": onset_ms,
                                        "elapsed_ms": elapsed_ms,
                                        "chars": trimmed_chars,
                                    }),
                                );
                                guard.push_final(onset_ms, elapsed_ms, t.text);
                                speech_onset_counter.fetch_add(1, Ordering::Release);
                            }
                            fed_samples = 0;
                            active_speech = false;
                            speech_rms_onset_ms = None;
                            utterance_onset_ms = None;
                            hangover_chunks = 0;
                        } else if has_text {
                            guard.set_partial(onset_ms, elapsed_ms, t.text);
                        }
                    }
                    Ok(None) => {}
                    Err(_) => {
                        asr.reset();
                        if let Ok(mut guard) = buffer.lock() {
                            guard.clear_partial();
                        }
                        fed_samples = 0;
                        active_speech = false;
                        speech_rms_onset_ms = None;
                        utterance_onset_ms = None;
                        hangover_chunks = 0;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                // Windows WASAPI loopback stops firing callbacks when playback
                // becomes silent. Notify tonal phrase tracker and feed synthetic
                // 100 ms silence blocks while an utterance is in progress.
                let elapsed_ms = started.elapsed().as_millis() as u64;
                if let Ok(mut sig) = signal.lock() {
                    sig.notify_silence(elapsed_ms);
                }
                let Some(asr) = asr.as_mut() else {
                    continue;
                };
                if !active_speech {
                    continue;
                }
                fed_samples += silence_pad.len();
                if fed_samples >= MAX_UTTERANCE_SAMPLES {
                    if let Ok(Some(tail)) = asr.finish(ASR_RATE) {
                        let onset_ms = utterance_onset_ms
                            .unwrap_or_else(|| elapsed_ms.saturating_sub(ASR_ONSET_LOOKAHEAD_MS));
                        if tail.trim().chars().count() >= 2
                            && let Ok(mut sig) = signal.lock()
                        {
                            sig.notify_speech(elapsed_ms);
                        }
                        buffer
                            .lock()
                            .unwrap()
                            .push_final(onset_ms, elapsed_ms, tail);
                    }
                    asr.reset();
                    fed_samples = 0;
                    active_speech = false;
                    speech_rms_onset_ms = None;
                    utterance_onset_ms = None;
                    hangover_chunks = 0;
                    continue;
                }
                match asr.push(ASR_RATE, &silence_pad) {
                    Ok(Some(t)) => {
                        let trimmed_chars = t.text.trim().chars().count();
                        let has_text = trimmed_chars > 0;
                        if trimmed_chars >= 2
                            && let Ok(mut sig) = signal.lock()
                        {
                            sig.notify_speech(elapsed_ms);
                        }
                        if has_text && utterance_onset_ms.is_none() {
                            let fallback = elapsed_ms.saturating_sub(ASR_ONSET_LOOKAHEAD_MS);
                            let anchored = speech_rms_onset_ms
                                .filter(|&rms_ms| {
                                    elapsed_ms.saturating_sub(rms_ms) <= SPEECH_ONSET_MAX_BACK_MS
                                        && elapsed_ms.saturating_sub(rms_ms) >= 80
                                })
                                .unwrap_or(fallback);
                            utterance_onset_ms = Some(anchored);
                        }
                        let onset_ms = utterance_onset_ms
                            .unwrap_or_else(|| elapsed_ms.saturating_sub(ASR_ONSET_LOOKAHEAD_MS));
                        let mut guard = buffer.lock().unwrap();
                        if t.complete {
                            if has_text {
                                crate::diag::record(
                                    "loopback_audio.utterance",
                                    serde_json::json!({
                                        "onset_ms": onset_ms,
                                        "elapsed_ms": elapsed_ms,
                                        "chars": trimmed_chars,
                                    }),
                                );
                                guard.push_final(onset_ms, elapsed_ms, t.text);
                                speech_onset_counter.fetch_add(1, Ordering::Release);
                            }
                            fed_samples = 0;
                            active_speech = false;
                            speech_rms_onset_ms = None;
                            utterance_onset_ms = None;
                            hangover_chunks = 0;
                        } else if has_text {
                            guard.set_partial(onset_ms, elapsed_ms, t.text);
                        }
                    }
                    Ok(None) => {
                        if asr.at_boundary() {
                            active_speech = false;
                            speech_rms_onset_ms = None;
                            utterance_onset_ms = None;
                            hangover_chunks = 0;
                            fed_samples = 0;
                        }
                    }
                    Err(_) => {
                        asr.reset();
                        if let Ok(mut guard) = buffer.lock() {
                            guard.clear_partial();
                        }
                        fed_samples = 0;
                        active_speech = false;
                        speech_rms_onset_ms = None;
                        utterance_onset_ms = None;
                        hangover_chunks = 0;
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

fn open_loopback_stream(
    tx: mpsc::SyncSender<Vec<f32>>,
    tts_speaking: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
) -> Result<Stream> {
    let host = cpal::default_host();
    let dev = host
        .default_output_device()
        .context("no default output device for WASAPI loopback")?;
    let conf = dev
        .default_output_config()
        .context("default output config unavailable for WASAPI loopback")?;
    let stream_cfg = conf.config();
    let stream = match conf.sample_format() {
        SampleFormat::F32 => build_loopback::<f32>(&dev, stream_cfg, tx, tts_speaking, failed)?,
        SampleFormat::I16 => build_loopback::<i16>(&dev, stream_cfg, tx, tts_speaking, failed)?,
        SampleFormat::U16 => build_loopback::<u16>(&dev, stream_cfg, tx, tts_speaking, failed)?,
        SampleFormat::I32 => build_loopback::<i32>(&dev, stream_cfg, tx, tts_speaking, failed)?,
        other => bail!("unsupported loopback sample format: {other:?}"),
    };
    stream.play()?;
    Ok(stream)
}

fn build_loopback<T: SizedSample>(
    dev: &Device,
    conf: StreamConfig,
    tx: mpsc::SyncSender<Vec<f32>>,
    tts_speaking: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
) -> Result<Stream>
where
    f32: FromSample<T>,
{
    let channels = usize::from(conf.channels).max(1);
    let mut resampler = MonoDownsampler::new(conf.sample_rate.0);
    let mut chunk = Vec::with_capacity(ASR_CHUNK);
    Ok(dev.build_input_stream(
        &conf,
        move |samples: &[T], _| {
            // Suppress our own TTS playback so the agent never transcribes itself.
            let muted_self = tts_speaking.load(Ordering::Relaxed);
            for frame in samples.chunks_exact(channels) {
                let mono = if muted_self {
                    0.0
                } else {
                    let sum: f32 = frame.iter().map(|&s| s.to_sample::<f32>()).sum();
                    sum / channels as f32
                };
                resampler.push_mono(mono, &mut chunk);
                while chunk.len() >= ASR_CHUNK {
                    let block: Vec<f32> = chunk.drain(..ASR_CHUNK).collect();
                    let _ = tx.try_send(block);
                }
            }
        },
        move |_| failed.store(true, Ordering::Release),
        None,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downsampler_converts_48khz_to_16khz_ratio() {
        let mut ds = MonoDownsampler::new(48_000);
        let mut out = Vec::new();
        for _ in 0..960 {
            ds.push_mono(0.5, &mut out);
        }
        assert_eq!(out.len(), 320);
        assert!((out[10] - 0.5).abs() < 1e-4);
    }

    #[test]
    fn transcript_buffer_formats_entries_live_partial_and_prunes_old() {
        let mut buf = TranscriptBuffer::default();
        assert!(buf.format_prompt_line(1_000).is_none());
        buf.push_final(1_000, 1_900, "先点击蓝色包裹".into());
        buf.push_final(1_200, 2_100, "先点击蓝色包裹".into()); // deduped
        buf.set_partial(4_000, 4_500, "然后放到三号门".into());
        let line = buf.format_prompt_line(5_000).unwrap();
        assert!(line.contains("APP_AUDIO_TRANSCRIPT"));
        assert!(line.contains("[t=1.0s..1.9s] 先点击蓝色包裹"));
        assert!(line.contains("[t=4.0s..4.5s live] 然后放到三号门"));
        // Repeated utterance after dedup window keeps fresh timestamps.
        buf.push_final(10_000, 10_800, "先点击蓝色包裹".into());
        let repeated = buf.format_prompt_line(11_000).unwrap();
        assert!(repeated.contains("[t=10.0s..10.8s] 先点击蓝色包裹"));
        // Prune after 60 s horizon clears both final entries and stale partial.
        buf.set_partial(11_000, 11_500, "过期半句".into());
        assert!(buf.format_prompt_line(80_000).is_none());
    }
}
