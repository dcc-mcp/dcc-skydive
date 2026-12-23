//! Provisional feedback from the same PCM already admitted to an explicit
//! live call. The network stream never waits for our local speech decoder.
//! Only CueMesh can finalize the utterance or submit it to the agent.
use super::{Decoder, Emit, RATE, prepare};
use serde_json::json;
use std::sync::{Arc, Mutex, mpsc};

struct Block {
    generation: u64,
    pcm: Box<[f32]>,
}

#[derive(Clone, Default)]
struct Generation(Arc<Mutex<u64>>);
impl Generation {
    fn reset(&self) {
        *self.0.lock().unwrap() += 1;
    }
    fn current(&self) -> u64 {
        *self.0.lock().unwrap()
    }
    fn publish(&self, generation: u64, text: &str, emit: &Emit) {
        // Order a late caption before the final event, or drop it altogether.
        let current = self.0.lock().unwrap();
        if *current == generation && !text.trim().is_empty() {
            emit(json!({"op":"rtc_caption","text":text}));
        }
    }
}

pub(crate) struct LiveCaption {
    input: Option<mpsc::SyncSender<Block>>,
    generation: Generation,
}

impl LiveCaption {
    pub fn start(enabled: bool, emit: &Emit) -> (Self, Emit) {
        let generation = Generation::default();
        if !enabled {
            return (
                Self {
                    input: None,
                    generation,
                },
                emit.clone(),
            );
        }
        // A maximum 320 ms of 20 ms blocks. Discontinuities invalidate the
        // whole provisional phrase instead of joining unrelated audio.
        let (tx, rx) = mpsc::sync_channel::<Block>(16);
        let reader = generation.clone();
        let display = emit.clone();
        let runtime = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let Ok(model) = runtime.block_on(prepare()) else {
                return;
            };
            let mut decoder = Decoder(model);
            let mut seen = reader.current();
            let mut previous = String::new();
            while let Ok(block) = rx.recv() {
                if block.generation != reader.current() {
                    continue;
                }
                let asr = decoder.recognizer();
                if seen != block.generation {
                    seen = block.generation;
                    asr.reset();
                    previous.clear();
                }
                match asr.push(RATE, &block.pcm) {
                    Ok(Some(result)) if result.text != previous => {
                        reader.publish(seen, &result.text, &display);
                        previous = result.text;
                    }
                    Err(_) => {
                        asr.reset();
                        previous.clear();
                    }
                    _ => (),
                }
            }
        });
        let events = generation.clone();
        let notify = emit.clone();
        let forward: Emit = Arc::new(move |event| {
            if matches!(
                event["event"].as_str(),
                Some(
                    "live.transcript.done"
                        | "live.transcript.rejected"
                        | "live.interrupted"
                        | "live.closed"
                )
            ) {
                events.reset();
            }
            notify(event);
        });
        (
            Self {
                input: Some(tx),
                generation,
            },
            forward,
        )
    }
    pub fn feed(&mut self, pcm: &[f32]) {
        let Some(input) = &self.input else { return };
        let block = Block {
            generation: self.generation.current(),
            pcm: pcm.into(),
        };
        match input.try_send(block) {
            Ok(()) => (),
            Err(mpsc::TrySendError::Full(_)) => self.reset(),
            Err(mpsc::TrySendError::Disconnected(_)) => self.input = None,
        }
    }
    pub fn reset(&self) {
        self.generation.reset()
    }
}

impl Drop for LiveCaption {
    fn drop(&mut self) {
        self.reset()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_local_draft_never_overwrites_a_final_or_becomes_a_command() {
        let (tx, rx) = mpsc::channel();
        let emit: Emit = Arc::new(move |event| tx.send(event).unwrap());
        let generation = Generation::default();
        let first = generation.current();
        generation.publish(first, "把标题", &emit);
        generation.reset();
        generation.publish(first, "先前的文字", &emit);
        generation.publish(generation.current(), "输入停止", &emit);
        let items: Vec<_> = rx.try_iter().collect();
        assert_eq!(
            items,
            [
                json!({"op":"rtc_caption","text":"把标题"}),
                json!({"op":"rtc_caption","text":"输入停止"})
            ]
        );
    }

    #[test]
    fn overloaded_decoder_drops_the_preview_without_stalling_audio() {
        let (tx, rx) = mpsc::sync_channel(1);
        let mut hint = LiveCaption {
            input: Some(tx),
            generation: Generation::default(),
        };
        hint.feed(&[1.0]);
        hint.feed(&[2.0]);
        let old = rx.try_recv().unwrap();
        assert_ne!(old.generation, hint.generation.current());
        drop(rx);
        hint.feed(&[3.0]);
        assert!(hint.input.is_none());
    }
}
