//! Always-on, bounded local diagnostics (`voice-diag.jsonl`) and headless
//! `--doctor` inspection so live audio, WebRTC, transcription-script drift,
//! and focus issues can be diagnosed without guessing.
use crate::{audio_io, cua, host, preferences, recognizer};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_LOG_BYTES: u64 = 1_048_576;

struct Sink {
    path: PathBuf,
    file: File,
    bytes: u64,
}

static SINK: OnceLock<Mutex<Option<Sink>>> = OnceLock::new();

pub fn log_path() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("DCC_BUDDY_DIAG_PATH") {
        let path = PathBuf::from(custom);
        if !path.as_os_str().is_empty() {
            return Some(path);
        }
    }
    let settings = crate::hotkeys::settings_dir().ok()?;
    let root = settings.parent()?;
    Some(root.join("Logs").join("voice-diag.jsonl"))
}

fn open_sink(path: &Path) -> Option<Sink> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).ok()?;
    }
    let existing = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if existing >= MAX_LOG_BYTES {
        let prev = path.with_file_name("voice-diag.prev.jsonl");
        let _ = fs::remove_file(&prev);
        if fs::rename(path, &prev).is_err() {
            return None;
        }
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()?;
    let bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
    Some(Sink {
        path: path.to_path_buf(),
        file,
        bytes,
    })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Append one compact JSONL diagnostic entry. Never blocks on network or UI,
/// and never fails the caller if disk I/O is unavailable.
pub fn record(event: &str, data: Value) {
    #[cfg(test)]
    if std::env::var_os("DCC_BUDDY_DIAG_PATH").is_none() {
        return;
    }
    let lock = SINK.get_or_init(|| Mutex::new(log_path().and_then(|p| open_sink(&p))));
    let Ok(mut guard) = lock.lock() else {
        return;
    };
    let Some(sink) = guard.as_mut() else {
        return;
    };
    let entry = json!({
        "ts_ms": now_ms(),
        "event": event,
        "data": data,
    });
    let Ok(mut line) = serde_json::to_string(&entry) else {
        return;
    };
    line.push('\n');
    let len = line.len() as u64;
    if sink.bytes + len >= MAX_LOG_BYTES {
        let path = sink.path.clone();
        *guard = open_sink(&path);
        let Some(rotated) = guard.as_mut() else {
            return;
        };
        if rotated.file.write_all(line.as_bytes()).is_ok() {
            rotated.bytes += len;
        }
        return;
    }
    if sink.file.write_all(line.as_bytes()).is_ok() {
        sink.bytes += len;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScriptProfile {
    pub dominant: &'static str,
    pub cjk: usize,
    pub latin: usize,
    pub unexpected: usize,
    pub unexpected_script: Option<&'static str>,
    pub total_letters: usize,
}

fn unexpected_script_name(c: char) -> Option<&'static str> {
    match c as u32 {
        0x0900..=0x097F => Some("devanagari"),
        0x0980..=0x09FF => Some("bengali"),
        0x0A00..=0x0A7F => Some("gurmukhi"),
        0x0A80..=0x0AFF => Some("gujarati"),
        0x0B00..=0x0B7F => Some("oriya"),
        0x0B80..=0x0BFF => Some("tamil"),
        0x0C00..=0x0C7F => Some("telugu"),
        0x0C80..=0x0CFF => Some("kannada"),
        0x0D00..=0x0D7F => Some("malayalam"),
        0x0E00..=0x0E7F => Some("thai"),
        0x0600..=0x06FF | 0x0750..=0x077F => Some("arabic"),
        0x0400..=0x04FF => Some("cyrillic"),
        0x0590..=0x05FF => Some("hebrew"),
        0x0370..=0x03FF => Some("greek"),
        0xAC00..=0xD7AF | 0x1100..=0x11FF => Some("hangul"),
        0x3040..=0x30FF => Some("kana"),
        _ => None,
    }
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF
    )
}

/// Classify the script profile of a live transcript. Used to detect Whisper /
/// Realtime language-drift hallucinations (e.g. Nepali/Hindi Devanagari on
/// noisy Mandarin audio) before they trap the planner in an ask loop.
pub fn classify_script(text: &str) -> ScriptProfile {
    let mut cjk = 0usize;
    let mut latin = 0usize;
    let mut unexpected = 0usize;
    let mut first_unexpected = None;
    for c in text.chars() {
        if is_cjk(c) {
            cjk += 1;
        } else if c.is_ascii_alphabetic() {
            latin += 1;
        } else if let Some(script) = unexpected_script_name(c) {
            unexpected += 1;
            first_unexpected.get_or_insert(script);
        }
    }
    let total_letters = cjk + latin + unexpected;
    let dominant = if total_letters == 0 {
        "empty"
    } else if unexpected > 0 && unexpected >= cjk && unexpected >= latin {
        first_unexpected.unwrap_or("unexpected")
    } else if cjk > 0 && latin > 0 {
        "mixed_zh_en"
    } else if cjk > 0 {
        "zh"
    } else {
        "en"
    };
    ScriptProfile {
        dominant,
        cjk,
        latin,
        unexpected,
        unexpected_script: first_unexpected,
        total_letters,
    }
}

impl ScriptProfile {
    /// Returns true when a transcript appears to be corrupted into an unrelated
    /// non-Chinese / non-English script (for example Devanagari on noisy room
    /// audio) with no meaningful Chinese or English content.
    pub fn is_likely_drift(&self) -> bool {
        self.unexpected >= 2 && self.cjk == 0 && self.latin <= 1
    }
}

/// Truncate a string safely on UTF-8 char boundaries for local diagnostic logs.
pub fn preview(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn recent_log_summary(path: &Path) -> Value {
    let Ok(raw) = fs::read_to_string(path) else {
        return json!({
            "exists": false,
            "events": 0,
            "script_anomalies": 0,
            "underrun_reports": 0,
            "provider_errors": 0,
            "recent": []
        });
    };
    let mut total = 0usize;
    let mut script_anomalies = 0usize;
    let mut underrun_reports = 0usize;
    let mut provider_errors = 0usize;
    let mut tail = std::collections::VecDeque::with_capacity(12);
    for line in raw.lines() {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        total += 1;
        let kind = val["event"].as_str().unwrap_or_default();
        if kind == "transcript.script_anomaly" {
            script_anomalies += 1;
        }
        if kind == "rtc.metrics" && val["data"]["underruns"].as_u64().unwrap_or(0) > 0 {
            underrun_reports += 1;
        }
        if kind == "rtc.state" && val["data"]["state"] == "provider_error" {
            provider_errors += 1;
        }
        if tail.len() == 10 {
            tail.pop_front();
        }
        tail.push_back(val);
    }
    json!({
        "exists": true,
        "events": total,
        "script_anomalies": script_anomalies,
        "underrun_reports": underrun_reports,
        "provider_errors": provider_errors,
        "recent": tail.into_iter().collect::<Vec<_>>()
    })
}

/// Headless environment & audio health report (`dcc-buddy-voice --doctor [--json]`).
pub fn doctor_report() -> Value {
    let inputs = audio_io::input_details();
    let default_input = inputs.iter().find(|d| d.is_default).cloned();
    let mut advisories = Vec::<String>::new();
    if inputs.is_empty() {
        advisories.push(tr!("voice.doctor.no_mic"));
    }
    if let Some(ref dev) = default_input {
        if dev.channels > 1 {
            advisories.push(tr!(
                "voice.doctor.mic_multichannel",
                name = dev.name,
                channels = dev.channels,
                rate = dev.sample_rate
            ));
        }
        if dev.sample_rate != crate::webrtc_peer::RATE {
            advisories.push(tr!("voice.doctor.mic_resample", rate = dev.sample_rate));
        }
    }
    let model_dir = recognizer::model_dir();
    let missing_asr = recognizer::missing_files(&model_dir);
    let asr_ready = missing_asr.is_empty();
    if !asr_ready {
        advisories.push(tr!(
            "voice.doctor.asr_missing",
            files = missing_asr.join(", "),
            dir = model_dir.display()
        ));
    }
    let cua_ok = cua::verify_bundle().is_ok();
    let host_ok = host::verify_bundle().is_ok();
    let prefs = preferences::Preferences::load(None, host::local_only());
    let diag_file = log_path();
    let log_summary = diag_file
        .as_deref()
        .map(recent_log_summary)
        .unwrap_or_else(|| json!({"exists": false}));

    json!({
        "ok": !inputs.is_empty() && asr_ready && cua_ok && host_ok,
        "version": env!("CARGO_PKG_VERSION"),
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "audio": {
            "disabled": audio_io::disabled(),
            "input_count": inputs.len(),
            "default_input": default_input,
            "inputs": inputs,
        },
        "bundle": {
            "cua_verified": cua_ok,
            "cuemesh_verified": host_ok,
            "local_asr_ready": asr_ready,
            "model_dir": model_dir.display().to_string(),
        },
        "preferences": prefs,
        "diagnostics": {
            "path": diag_file.as_ref().map(|p| p.display().to_string()),
            "summary": log_summary,
        },
        "advisories": advisories,
    })
}

pub fn print_doctor(as_json: bool) -> anyhow::Result<()> {
    let report = doctor_report();
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    println!(
        "DCC Buddy Voice Doctor v{} ({}/{})",
        report["version"].as_str().unwrap_or("?"),
        report["platform"].as_str().unwrap_or("?"),
        report["arch"].as_str().unwrap_or("?")
    );
    println!("  Overall OK       : {}", report["ok"]);
    println!(
        "  Audio inputs     : {} (default: {})",
        report["audio"]["input_count"],
        report["audio"]["default_input"]["name"]
            .as_str()
            .unwrap_or("none")
    );
    if let Some(dev) = report["audio"]["default_input"].as_object() {
        println!(
            "  Default format   : {} ch · {} Hz · {}",
            dev.get("channels").and_then(Value::as_u64).unwrap_or(0),
            dev.get("sample_rate").and_then(Value::as_u64).unwrap_or(0),
            dev.get("sample_format")
                .and_then(Value::as_str)
                .unwrap_or("?")
        );
    }
    println!(
        "  Bundle verified  : cua={} cuemesh={} asr={}",
        report["bundle"]["cua_verified"],
        report["bundle"]["cuemesh_verified"],
        report["bundle"]["local_asr_ready"]
    );
    println!(
        "  Speech / Model   : {} / {} ({} · {})",
        report["preferences"]["speech"].as_str().unwrap_or("?"),
        report["preferences"]["choice"]["agent"]
            .as_str()
            .unwrap_or("?"),
        report["preferences"]["choice"]["model"]
            .as_str()
            .unwrap_or("default"),
        report["preferences"]["choice"]["effort"]
            .as_str()
            .unwrap_or("default")
    );
    if let Some(path) = report["diagnostics"]["path"].as_str() {
        println!(
            "  Diagnostic log   : {} (events={}, script_anomalies={}, underruns={})",
            path,
            report["diagnostics"]["summary"]["events"],
            report["diagnostics"]["summary"]["script_anomalies"],
            report["diagnostics"]["summary"]["underrun_reports"]
        );
    }
    if let Some(notes) = report["advisories"].as_array()
        && !notes.is_empty()
    {
        println!("  Advisories:");
        for note in notes {
            if let Some(s) = note.as_str() {
                println!("    - {s}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_classifier_detects_devanagari_drift_without_false_positives_on_zh_en() {
        let nepali = classify_script("सन्देश एडिट जस्तो गरौँ छिटो");
        assert_eq!(nepali.dominant, "devanagari");
        assert!(nepali.is_likely_drift());

        let hindi = classify_script("हाँ, मैं आफ्रोनेश्च्योर से जुड़ा हूँ");
        assert_eq!(hindi.dominant, "devanagari");
        assert!(hindi.is_likely_drift());

        let single_hi = classify_script("हाँ");
        assert!(single_hi.is_likely_drift());

        let zh = classify_script("打开 Blender 创建十个随机小球");
        assert_eq!(zh.dominant, "mixed_zh_en");
        assert!(!zh.is_likely_drift());

        let en = classify_script("set title to blue sky");
        assert_eq!(en.dominant, "en");
        assert!(!en.is_likely_drift());

        let pure_zh = classify_script("把标题改成蓝天，然后打开网格");
        assert_eq!(pure_zh.dominant, "zh");
        assert!(!pure_zh.is_likely_drift());
    }

    #[test]
    fn open_sink_disables_logging_when_rotation_rename_fails() {
        let dir = std::env::temp_dir().join(format!(
            "dcc-buddy-diag-rot-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("voice-diag.jsonl");
        let prev = dir.join("voice-diag.prev.jsonl");
        // A non-empty directory blocks both remove_file and rename portably.
        fs::create_dir_all(prev.join("blocker")).unwrap();
        fs::write(prev.join("blocker/keep"), b"x").unwrap();
        fs::write(&log, vec![b'a'; MAX_LOG_BYTES as usize]).unwrap();

        assert!(open_sink(&log).is_none());
        assert_eq!(fs::metadata(&log).unwrap().len(), MAX_LOG_BYTES);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_truncates_utf8_cleanly() {
        assert_eq!(preview("你好世界", 2), "你好…");
        assert_eq!(preview("abc", 5), "abc");
    }
}
