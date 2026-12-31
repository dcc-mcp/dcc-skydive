//! Owned device lifetimes. The capture callback never waits for ASR, the network or the UI.
use crate::webrtc_peer::{FRAME, RATE};
use anyhow::{Context, Result, bail};
use cpal::{
    Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use serde::Serialize;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering},
};
use tokio::sync::mpsc;

pub type Frame = Vec<f32>;

#[derive(Clone, Debug, Serialize)]
pub struct InputDeviceInfo {
    pub name: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_format: String,
    pub is_default: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownmixMode {
    Mono,
    StereoAverage,
    LeftOnly,
    RightOnly,
    PhaseGuard,
}

impl DownmixMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::StereoAverage,
            2 => Self::LeftOnly,
            3 => Self::RightOnly,
            4 => Self::PhaseGuard,
            _ => Self::Mono,
        }
    }
    pub fn as_u8(self) -> u8 {
        match self {
            Self::Mono => 0,
            Self::StereoAverage => 1,
            Self::LeftOnly => 2,
            Self::RightOnly => 3,
            Self::PhaseGuard => 4,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mono => "mono",
            Self::StereoAverage => "stereo_avg",
            Self::LeftOnly => "left_only",
            Self::RightOnly => "right_only",
            Self::PhaseGuard => "phase_guard",
        }
    }
}

/// Real-time front-end conditioner for microphone audio:
/// 1. Smart stereo-to-mono downmix that protects against dead-channel USB mics
///    (common on 2ch WASAPI interfaces) and phase-inverted stereo pairs.
/// 2. 1st-order DC-blocking / ~80 Hz high-pass filter to strip DC offset and
///    low-frequency desk/AC hum before WebRTC Opus encoding or local ASR.
pub(crate) struct Conditioner {
    channels: usize,
    left_env: f32,
    right_env: f32,
    sum_env: f32,
    abs_env: f32,
    hp_prev_in: f32,
    hp_prev_out: f32,
    mode: DownmixMode,
    voice: personal_agent_core::voice::VoiceAudioConditioner,
}

impl Conditioner {
    // 1st-order high-pass coefficient for ~80 Hz at 48 kHz:
    // alpha = 1 / (1 + 2*pi*80/48000) ≈ 0.9896
    const HP_ALPHA: f32 = 0.9896;

    pub fn new(channels: usize) -> Self {
        Self {
            channels: channels.max(1),
            left_env: 0.0,
            right_env: 0.0,
            sum_env: 0.0,
            abs_env: 0.0,
            hp_prev_in: 0.0,
            hp_prev_out: 0.0,
            mode: if channels <= 1 {
                DownmixMode::Mono
            } else {
                DownmixMode::StereoAverage
            },
            voice: personal_agent_core::voice::VoiceAudioConditioner::default(),
        }
    }

    pub fn mode(&self) -> DownmixMode {
        self.mode
    }

    pub fn downmix(&mut self, frame: &[f32]) -> f32 {
        if self.channels == 1 || frame.len() == 1 {
            self.mode = DownmixMode::Mono;
            return frame.first().copied().unwrap_or(0.0);
        }
        if self.channels == 2 && frame.len() >= 2 {
            let l = frame[0];
            let r = frame[1];
            const DECAY: f32 = 0.995;
            self.left_env = self.left_env * DECAY + l.abs() * (1.0 - DECAY);
            self.right_env = self.right_env * DECAY + r.abs() * (1.0 - DECAY);
            self.sum_env = self.sum_env * DECAY + (l + r).abs() * (1.0 - DECAY);
            self.abs_env = self.abs_env * DECAY + (l.abs() + r.abs()) * (1.0 - DECAY);

            // Detect one-channel USB mic routed to stereo (e.g. L active, R dead).
            if self.left_env > 0.002 && self.right_env < self.left_env * 0.05 {
                self.mode = DownmixMode::LeftOnly;
                return l;
            }
            if self.right_env > 0.002 && self.left_env < self.right_env * 0.05 {
                self.mode = DownmixMode::RightOnly;
                return r;
            }
            // Detect inverted-phase stereo where (L + R) cancels the voice.
            if self.abs_env > 0.004 && self.sum_env < self.abs_env * 0.15 {
                self.mode = DownmixMode::PhaseGuard;
                return l;
            }
            self.mode = DownmixMode::StereoAverage;
            return 0.5 * (l + r);
        }
        self.mode = DownmixMode::StereoAverage;
        frame.iter().copied().sum::<f32>() / frame.len().max(1) as f32
    }

