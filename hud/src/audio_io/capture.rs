//! Assemble device samples into fixed-size mono blocks. The callback never
//! waits for its consumer, including when a mute boundary invalidates audio.
use super::{FRAME, Frame, RATE};
use cpal::{FromSample, SizedSample};
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};
use tokio::sync::mpsc;

type Block = (u32, Frame);

pub struct CapturedFrames {
    queue: mpsc::Receiver<Block>,
    generation: Arc<AtomicU32>,
}

impl CapturedFrames {
    // An in-flight callback can publish after a queue drain. Invalidate
    // both its completed blocks and its partial resampling state.
    pub fn reset(&mut self) {
        self.generation.fetch_add(1, Ordering::Release);
    }

    pub async fn recv(&mut self) -> Option<Frame> {
        while let Some((generation, pcm)) = self.queue.recv().await {
            if generation == self.generation.load(Ordering::Relaxed) {
                return Some(pcm);
            }
        }
        None
    }

    pub(super) fn drain(mut self) -> impl Iterator<Item = Frame> {
        let generation = self.generation.load(Ordering::Relaxed);
        std::iter::from_fn(move || self.queue.try_recv().ok())
            .filter_map(move |(id, pcm)| (id == generation).then_some(pcm))
    }
}

pub(super) struct CaptureSink {
    queue: mpsc::Sender<Block>,
    generation: Arc<AtomicU32>,
    observed: u32,
    chunk: Frame,
    phase: u32,
    last: f32,
}

pub(super) fn capture_queue() -> (CaptureSink, CapturedFrames) {
    let (tx, rx) = mpsc::channel(20);
    let generation = Arc::new(AtomicU32::new(0));
    (
        CaptureSink {
            queue: tx,
            generation: generation.clone(),
            observed: 0,
            chunk: Vec::with_capacity(FRAME),
            phase: 0,
            last: 0.,
        },
        CapturedFrames {
            queue: rx,
            generation,
        },
    )
}

fn sample(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(-1., 1.)
    } else {
        0.
    }
}

impl CaptureSink {
    fn flush(&mut self) -> Result<(), mpsc::error::TrySendError<Block>> {
        let pcm = std::mem::replace(&mut self.chunk, Vec::with_capacity(FRAME));
        self.queue.try_send((self.observed, pcm))
    }

    pub(super) fn write<T: SizedSample>(
        &mut self,
        mut samples: &[T],
        channels: usize,
        rate: u32,
    ) -> Result<(), mpsc::error::TrySendError<Block>>
    where
        f32: FromSample<T>,
    {
        let generation = self.generation.load(Ordering::Acquire);
        if self.observed != generation {
            self.observed = generation;
            self.chunk.clear();
            self.phase = 0;
            self.last = 0.;
        }

        // A native mono device needs neither downmixing nor interpolation.
        if channels == 1 && rate == RATE {
            while !samples.is_empty() {
                let n = samples.len().min(FRAME - self.chunk.len());
                let (next, rest) = samples.split_at(n);
                self.chunk
                    .extend(next.iter().map(|v| sample(v.to_sample::<f32>())));
                if self.chunk.len() == FRAME {
                    self.flush()?;
                }
                samples = rest;
            }
            return Ok(());
        }

        for frame in samples.chunks_exact(channels) {
            let mono = sample(match frame {
                [one] => one.to_sample::<f32>(),
                [left, right] => (left.to_sample::<f32>() + right.to_sample::<f32>()) * 0.5,
                _ => frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / channels as f32,
            });
            self.phase += RATE;
            while self.phase >= rate {
                self.phase -= rate;
                self.chunk
                    .push(mono + (self.last - mono) * (self.phase as f32 / RATE as f32));
                if self.chunk.len() == FRAME {
                    self.flush()?;
                }
            }
            self.last = mono;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unmute_discards_queued_late_and_partially_assembled_audio() {
        let (mut sink, mut frames) = capture_queue();
        sink.write(&[0.1f32; FRAME], 1, RATE).unwrap();
        frames.reset();
        sink.write(&[0.2f32; FRAME + 17], 1, RATE).unwrap();
        let muted = sink.observed;
        frames.reset();
        sink.queue.try_send((muted, vec![0.3; FRAME])).unwrap();
        sink.write(&[0.4f32; FRAME], 1, RATE).unwrap();
        drop(sink);
        assert_eq!(frames.recv().await, Some(vec![0.4; FRAME]));
        assert_eq!(frames.recv().await, None);
    }

    #[test]
    fn native_mono_preserves_order_across_callback_boundaries() {
        let (mut sink, frames) = capture_queue();
        let pcm: Vec<_> = (0..FRAME * 3 + 5).map(|n| n as i16).collect();
        for samples in pcm.chunks(FRAME + 13) {
            sink.write(samples, 1, RATE).unwrap();
        }
        let output: Vec<_> = frames.drain().collect();
        assert_eq!(output.len(), 3);
        for (i, block) in output.iter().enumerate() {
            assert_eq!(block.len(), FRAME);
            for (j, &sample) in block.iter().enumerate() {
                assert_eq!(sample, (i * FRAME + j) as f32 / 32768.);
            }
        }
    }

    #[test]
    fn resampling_after_reset_never_interpolates_from_the_previous_utterance() {
        let (mut sink, mut frames) = capture_queue();
        sink.write(&[1f32; 80], 2, 44100).unwrap();
        frames.reset();
        sink.write(&[0f32; 882 * 2], 2, 44100).unwrap();
        assert_eq!(frames.drain().collect::<Vec<_>>(), [vec![0.; FRAME]]);
    }

    #[test]
    fn invalid_device_samples_are_silent_and_finite_levels_are_bounded() {
        for channels in [1, 2] {
            let (mut sink, frames) = capture_queue();
            let mut pcm = vec![0.25f32; FRAME * channels];
            for (frame, value) in pcm.chunks_exact_mut(channels).zip([
                f32::NAN,
                f32::INFINITY,
                f32::NEG_INFINITY,
                2.,
                -2.,
            ]) {
                frame.fill(value);
            }
            sink.write(&pcm, channels, RATE).unwrap();
            let block = frames.drain().next().unwrap();
            assert_eq!(&block[..6], &[0., 0., 0., 1., -1., 0.25]);
        }
    }

    #[test]
    fn a_full_queue_reports_the_gap_instead_of_skipping_a_block() {
        let (mut sink, _frames) = capture_queue();
        let pcm = [0f32; FRAME];
        for _ in 0..20 {
            sink.write(&pcm, 1, RATE).unwrap();
        }
        assert!(matches!(
            sink.write(&pcm, 1, RATE),
            Err(mpsc::error::TrySendError::Full(_))
        ));
    }
}
