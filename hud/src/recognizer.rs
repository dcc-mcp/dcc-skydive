//! On-device, bilingual streaming recognition. Only endpointed results can become commands.
use crate::webrtc_peer::RATE;
use anyhow::{Context, Result, ensure};
use sherpa_onnx::{OnlineRecognizer, OnlineRecognizerConfig, OnlineStream, Wave};
use std::path::{Path, PathBuf};

pub struct Recognizer {
    stream: OnlineStream,
    model: OnlineRecognizer,
    last: String,
    samples: usize,
}
pub struct Transcript {
    pub text: String,
    pub complete: bool,
}

pub const REQUIRED_FILES: &[&str] = &[
    "encoder.int8.onnx",
    "decoder.onnx",
    "joiner.int8.onnx",
    "tokens.txt",
];

pub fn missing_files(dir: &Path) -> Vec<&'static str> {
    REQUIRED_FILES
        .iter()
        .copied()
        .filter(|name| !dir.join(name).is_file())
        .collect()
}

pub fn model_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("executable location");
    #[cfg(target_os = "macos")]
    return exe.with_file_name("../Resources/model");
    #[cfg(any(windows, target_os = "linux"))]
    exe.with_file_name("model")
}
impl Recognizer {
    pub fn at_boundary(&self) -> bool {
        self.samples == 0
    }
    pub fn reset(&mut self) {
        self.stream = self.model.create_stream();
        self.samples = 0;
        self.last.clear();
    }
    pub fn load(dir: &Path) -> Result<Self> {
        Self::load_with_endpoint(dir, 2.8, 1.05, 32.0)
    }

    /// Low-latency endpointing profile for clean desktop/browser loopback audio
    /// (aligned with Skydive `BlossomTiming` `0.2s`/`0.5s` release constants),
    /// finalizing short spoken cues ~1.8s faster without cutting mid-phrase.
    pub fn load_fast_endpoint(dir: &Path) -> Result<Self> {
        Self::load_with_endpoint(dir, 1.2, 0.34, 20.0)
    }

    fn load_with_endpoint(
        dir: &Path,
        rule1_silence_s: f32,
        rule2_silence_s: f32,
        rule3_max_s: f32,
    ) -> Result<Self> {
        let file = |name: &str| -> Result<Option<String>> {
            let p = dir.join(name);
            ensure!(
                p.is_file(),
                "{}",
                tr!("voice.recognizer.model_incomplete", name = name)
            );
            Ok(Some(p.to_str().context("Invalid model path")?.to_owned()))
        };
        let mut cfg = OnlineRecognizerConfig {
            enable_endpoint: true,
            rule1_min_trailing_silence: rule1_silence_s,
            rule2_min_trailing_silence: rule2_silence_s,
            rule3_min_utterance_length: rule3_max_s,
            decoding_method: Some("greedy_search".into()),
            ..Default::default()
        };
        cfg.model_config.transducer.encoder = file(REQUIRED_FILES[0])?;
        cfg.model_config.transducer.decoder = file(REQUIRED_FILES[1])?;
        cfg.model_config.transducer.joiner = file(REQUIRED_FILES[2])?;
        cfg.model_config.tokens = file(REQUIRED_FILES[3])?;
        cfg.model_config.num_threads = 2;
        cfg.model_config.provider = Some("cpu".into());
        let model = OnlineRecognizer::create(&cfg).context(tr!("voice.recognizer.load_failed"))?;
        let stream = model.create_stream();
        Ok(Self {
            stream,
            model,
            last: String::new(),
            samples: 0,
        })
    }