    pub fn highpass(&mut self, sample: f32) -> f32 {
        let out = Self::HP_ALPHA * (self.hp_prev_out + sample - self.hp_prev_in);
        self.hp_prev_in = sample;
        self.hp_prev_out = if out.is_finite() { out } else { 0.0 };
        self.hp_prev_out.clamp(-1.0, 1.0)
    }

    /// Apply gentle speech-band AGC + silence noise gate to one 20 ms frame via
    /// the shared `personal-agent-core::voice::VoiceAudioConditioner`.
    pub fn condition_speech_frame(&mut self, block: &mut [f32]) {
        self.voice.condition_frame(block);
    }
}

pub struct Capture {
    _device: Stream,
    pub frames: mpsc::Receiver<Frame>,
    pub failed: Arc<AtomicBool>,
    pub info: InputDeviceInfo,
    downmix: Arc<AtomicU8>,
}
impl Capture {
    pub fn downmix_mode(&self) -> DownmixMode {
        DownmixMode::from_u8(self.downmix.load(Ordering::Relaxed))
    }
}
pub fn disabled() -> bool {
    std::env::var("DCC_BUDDY_DISABLE_MICROPHONE").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}
pub fn input_details() -> Vec<InputDeviceInfo> {
    if disabled() {
        return vec![];
    }
    let host = cpal::default_host();
    let default_name = host.default_input_device().and_then(|d| d.name().ok());
    let Ok(devices) = host.input_devices() else {
        return vec![];
    };
    devices
        .filter_map(|dev| {
            let name = dev.name().ok()?;
            let conf = dev.default_input_config().ok()?;
            Some(InputDeviceInfo {
                is_default: default_name.as_deref() == Some(name.as_str()),
                name,
                sample_rate: conf.sample_rate().0,
                channels: conf.channels(),
                sample_format: format!("{:?}", conf.sample_format()),
            })
        })
        .collect()
}
pub fn rms(pcm: &[f32]) -> f32 {
    (pcm.iter().map(|v| v * v).sum::<f32>() / pcm.len().max(1) as f32)
        .sqrt()
        .clamp(0., 1.)
}
impl Capture {
    pub fn finish(self) -> Result<mpsc::Receiver<Frame>> {
        // Stop the device callback first. Closing its channel while it was
        // producing the final block used to look like an overflow on release.
        drop(self._device);
        if self.failed.load(Ordering::Acquire) {
            bail!("{}", tr!("voice.audio.interrupted"))
        }
        Ok(self.frames)
    }
    pub fn open(name: &str) -> Result<Self> {
        if disabled() {
            bail!("{}", tr!("voice.audio.mic_disabled"))
        }
        let host = cpal::default_host();
        let dev = if name.is_empty() {
            host.default_input_device()
        } else {
            host.input_devices()?
                .find(|d| d.name().is_ok_and(|n| n == name))
        }
        .context(tr!("voice.audio.mic_unavailable"))?;
        let resolved_name = dev.name().unwrap_or_else(|_| name.to_owned());
        let conf = dev.default_input_config()?;
        let info = InputDeviceInfo {
            name: resolved_name,
            sample_rate: conf.sample_rate().0,
            channels: conf.channels(),
            sample_format: format!("{:?}", conf.sample_format()),
            is_default: name.is_empty(),
        };
        let (tx, frames) = mpsc::channel(20);
        let failed = Arc::new(AtomicBool::new(false));
        let downmix = Arc::new(AtomicU8::new(if info.channels <= 1 {
            DownmixMode::Mono.as_u8()
        } else {
            DownmixMode::StereoAverage.as_u8()
        }));
        #[cfg(windows)]
        let stream_config = {
            let mut cfg = conf.config();
            // WASAPI shared-mode default buffer_duration=0 allocates a minimal
            // 10-20 ms ring buffer, which overflows under bursty RDP "Remote Audio"
            // redirection. Request a 100 ms capture ring buffer (small bursts,
            // zero RDP overflow) and fall back to Default if the driver rejects Fixed.
            cfg.buffer_size =
                cpal::BufferSize::Fixed((cfg.sample_rate.0 / 10).max(FRAME as u32 * 4));
            cfg
        };
        #[cfg(not(windows))]
        let stream_config = conf.config();
        let build = |cfg: StreamConfig| match conf.sample_format() {
            SampleFormat::F32 => {
                record::<f32>(&dev, cfg, tx.clone(), failed.clone(), downmix.clone())
            }
            SampleFormat::I16 => {
                record::<i16>(&dev, cfg, tx.clone(), failed.clone(), downmix.clone())
            }
            SampleFormat::U16 => {
                record::<u16>(&dev, cfg, tx.clone(), failed.clone(), downmix.clone())
            }
            SampleFormat::I32 => {
                record::<i32>(&dev, cfg, tx.clone(), failed.clone(), downmix.clone())
            }
            _ => bail!("{}", tr!("voice.audio.mic_format_unsupported")),
        };
        let stream = match build(stream_config) {
            Ok(s) => s,
            Err(_) => build(conf.config())?,
        };
        stream.play()?;
        crate::diag::record("audio.open", serde_json::json!(&info));
        Ok(Self {
            _device: stream,
            frames,
            failed,
            info,
            downmix,
        })
    }
}

