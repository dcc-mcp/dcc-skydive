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
        let file = |name: &str| -> Result<Option<String>> {
            let p = dir.join(name);
            ensure!(p.is_file(), "语音模型不完整，请重新解压发行包（{name}）");
            Ok(Some(p.to_str().context("Invalid model path")?.to_owned()))
        };
        let mut cfg = OnlineRecognizerConfig {
            enable_endpoint: true,
            rule1_min_trailing_silence: 2.4,
            rule2_min_trailing_silence: 0.65,
            rule3_min_utterance_length: 32.0,
            decoding_method: Some("greedy_search".into()),
            ..Default::default()
        };
        cfg.model_config.transducer.encoder = file("encoder.int8.onnx")?;
        cfg.model_config.transducer.decoder = file("decoder.onnx")?;
        cfg.model_config.transducer.joiner = file("joiner.int8.onnx")?;
        cfg.model_config.tokens = file("tokens.txt")?;
        cfg.model_config.num_threads = 2;
        cfg.model_config.provider = Some("cpu".into());
        let model = OnlineRecognizer::create(&cfg).context("语音模型加载失败")?;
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
            "单次口令过长，已放弃本次输入"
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
            .context("解码失败")?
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
            .context("需要单声道 PCM WAV 文件")?;
        let rate = wave.sample_rate() as u32;
        ensure!(
            (8000..=RATE).contains(&rate) && wave.samples().len() < rate as usize * 30,
            "仅接受 30 秒以内的语音"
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
            .context("语音收尾失败")?;
        let text = tail.text.trim();
        Ok((!text.is_empty()).then(|| text.to_owned()))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "needs the pinned X-ASR files and local SAPI speech fixtures"]
    fn speech_via_real_decoder() {
        let mut asr =
            Recognizer::load(Path::new(&std::env::var("DCC_SKYDIVE_TEST_MODEL").unwrap())).unwrap();
        let fixtures = PathBuf::from(std::env::var("DCC_SKYDIVE_TEST_VOICE").unwrap());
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