    pub fn push(&mut self, rate: u32, pcm: &[f32]) -> Result<Option<Transcript>> {
        self.samples += pcm.len();
        ensure!(
            self.samples < rate as usize * 30,
            "{}",
            tr!("voice.recognizer.command_too_long")
        );
        self.stream.accept_waveform(rate as i32, pcm);
        if !self.model.is_ready(&self.stream) {
            return Ok(None);
        }
        while self.model.is_ready(&self.stream) {
            self.model.decode(&self.stream)
        }
        let text = self
            .model
            .get_result(&self.stream)
            .context(tr!("voice.recognizer.decode_failed"))?
            .text
            .trim()
            .to_owned();
        let complete = self.model.is_endpoint(&self.stream);
        if complete {
            self.model.reset(&self.stream);
            self.last.clear();
            self.samples = 0;
        } else if self.last == text {
            return Ok(None);
        } else {
            self.last = text.clone();
        }
        Ok((!text.is_empty()).then_some(Transcript { text, complete }))
    }

    /// Replay the same streaming decoder for a user-selected mono WAV. No dispatch here.
    pub fn transcribe(&mut self, wav: &Path) -> Result<Vec<String>> {
        let wave = Wave::read(wav.to_str().context("Invalid WAV path")?)
            .context(tr!("voice.recognizer.wav_format"))?;
        let rate = wave.sample_rate() as u32;
        ensure!(
            (8000..=RATE).contains(&rate) && wave.samples().len() < rate as usize * 30,
            "{}",
            tr!("voice.recognizer.wav_length")
        );
        self.reset();
        self.stream
            .accept_waveform(rate as i32, &vec![0.; rate as usize / 2]);
        let mut out = Vec::new();
        for chunk in wave.samples().chunks((rate / 50) as usize) {
            if let Some(t) = self.push(rate, chunk)?
                && t.complete
            {
                out.push(t.text)
            }
        }
        if let Some(text) = self.finish(rate)? {
            out.push(text)
        }
        Ok(out)
    }

    /// Only explicit input boundaries (end of file or push-to-talk release)
    /// may flush the decoder. Muting, cancellation and disconnect discard it.
    pub fn finish(&mut self, rate: u32) -> Result<Option<String>> {
        self.stream
            .accept_waveform(rate as i32, &vec![0.; rate as usize * 2]);
        self.stream.input_finished();
        while self.model.is_ready(&self.stream) {
            self.model.decode(&self.stream);
        }
        let tail = self
            .model
            .get_result(&self.stream)
            .context(tr!("voice.recognizer.finish_failed"))?;
        let text = tail.text.trim();
        Ok((!text.is_empty()).then(|| text.to_owned()))
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_files_checks_every_required_model_artifact() {
        let dir = std::env::temp_dir().join(format!(
            "dcc-buddy-asr-check-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(missing_files(&dir), REQUIRED_FILES);
        std::fs::write(dir.join("tokens.txt"), b"ok").unwrap();
        assert_eq!(
            missing_files(&dir),
            vec!["encoder.int8.onnx", "decoder.onnx", "joiner.int8.onnx"]
        );
        for name in REQUIRED_FILES {
            std::fs::write(dir.join(name), b"ok").unwrap();
        }
        assert!(missing_files(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "needs the pinned X-ASR files and local SAPI speech fixtures"]
    fn speech_via_real_decoder() {
        let mut asr =
            Recognizer::load(Path::new(&std::env::var("BUDDY_TEST_MODEL").unwrap())).unwrap();
        let fixtures = PathBuf::from(std::env::var("BUDDY_TEST_VOICE").unwrap());
        let mut checked = 0;
        for (name, expected) in [
            ("stop", "stop"),
            ("grid", "show grid"),
            ("zh-stop", "停止"),
            ("zh-grid", "显示网格"),
            ("zh-undo", "撤销"),
            ("zh-confirm", "确认执行"),
            ("zh-click", "点击四十五"),
        ] {
            let wav = fixtures.join(format!("{name}.wav"));
            if name.starts_with("zh-") && !wav.exists() {
                continue;
            }
            let now = std::time::Instant::now();
            let text = asr.transcribe(&wav).unwrap();
            assert_eq!(text.len(), 1, "{name}");
            assert_eq!(
                crate::intent::parse(&text[0]),
                crate::intent::parse(expected),
                "{name} {text:?}"
            );
            eprintln!("{name} decoded in {:?}", now.elapsed());
            checked += 1;
        }
        assert!(checked >= 2);
    }
}