fn record<T: SizedSample>(
    dev: &Device,
    conf: StreamConfig,
    tx: mpsc::Sender<Frame>,
    failed: Arc<AtomicBool>,
    downmix: Arc<AtomicU8>,
) -> Result<Stream>
where
    f32: FromSample<T>,
{
    let channels = usize::from(conf.channels);
    let rate = conf.sample_rate.0;
    let mut chunk = Vec::with_capacity(FRAME);
    let mut scratch = vec![0f32; channels.max(1)];
    let mut conditioner = Conditioner::new(channels);
    let mut phase = 0;
    let mut last = 0f32;
    let overflow = failed.clone();
    Ok(dev.build_input_stream(
        &conf,
        move |samples: &[T], _| {
            for frame in samples.chunks_exact(channels) {
                for (slot, &sample) in scratch.iter_mut().zip(frame.iter()) {
                    *slot = sample.to_sample::<f32>();
                }
                let mono = conditioner.downmix(&scratch);
                phase += RATE;
                while phase >= rate {
                    phase -= rate;
                    let resampled = mono + (last - mono) * (phase as f32 / RATE as f32);
                    chunk.push(conditioner.highpass(resampled));
                    if chunk.len() == FRAME {
                        downmix.store(conditioner.mode().as_u8(), Ordering::Relaxed);
                        let mut block = std::mem::replace(&mut chunk, Vec::with_capacity(FRAME));
                        conditioner.condition_speech_frame(&mut block);
                        // A gap might change the meaning of a command. Discard the whole turn.
                        match tx.try_send(block) {
                            Ok(()) => (),
                            Err(mpsc::error::TrySendError::Closed(_)) => return,
                            Err(mpsc::error::TrySendError::Full(_)) => {
                                overflow.store(true, Ordering::Release);
                                return;
                            }
                        }
                    }
                }
                last = mono;
            }
        },
        move |_| failed.store(true, Ordering::Release),
        None,
    )?)
}

