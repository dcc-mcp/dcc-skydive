//! Owned device lifetimes. The capture callback never waits for ASR, the network or the UI.
use crate::webrtc_peer::{FRAME, RATE};
use anyhow::{Context, Result, bail};
use cpal::{
    Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use tokio::sync::mpsc;

pub type Frame = Vec<f32>;
pub struct Capture {
    _device: Stream,
    pub frames: mpsc::Receiver<Frame>,
    pub failed: Arc<AtomicBool>,
}
pub fn disabled() -> bool {
    std::env::var("DCC_BUDDY_DISABLE_MICROPHONE").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}
pub fn inputs() -> Vec<String> {
    if disabled() {
        return vec![];
    }
    cpal::default_host()
        .input_devices()
        .map(|devices| devices.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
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
            bail!("录音中断，未执行")
        }
        Ok(self.frames)
    }
    pub fn open(name: &str) -> Result<Self> {
        if disabled() {
            bail!("本次启动已禁用麦克风，请使用文字输入")
        }
        let host = cpal::default_host();
        let dev = if name.is_empty() {
            host.default_input_device()
        } else {
            host.input_devices()?
                .find(|d| d.name().is_ok_and(|n| n == name))
        }
        .context("所选麦克风不可用，请检查设备或 Windows 权限")?;
        let conf = dev.default_input_config()?;
        let (tx, frames) = mpsc::channel(20);
        let failed = Arc::new(AtomicBool::new(false));
        let stream = match conf.sample_format() {
            SampleFormat::F32 => record::<f32>(&dev, conf.config(), tx, failed.clone()),
            SampleFormat::I16 => record::<i16>(&dev, conf.config(), tx, failed.clone()),
            SampleFormat::U16 => record::<u16>(&dev, conf.config(), tx, failed.clone()),
            SampleFormat::I32 => record::<i32>(&dev, conf.config(), tx, failed.clone()),
            _ => bail!("不支持此麦克风的音频格式"),
        }?;
        stream.play()?;
        Ok(Self {
            _device: stream,
            frames,
            failed,
        })
    }
}

fn record<T: SizedSample>(
    dev: &Device,
    conf: StreamConfig,
    tx: mpsc::Sender<Frame>,
    failed: Arc<AtomicBool>,
) -> Result<Stream>
where
    f32: FromSample<T>,
{
    let channels = usize::from(conf.channels);
    let rate = conf.sample_rate.0;
    let mut chunk = Vec::with_capacity(FRAME);
    let mut phase = 0;
    let mut last = 0f32;
    let overflow = failed.clone();
    Ok(dev.build_input_stream(
        &conf,
        move |samples: &[T], _| {
            for frame in samples.chunks_exact(channels) {
                let mono =
                    frame.iter().map(|&s| s.to_sample::<f32>()).sum::<f32>() / channels as f32;
                phase += RATE;
                while phase >= rate {
                    phase -= rate;
                    chunk.push(mono + (last - mono) * (phase as f32 / RATE as f32));
                    if chunk.len() == FRAME {
                        let block = std::mem::replace(&mut chunk, Vec::with_capacity(FRAME));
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
            .context("没有可用的扬声器")?;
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
            _ => bail!("不支持此扬声器的音频格式"),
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
}