/// The producer runs in the audio device callback. Only the post-mute RMS
/// reaches the UI. Enqueuing a network frame is not evidence of playback.
#[derive(Default, Clone)]
pub struct OutputMeter(Arc<AtomicU32>);
impl OutputMeter {
    fn submit(&self, sum: f32, n: usize) {
        let level = (sum / n.max(1) as f32).sqrt().clamp(0., 1.);
        if level.is_finite() {
            self.0.fetch_max(level.to_bits(), Ordering::Relaxed);
        }
    }
    pub fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0, Ordering::Relaxed))
    }
}

pub struct Speaker {
    _device: Stream,
    pub queue: mpsc::Sender<Frame>,
    pub failed: Arc<AtomicBool>,
    pub meter: OutputMeter,
}
impl Speaker {
    pub fn open(muted: Arc<AtomicBool>) -> Result<Self> {
        let dev = cpal::default_host()
            .default_output_device()
            .context(tr!("voice.audio.no_speaker"))?;
        let conf = dev.default_output_config()?;
        let (queue, rx) = mpsc::channel(6);
        let failed = Arc::new(AtomicBool::new(false));
        let meter = OutputMeter::default();
        let output = Output {
            rx,
            failed: failed.clone(),
            meter: meter.clone(),
            muted,
        };
        let stream = match conf.sample_format() {
            SampleFormat::F32 => play::<f32>(&dev, conf.config(), output),
            SampleFormat::I16 => play::<i16>(&dev, conf.config(), output),
            SampleFormat::U16 => play::<u16>(&dev, conf.config(), output),
            SampleFormat::I32 => play::<i32>(&dev, conf.config(), output),
            _ => bail!("{}", tr!("voice.audio.speaker_format_unsupported")),
        }?;
        stream.play()?;
        Ok(Self {
            _device: stream,
            queue,
            failed,
            meter,
        })
    }
}

struct Output {
    rx: mpsc::Receiver<Frame>,
    failed: Arc<AtomicBool>,
    meter: OutputMeter,
    muted: Arc<AtomicBool>,
}

fn play<T: SizedSample + FromSample<f32>>(
    dev: &Device,
    conf: StreamConfig,
    output: Output,
) -> Result<Stream> {
    let Output {
        mut rx,
        failed,
        meter,
        muted,
    } = output;
    let channels = usize::from(conf.channels);
    let ratio = RATE as f64 / conf.sample_rate.0 as f64;
    let mut chunk = Vec::<f32>::new();
    let mut pos = 0f64;
    Ok(dev.build_output_stream(
        &conf,
        move |data: &mut [T], _| {
            let silent = muted.load(Ordering::Acquire);
            let mut sum = 0.;
            for out in data.chunks_exact_mut(channels) {
                if pos as usize >= chunk.len() {
                    pos -= chunk.len() as f64;
                    chunk = rx.try_recv().unwrap_or_default();
                }
                let v = if silent {
                    0.
                } else {
                    chunk
                        .get(pos as usize)
                        .copied()
                        .unwrap_or_default()
                        .clamp(-1., 1.)
                };
                out.fill(T::from_sample(v));
                sum += v * v;
                if !chunk.is_empty() {
                    pos += ratio
                }
            }
            meter.submit(sum, data.len() / channels);
        },
        move |_| failed.store(true, Ordering::Release),
        None,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_silent_period_cannot_replay_the_previous_peak() {
        let meter = OutputMeter::default();
        meter.submit(1., 4);
        meter.submit(0.04, 4);
        assert_eq!(meter.take(), 0.5);
        assert_eq!(meter.take(), 0.);
        meter.submit(0., 16);
        assert_eq!(meter.take(), 0.);
    }

    #[test]
    fn conditioner_recovers_dead_channel_and_phase_inverted_stereo_mics() {
        // One-channel USB mic routed to stereo (left active, right dead)
        let mut one_ch = Conditioner::new(2);
        let mut last_out = 0.0;
        for i in 0..1000 {
            let sig = ((i as f32) * 0.05).sin() * 0.4;
            last_out = one_ch.downmix(&[sig, 0.0]);
        }
        assert_eq!(one_ch.mode(), DownmixMode::LeftOnly);
        let probe = 0.35;
        assert!((one_ch.downmix(&[probe, 0.0]) - probe).abs() < 1e-6);
        let _ = last_out;

        // Inverted-phase stereo mic (L = +s, R = -s) must NOT cancel voice to 0
        let mut inverted = Conditioner::new(2);
        let mut energy = 0.0;
        for i in 0..1000 {
            let sig = ((i as f32) * 0.05).sin() * 0.4;
            let y = inverted.downmix(&[sig, -sig]);
            if i >= 500 {
                energy += y * y;
            }
        }
        assert_eq!(inverted.mode(), DownmixMode::PhaseGuard);
        assert!(energy / 500.0 > 0.05, "phase-inverted voice was cancelled");
    }

    #[test]
    fn conditioner_highpass_removes_dc_offset_while_preserving_speech_band() {
        let mut hp = Conditioner::new(1);
        // Pure DC offset settles toward 0
        let mut dc_out = 1.0;
        for _ in 0..2000 {
            dc_out = hp.highpass(0.5);
        }
        assert!(dc_out.abs() < 0.01, "DC offset leaked: {dc_out}");

        // 500 Hz speech-band tone passes cleanly with >85% amplitude
        let mut hp_voice = Conditioner::new(1);
        let mut peak = 0.0f32;
        for i in 0..2400 {
            let s = (2.0 * std::f32::consts::PI * 500.0 * (i as f32) / RATE as f32).sin() * 0.5;
            let y = hp_voice.highpass(s);
            if i > 1200 {
                peak = peak.max(y.abs());
            }
        }
        assert!(peak > 0.42, "speech tone over-attenuated: {peak}");
    }

    #[test]
    fn conditioner_noise_gate_silences_hum_and_agc_boosts_quiet_speech() {
        let mut cond = Conditioner::new(1);
        let mut noise = vec![0.0008_f32; FRAME];
        cond.condition_speech_frame(&mut noise);
        assert!(rms(&noise) < 1e-6, "low-level hum must be gated to silence");

        // Quiet RDP speech (~0.008 RMS) should be smoothly boosted without clipping
        let mut boosted_rms = 0.0f32;
        for _ in 0..16 {
            let mut quiet: Vec<f32> = (0..FRAME)
                .map(|i| (i as f32 * 0.08).sin() * 0.011)
                .collect();
            cond.condition_speech_frame(&mut quiet);
            boosted_rms = rms(&quiet);
            assert!(quiet.iter().all(|&s| s.abs() <= 1.0));
        }
        assert!(
            boosted_rms > 0.025,
            "quiet remote speech should be boosted by AGC: {boosted_rms}"
        );
    }

    #[tokio::test]
    #[ignore = "live local microphone probe for diagnosing capture frame rate"]
    async fn capture_probe_default_mic() -> Result<()> {
        let mut cap = Capture::open("")?;
        let start = std::time::Instant::now();
        let mut frames = 0usize;
        while start.elapsed() < std::time::Duration::from_secs(2) {
            if tokio::time::timeout(std::time::Duration::from_millis(200), cap.frames.recv())
                .await
                .ok()
                .flatten()
                .is_some()
            {
                frames += 1;
            }
        }
        let elapsed = start.elapsed().as_secs_f64();
        eprintln!(
            "PROBE device={} rate={} ch={} fmt={} frames={} elapsed={:.2}s fps={:.1} ({:.1}% of 50fps)",
            cap.info.name,
            cap.info.sample_rate,
            cap.info.channels,
            cap.info.sample_format,
            frames,
            elapsed,
            frames as f64 / elapsed,
            100.0 * (frames as f64 / elapsed) / 50.0
        );
        Ok(())
    }
}
