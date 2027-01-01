//! Dual-channel real-time WebRTC video stream + DataChannel Computer-Use engine.
//!
//! Replaces turn-by-turn HTTP JPEG polling with a single persistent tri-track
//! WebRTC connection (`m=audio` Opus 48 kHz + `m=video` OpenH264 `42e01f`
//! screen stream + SCTP JSON DataChannel) supporting two public standards:
//!
//! 1. **Gemini Live Interactions API (`v1beta` WebRTC)** — `gemini-live-1` /
//!    `gemini-live-duplex-1` (`POST /v1beta/interactions` + `/:webrtc`,
//!    `"events"` DataChannel, `function_call` / `function_result`, optional
//!    `< 45 KiB` `input.video.append` keyframes).
//! 2. **OpenAI Realtime / Codex WebRTC** — `POST /v1/realtime/calls` (API key)
//!    or local CueMesh `/api/v1/live/sessions` (`"oai-events"` DataChannel +
//!    negotiated `m=video` with automatic fallback detection when the remote
//!    SDP rejects video via `m=video 0`).
//!
//! Every tool call received on the DataChannel executes directly in-process via
//! `dcc-cua-sdk` (`NativeSession`) with 60fps `GuideKit` GPU overlay callbacks.

#![cfg_attr(not(windows), allow(unused_imports))]

use crate::{
    Emit,
    audio_io::{Capture, Speaker},
    cua::{self, Lease, Scope, Target},
    host::Host,
    voice::Mode,
    webrtc_peer::{FRAME, Peer, PeerConfig, VideoNegotiation},
    webrtc_video::{
        DATACHANNEL_JPEG_MAX_BYTES, FrameFence, ScreenH264Encoder, ScreenVideoConfig,
        encode_datachannel_jpeg,
    },
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::watch;

const GEMINI_API_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";
const GEMINI_LIVE_WS_URL: &str = "wss://generativelanguage.googleapis.com/v1beta/interactions/live";
const OPENAI_REALTIME_CALLS_URL: &str = "https://api.openai.com/v1/realtime/calls";
const DEFAULT_GEMINI_MODEL: &str = "gemini-live-1";
const DEFAULT_OPENAI_REALTIME_MODEL: &str = "gpt-realtime-1.5";

/// Encode mono f32 PCM samples (`-1.0..=1.0`) into little-endian 16-bit PCM bytes.
fn encode_pcm16_le(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        let clamped = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        out.extend_from_slice(&clamped.to_le_bytes());
    }
    out
}

/// WebRTC live video streaming defaults to **enabled** (zero-config).
/// Set `DCC_BUDDY_WEBRTC_VIDEO=0` only to explicitly opt back into audio-only.
#[must_use]
pub fn webrtc_video_enabled() -> bool {
    !std::env::var("DCC_BUDDY_WEBRTC_VIDEO")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "0" | "false" | "FALSE" | "no" | "NO"))
}

fn read_optional_key_file(file_name: &str) -> Option<String> {
    let path = crate::hotkeys::settings_dir().ok()?.join(file_name);
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Active upstream WebRTC video + DataChannel provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RealtimeProvider {
    GeminiLive { api_key: String, model: String },
    OpenAiRealtime { api_key: String, model: String },
    CueMeshCodex { model: String },
}

impl RealtimeProvider {
    pub fn resolve(explicit: Option<&str>) -> Result<Self> {
        let mode = explicit
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .or_else(|| {
                std::env::var("DCC_BUDDY_LIVE_PROVIDER")
                    .ok()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| "auto".to_owned());

        let env_model = std::env::var("DCC_BUDDY_LIVE_MODEL")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        let gemini_key = std::env::var("GEMINI_API_KEY")
            .ok()
            .or_else(|| std::env::var("GOOGLE_API_KEY").ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| read_optional_key_file("gemini.key"));

        let openai_key = std::env::var("OPENAI_API_KEY")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| read_optional_key_file("openai.key"));

        match mode.as_str() {
            "gemini" | "gemini-live" | "gemini_live" => {
                let api_key = gemini_key.context(
                    "GEMINI_API_KEY (or GOOGLE_API_KEY) is required for Gemini Live WebRTC",
                )?;
                let model = env_model.unwrap_or_else(|| DEFAULT_GEMINI_MODEL.to_owned());
                Ok(Self::GeminiLive { api_key, model })
            }
            "openai" | "openai-realtime" | "openai_realtime" => {
                let api_key = openai_key
                    .context("OPENAI_API_KEY is required for direct OpenAI Realtime WebRTC")?;
                let model = env_model.unwrap_or_else(|| DEFAULT_OPENAI_REALTIME_MODEL.to_owned());
                Ok(Self::OpenAiRealtime { api_key, model })
            }
            "codex" | "cuemesh" => Ok(Self::CueMeshCodex {
                model: env_model.unwrap_or_else(|| "gpt-live-1.1-codex".to_owned()),
            }),
            "auto" => {
                if let Some(api_key) = gemini_key {
                    Ok(Self::GeminiLive {
                        api_key,
                        model: env_model.unwrap_or_else(|| DEFAULT_GEMINI_MODEL.to_owned()),
                    })
                } else if let Some(api_key) = openai_key {
                    Ok(Self::OpenAiRealtime {
                        api_key,
                        model: env_model
                            .unwrap_or_else(|| DEFAULT_OPENAI_REALTIME_MODEL.to_owned()),
                    })
                } else {
                    Ok(Self::CueMeshCodex {
                        model: env_model.unwrap_or_else(|| "gpt-live-1.1-codex".to_owned()),
                    })
                }
            }
            other => bail!(
                "unknown DCC_BUDDY_LIVE_PROVIDER `{other}` (expected auto, gemini, openai, or codex)"
            ),
        }
    }

    /// Return a direct video-capable provider (`GeminiLive` or `OpenAiRealtime`)
    /// when configured (env var or saved local key file), or `None` for zero-config
    /// Codex/CueMesh fallback.
    #[must_use]
    pub fn resolve_direct_video() -> Option<Self> {
        match Self::resolve(None).ok()? {
            p @ (Self::GeminiLive { .. } | Self::OpenAiRealtime { .. }) => Some(p),
            Self::CueMeshCodex { .. } => None,
        }
    }

    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::GeminiLive { .. } => "gemini_live",
            Self::OpenAiRealtime { .. } => "openai_realtime",
            Self::CueMeshCodex { .. } => "cuemesh_codex",
        }
    }

    #[must_use]
    pub fn model(&self) -> &str {
        match self {
            Self::GeminiLive { model, .. }
            | Self::OpenAiRealtime { model, .. }
            | Self::CueMeshCodex { model } => model,
        }
    }
}

/// System instruction shared across live WebRTC video CUA sessions.
#[must_use]
pub fn live_cua_system_instruction(target: &Target) -> String {
    format!(
        "You are DCC Buddy controlling one authorized desktop window in real time: \"{}\" ({}).\n\
         You see a live video stream of the window. All coordinates (x, y) use normalized 0..999 \
         space where (0,0) is top-left and (999,999) is bottom-right of the visible window.\n\
         Act decisively via function calls (`click`, `drag`, `stroke`, `type_text`, `keypress`, `scroll`, `wait`, `finish`).\n\
         For freehand/curved drawing (bridges, paths, contours), prefer `stroke` with 4..10 smooth waypoints.\n\
         Keep spoken replies brief and natural in the user's language (Simplified Chinese or English). \
         Never claim completion until you visually confirm the updated result in the video stream, then call `finish`.",
        target.title, target.app_name
    )
}

/// Function tool declarations for Gemini Live Interactions (`v1beta`) & OpenAI Realtime.
#[must_use]
pub fn cua_tool_declarations() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "name": "click",
            "description": "Move cursor smoothly and click inside the target window using normalized 0..999 coordinates.",
            "parameters": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer", "minimum": 0, "maximum": 999 },
                    "y": { "type": "integer", "minimum": 0, "maximum": 999 },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "count": { "type": "integer", "minimum": 1, "maximum": 3 },
                    "label": { "type": "string", "description": "Short step description for the HUD overlay." }
                },
                "required": ["x", "y"]
            }
        }),
        json!({
            "type": "function",
            "name": "drag",
            "description": "Press and drag smoothly between two normalized 0..999 points.",
            "parameters": {
                "type": "object",
                "properties": {
                    "from_x": { "type": "integer", "minimum": 0, "maximum": 999 },
                    "from_y": { "type": "integer", "minimum": 0, "maximum": 999 },
                    "to_x": { "type": "integer", "minimum": 0, "maximum": 999 },
                    "to_y": { "type": "integer", "minimum": 0, "maximum": 999 },
                    "duration_ms": { "type": "integer", "minimum": 120, "maximum": 1200 },
                    "label": { "type": "string" }
                },
                "required": ["from_x", "from_y", "to_x", "to_y"]
            }
        }),
        json!({
            "type": "function",
            "name": "stroke",
            "description": "Draw a smooth Hermite-interpolated continuous curve across 2..20 normalized 0..999 waypoints.",
            "parameters": {
                "type": "object",
                "properties": {
                    "points": {
                        "type": "array",
                        "minItems": 2,
                        "maxItems": 20,
                        "items": {
                            "type": "object",
                            "properties": {
                                "x": { "type": "integer", "minimum": 0, "maximum": 999 },
                                "y": { "type": "integer", "minimum": 0, "maximum": 999 }
                            },
                            "required": ["x", "y"]
                        }
                    },
                    "duration_ms": { "type": "integer", "minimum": 160, "maximum": 1400 },
                    "label": { "type": "string" }
                },
                "required": ["points"]
            }
        }),
        json!({
            "type": "function",
            "name": "type_text",
            "description": "Type UTF-8 text into the currently focused control inside the target window.",
            "parameters": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "label": { "type": "string" }
                },
                "required": ["text"]
            }
        }),
        json!({
            "type": "function",
            "name": "keypress",
            "description": "Press a key or shortcut chord (e.g. [\"ctrl\", \"z\"], [\"enter\"], [\"escape\"]).",
            "parameters": {
                "type": "object",
                "properties": {
                    "keys": { "type": "array", "items": { "type": "string" }, "minItems": 1 },
                    "label": { "type": "string" }
                },
                "required": ["keys"]
            }
        }),
        json!({
            "type": "function",
            "name": "scroll",
            "description": "Scroll mouse wheel at normalized 0..999 coordinates.",
            "parameters": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer", "minimum": 0, "maximum": 999 },
                    "y": { "type": "integer", "minimum": 0, "maximum": 999 },
                    "delta_y": { "type": "integer" },
                    "delta_x": { "type": "integer" },
                    "label": { "type": "string" }
                },
                "required": ["x", "y", "delta_y"]
            }
        }),
        json!({
            "type": "function",
            "name": "wait",
            "description": "Pause briefly (200..2500 ms) while animations or simulations settle.",
            "parameters": {
                "type": "object",
                "properties": {
                    "ms": { "type": "integer", "minimum": 100, "maximum": 2500 }
                }
            }
        }),
        json!({
            "type": "function",
            "name": "finish",
            "description": "Mark the user's goal complete after visually verifying the final state.",
            "parameters": {
                "type": "object",
                "properties": {
                    "summary": { "type": "string" }
                },
                "required": ["summary"]
            }
        }),
    ]
}

/// Parsed computer-use tool invocation arriving over a WebRTC DataChannel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolCommand {
    Click {
        x: i32,
        y: i32,
        button: String,
        count: u8,
        label: String,
    },
    Drag {
        from: [i32; 2],
        to: [i32; 2],
        duration_ms: Option<u64>,
        label: String,
    },
    Stroke {
        points: Vec<[i32; 2]>,
        duration_ms: Option<u64>,
        label: String,
    },
    TypeText {
        text: String,
        label: String,
    },
    Keypress {
        keys: Vec<String>,
        label: String,
    },
    Scroll {
        x: i32,
        y: i32,
        delta_x: i32,
        delta_y: i32,
        label: String,
    },
    Wait {
        ms: u64,
    },
    Finish {
        summary: String,
    },
}

fn norm_coord(args: &Value, key: &str) -> Result<i32> {
    let raw = args
        .get(key)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)))
        .with_context(|| format!("missing `{key}` coordinate"))?;
    Ok((raw.clamp(0, 999)) as i32)
}

/// Parse a DataChannel function call (`name`, `arguments`) into a typed `ToolCommand`.
pub fn parse_tool_command(name: &str, args: &Value) -> Result<ToolCommand> {
    let label = args["label"].as_str().unwrap_or(name).to_owned();
    match name {
        "click" => Ok(ToolCommand::Click {
            x: norm_coord(args, "x")?,
            y: norm_coord(args, "y")?,
            button: args["button"].as_str().unwrap_or("left").to_owned(),
            count: args["count"].as_u64().unwrap_or(1).clamp(1, 3) as u8,
            label,
        }),
        "drag" => Ok(ToolCommand::Drag {
            from: [norm_coord(args, "from_x")?, norm_coord(args, "from_y")?],
            to: [norm_coord(args, "to_x")?, norm_coord(args, "to_y")?],
            duration_ms: args["duration_ms"].as_u64().map(|v| v.clamp(120, 1200)),
            label,
        }),
        "stroke" => {
            let pts_arr = args["points"]
                .as_array()
                .context("stroke requires `points` array")?;
            let mut points = Vec::with_capacity(pts_arr.len());
            for item in pts_arr.iter().take(24) {
                points.push([norm_coord(item, "x")?, norm_coord(item, "y")?]);
            }
            ensure!(points.len() >= 2, "stroke requires at least 2 points");
            Ok(ToolCommand::Stroke {
                points,
                duration_ms: args["duration_ms"].as_u64().map(|v| v.clamp(160, 1400)),
                label,
            })
        }
        "type_text" => Ok(ToolCommand::TypeText {
            text: args["text"].as_str().unwrap_or_default().to_owned(),
            label,
        }),
        "keypress" => {
            let keys: Vec<String> = args["keys"]
                .as_array()
                .context("keypress requires `keys` array")?
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            ensure!(!keys.is_empty(), "keypress requires at least one key");
            Ok(ToolCommand::Keypress { keys, label })
        }
        "scroll" => Ok(ToolCommand::Scroll {
            x: norm_coord(args, "x")?,
            y: norm_coord(args, "y")?,
            delta_x: args["delta_x"].as_i64().unwrap_or(0) as i32,
            delta_y: args["delta_y"].as_i64().unwrap_or(0) as i32,
            label,
        }),
        "wait" => Ok(ToolCommand::Wait {
            ms: args["ms"].as_u64().unwrap_or(600).clamp(100, 2500),
        }),
        "finish" => Ok(ToolCommand::Finish {
            summary: args["summary"].as_str().unwrap_or("Done").to_owned(),
        }),
        other => bail!("unsupported realtime CUA tool `{other}`"),
    }
}

/// Build a Gemini Live Interactions `function_result` DataChannel event.
#[must_use]
pub fn gemini_function_result_event(
    call_id: &str,
    name: &str,
    is_error: bool,
    result: Value,
) -> Value {
    json!({
        "event_type": "function_result",
        "call_id": call_id,
        "name": name,
        "is_error": is_error,
        "result": result,
    })
}

/// Build an OpenAI Realtime `conversation.item.create` function_call_output event.
#[must_use]
pub fn openai_function_result_event(call_id: &str, result: &Value) -> Value {
    json!({
        "type": "conversation.item.create",
        "item": {
            "type": "function_call_output",
            "call_id": call_id,
            "output": result.to_string(),
        }
    })
}

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(30))
        .build()
        .context("build realtime WebRTC HTTP client")
}

/// Create a Gemini Live Interaction and exchange WebRTC SDP over `v1beta`.
async fn dial_gemini_live(
    api_key: &str,
    model: &str,
    system_instruction: &str,
    tools: &[Value],
    offer_sdp: &str,
) -> Result<(String, String)> {
    let client = http_client()?;
    let is_duplex = model.contains("duplex");
    let thinking_level = if is_duplex { "medium" } else { "low" };

    let create_body = json!({
        "model": model,
        "store": false,
        "system_instruction": system_instruction,
        "tools": tools,
        "generation_config": {
            "thinking_level": thinking_level,
            "speech_config": [{ "voice": "Fola", "language": "zh-CN" }],
        }
    });

    let create_resp = client
        .post(format!("{GEMINI_API_BASE}/interactions"))
        .header("x-goog-api-key", api_key)
        .json(&create_body)
        .send()
        .await
        .context("POST Gemini Live /v1beta/interactions")?;
    let status = create_resp.status();
    let create_text = create_resp.text().await.unwrap_or_default();
    ensure!(
        status.is_success(),
        "Gemini Live interactions.create failed ({status}): {}",
        crate::diag::preview(&create_text, 240)
    );
    let created: Value =
        serde_json::from_str(&create_text).context("parse Gemini Live interaction receipt")?;
    let interaction_id = created["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("Gemini Live response missing interaction `id`")?
        .to_owned();

    let sdp_resp = client
        .post(format!(
            "{GEMINI_API_BASE}/interactions/{interaction_id}:webrtc"
        ))
        .header("x-goog-api-key", api_key)
        .json(&json!({ "offer_sdp": offer_sdp }))
        .send()
        .await
        .context("POST Gemini Live :webrtc SDP exchange")?;
    let sdp_status = sdp_resp.status();
    let sdp_text = sdp_resp.text().await.unwrap_or_default();
    ensure!(
        sdp_status.is_success(),
        "Gemini Live :webrtc SDP exchange failed ({sdp_status}): {}",
        crate::diag::preview(&sdp_text, 240)
    );
    let sdp_json: Value =
        serde_json::from_str(&sdp_text).context("parse Gemini Live :webrtc answer JSON")?;
    let answer_sdp = sdp_json["answer_sdp"]
        .as_str()
        .or_else(|| sdp_json["sdp"].as_str())
        .filter(|s| s.starts_with("v=0"))
        .context("Gemini Live :webrtc response missing valid `answer_sdp`")?
        .to_owned();

    Ok((interaction_id, answer_sdp))
}

/// Exchange SDP with OpenAI Realtime `/v1/realtime/calls` (multipart `sdp` + `session`).
async fn dial_openai_realtime(
    api_key: &str,
    model: &str,
    system_instruction: &str,
    tools: &[Value],
    offer_sdp: &str,
) -> Result<(String, String)> {
    let client = http_client()?;
    let session_json = json!({
        "type": "realtime",
        "model": model,
        "instructions": system_instruction,
        "tools": tools,
        "tool_choice": "auto",
    });

    let boundary = format!("dcc-skydive-rtc-{}", uuid::Uuid::new_v4().simple());
    let mut body = String::new();
    body.push_str(&format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"sdp\"\r\nContent-Type: application/sdp\r\n\r\n{offer_sdp}\r\n"
    ));
    body.push_str(&format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"session\"\r\nContent-Type: application/json\r\n\r\n{session_json}\r\n--{boundary}--\r\n"
    ));

    let resp = client
        .post(OPENAI_REALTIME_CALLS_URL)
        .bearer_auth(api_key)
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .context("POST OpenAI /v1/realtime/calls")?;

    let status = resp.status();
    let call_id = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|loc| loc.split('?').next()?.rsplit('/').next())
        .unwrap_or("oai-realtime-call")
        .to_owned();
    let answer = resp.text().await.unwrap_or_default();
    if status.is_success() && answer.starts_with("v=0") {
        return Ok((call_id, answer));
    }

    // Fallback to legacy `/v1/realtime?model=...` raw SDP endpoint.
    let legacy = client
        .post(format!("https://api.openai.com/v1/realtime?model={model}"))
        .bearer_auth(api_key)
        .header(reqwest::header::CONTENT_TYPE, "application/sdp")
        .body(offer_sdp.to_owned())
        .send()
        .await
        .context("POST OpenAI /v1/realtime fallback")?;
    let lstatus = legacy.status();
    let ltext = legacy.text().await.unwrap_or_default();
    ensure!(
        lstatus.is_success() && ltext.starts_with("v=0"),
        "OpenAI Realtime SDP exchange failed ({status} / fallback {lstatus}): {}",
        crate::diag::preview(&ltext, 240)
    );
    Ok((call_id, ltext))
}

/// Negotiate a tri-track SDP through the local CueMesh `/api/v1/live/sessions`
/// endpoint (`provider: "codex"`), testing whether the remote Codex realtime
/// endpoint accepts `m=video` alongside `m=audio` + `"oai-events"`.
async fn dial_cuemesh_codex(
    host: &Host,
    offer_sdp: &str,
    context_text: &str,
) -> Result<(dcc_skydive::cuemesh::Client, String, String)> {
    let choice = crate::host::Choice::initial();
    let client = host.start_conversation(&choice, true).await?;
    let _ = client.handshake().await?;
    let session = client.open_session(None, &choice.agent).await?;
    let mut body = json!({
        "sessionId": session.id,
        "agentId": choice.agent,
        "provider": "codex",
        "sdp": offer_sdp,
        "permissionMode": "read-only",
        "source": "dcc-buddy",
        "context": context_text,
    });
    if offer_sdp.contains("m=video") {
        body["liveVideo"] = json!({
            "version": 1,
            "mode": "webrtc_video",
            "codec": "H264",
            "shareId": format!("dcc-skydive-screen-{}", uuid::Uuid::new_v4().simple()),
            "generation": 1,
        });
    }
    let answer = client.negotiate(body).await?;
    let call_id = answer["callId"]
        .as_str()
        .unwrap_or("cuemesh-codex-call")
        .to_owned();
    let answer_sdp = answer["sdp"]
        .as_str()
        .filter(|s| s.starts_with("v=0"))
        .context("CueMesh /api/v1/live/sessions returned invalid SDP answer")?
        .to_owned();
    Ok((client, call_id, answer_sdp))
}

/// Structured report produced by `--probe-webrtc-video`.
#[derive(Clone, Debug, serde::Serialize)]
pub struct WebRtcVideoProbeReport {
    pub provider: String,
    pub model: String,
    pub offer_has_audio: bool,
    pub offer_has_video: bool,
    pub offer_has_datachannel: bool,
    pub data_channel_label: String,
    pub video_negotiation: VideoNegotiation,
    pub answer_media_lines: Vec<String>,
    pub ice_connected: bool,
    pub ice_error: Option<String>,
    pub data_channel_open: bool,
    pub h264_width: u32,
    pub h264_height: u32,
    pub h264_idr_bytes: usize,
    pub h264_encode_ms: u64,
    pub h264_rtp_sent: bool,
    pub datachannel_jpeg_bytes: usize,
    pub call_id: String,
    pub note: String,
}

/// Extract non-sensitive media negotiation lines from an SDP answer (no IPs,
/// ports beyond `m=`, fingerprints, or ICE credentials).
fn sanitized_answer_media_lines(sdp: &str) -> Vec<String> {
    sdp.lines()
        .map(str::trim)
        .filter(|line| {
            line.starts_with("m=")
                || line.starts_with("a=group:")
                || line.starts_with("a=rtpmap:")
                || line.starts_with("a=fmtp:")
                || matches!(
                    *line,
                    "a=ice-lite" | "a=sendonly" | "a=recvonly" | "a=sendrecv" | "a=inactive"
                )
        })
        .take(32)
        .map(str::to_owned)
        .collect()
}

/// Run an end-to-end diagnostic probe of the WebRTC H.264 video track +
/// DataChannel pipeline against the selected provider (`gemini`, `openai`,
/// `codex`, or `auto`), then cleanly hang up.
pub async fn probe_webrtc_video(
    explicit_provider: Option<&str>,
    target_binding: Option<(u32, u64)>,
) -> Result<WebRtcVideoProbeReport> {
    let provider = RealtimeProvider::resolve(explicit_provider)?;
    let peer_cfg = match &provider {
        RealtimeProvider::GeminiLive { .. } => PeerConfig::gemini_live_video(),
        RealtimeProvider::OpenAiRealtime { .. } | RealtimeProvider::CueMeshCodex { .. } => {
            PeerConfig::openai_realtime_video()
        }
    };

    // 1. Capture one real WGC BGRA frame (if --target given) or synthesize 960×540 test frame.
    let (bgra, src_w, src_h, bounds) = capture_probe_frame(target_binding).await?;
    let mut encoder = ScreenH264Encoder::new(ScreenVideoConfig::default())?;
    let encoded = encoder.encode_bgra(&bgra, src_w, src_h, bounds, true)?;
    let dc_jpeg = encode_datachannel_jpeg(&bgra, src_w, src_h, DATACHANNEL_JPEG_MAX_BYTES)?;

    // 2. Build real tri-track WebRTC offer (m=audio + m=video H.264 42e01f + DataChannel).
    let mut peer = Peer::new_with_config(peer_cfg).await?;
    let offer = peer.offer().await?;
    let offer_has_audio = offer.contains("m=audio");
    let offer_has_video = offer.contains("m=video");
    let offer_has_datachannel = offer.contains("m=application");

    let target_placeholder = Target {
        pid: target_binding.map(|t| t.0).unwrap_or(0),
        window_id: target_binding.map(|t| t.1).unwrap_or(0),
        title: "WebRTC Video Probe".into(),
        app_name: "dcc-skydive".into(),
        class_name: String::new(),
        owner_window_id: None,
        bounds: None,
        is_foreground: true,
        minimized: false,
    };
    let sys_prompt = live_cua_system_instruction(&target_placeholder);
    let tools = cua_tool_declarations();

    // 3. Negotiate live SDP answer against the selected provider.
    let mut cuemesh_cleanup: Option<(dcc_skydive::cuemesh::Client, String)> = None;
    let (call_id, answer_sdp) = match &provider {
        RealtimeProvider::GeminiLive { api_key, model } => {
            dial_gemini_live(api_key, model, &sys_prompt, &tools, &offer).await?
        }
        RealtimeProvider::OpenAiRealtime { api_key, model } => {
            dial_openai_realtime(api_key, model, &sys_prompt, &tools, &offer).await?
        }
        RealtimeProvider::CueMeshCodex { .. } => {
            let host = Host::default();
            let (client, cid, sdp) = dial_cuemesh_codex(&host, &offer, &sys_prompt).await?;
            cuemesh_cleanup = Some((client, cid.clone()));
            (cid, sdp)
        }
    };

    // 4. Parse SDP video negotiation immediately (even before ICE completes).
    let answer_media_lines = sanitized_answer_media_lines(&answer_sdp);
    let negotiation = crate::webrtc_peer::parse_video_negotiation(&answer_sdp, offer_has_video);

    let (ice_connected, ice_error) = match peer.answer(answer_sdp).await {
        Ok(()) => (true, None),
        Err(err) => (false, Some(err.to_string())),
    };
    let dc_open = if ice_connected {
        peer.wait_data_channel_open(Duration::from_secs(6)).await
    } else {
        false
    };
    let mut h264_rtp_sent = false;
    if ice_connected && negotiation.accepted {
        peer.send_video_h264(&encoded.annex_b, Duration::from_millis(500))
            .await?;
        h264_rtp_sent = true;
    }

    if matches!(provider, RealtimeProvider::GeminiLive { .. }) && dc_open {
        let _ = peer
            .send_event(&json!({ "event_type": "interaction.complete" }))
            .await;
    }
    peer.close().await;
    if let Some((client, cid)) = cuemesh_cleanup {
        let _ = client.end_call(&cid, false).await;
    }

    let note = if ice_connected && negotiation.accepted && dc_open {
        "Tri-track WebRTC (Opus + H.264 42e01f video + DataChannel) connected and transmitted IDR frame.".into()
    } else if !ice_connected && negotiation.accepted {
        "Remote SDP accepted m=video H.264, but direct Rust UDP ICE was blocked on this network (Desktop WebView2 libwebrtc ICE-TCP/TURN or proxy TUN required).".into()
    } else if !ice_connected {
        "Remote SDP answered (m=video rejected / port 0) and direct Rust UDP ICE was blocked on this network; Desktop WebView2 fallback handles audio+DataChannel.".into()
    } else if dc_open {
        "WebRTC audio + DataChannel connected, but remote SDP rejected m=video (port 0); DataChannel JPEG keyframes or Gemini Live WebRTC recommended for live video.".into()
    } else {
        "WebRTC connected, DataChannel did not reach open state within 6s.".into()
    };

    Ok(WebRtcVideoProbeReport {
        provider: provider.name().into(),
        model: provider.model().into(),
        offer_has_audio,
        offer_has_video,
        offer_has_datachannel,
        data_channel_label: peer.data_channel_label().to_owned(),
        video_negotiation: negotiation,
        answer_media_lines,
        ice_connected,
        ice_error,
        data_channel_open: dc_open,
        h264_width: encoded.width,
        h264_height: encoded.height,
        h264_idr_bytes: encoded.annex_b.len(),
        h264_encode_ms: encoded.encode_ms,
        h264_rtp_sent,
        datachannel_jpeg_bytes: dc_jpeg.len(),
        call_id,
        note,
    })
}

async fn capture_probe_frame(
    target_binding: Option<(u32, u64)>,
) -> Result<(Vec<u8>, u32, u32, [i32; 4])> {
    #[cfg(windows)]
    if let Some((pid, hwnd)) = target_binding {
        return tokio::task::spawn_blocking(move || -> Result<_> {
            let cfg = dcc_cua_sdk::native::NativeSessionConfig {
                enable_human_takeover_hook: false,
                enable_persistent_wgc: true,
                ..Default::default()
            };
            let mut sess = dcc_cua_sdk::native::NativeSession::open(pid, hwnd, cfg)
                .map_err(|e| anyhow!("{e}"))?;
            let frame = sess.grab_frame(200).map_err(|e| anyhow!("{e}"))?;
            Ok((
                (*frame.bgra).clone(),
                frame.width,
                frame.height,
                frame.bounds,
            ))
        })
        .await?;
    }
    let _ = target_binding;
    let (w, h) = (960u32, 540u32);
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            bgra[i] = (x % 256) as u8;
            bgra[i + 1] = (y % 256) as u8;
            bgra[i + 2] = ((x + y) % 256) as u8;
            bgra[i + 3] = 255;
        }
    }
    Ok((bgra, w, h, [0, 0, w as i32, h as i32]))
}

/// Run a full live tri-track WebRTC video + audio + DataChannel Computer Use
/// session bound to `target`.
///
/// - Streams live WGC screen frames as H.264 (`42e01f`) over `m=video` RTP
///   (falling back to `< 45 KiB` DataChannel JPEG frames if remote rejects `m=video`).
/// - Streams live microphone Opus audio and plays remote Opus audio.
/// - Dispatches incoming DataChannel `function_call` events directly through
///   in-process `dcc-cua-sdk` + 60fps `GuideKit` GPU overlay and returns
///   `function_result` immediately over the same DataChannel.
pub async fn run_live_video_session(
    call: crate::voice::LiveVideoCall,
    mut mode: watch::Receiver<Mode>,
    emit: &Emit,
    output_muted: Arc<AtomicBool>,
) -> Result<()> {
    let crate::voice::LiveVideoCall {
        provider,
        host,
        target,
        device,
        initial_prompt,
    } = call;

    // For Gemini Live, prefer direct bidirectional Live Interactions WebSocket
    // (`WSS /v1beta/interactions/live`) which streams continuous adaptive 2 FPS
    // video (`input.video.append`) + 16 kHz PCM audio (app loopback + mic) +
    // sub-second `function_call` tools over standard TLS port 443 with zero
    // UDP/ICE NAT traversal failures.
    if let RealtimeProvider::GeminiLive {
        ref api_key,
        ref model,
    } = provider
    {
        return run_gemini_live_ws_session(
            api_key.clone(),
            model.clone(),
            target,
            device,
            initial_prompt,
            mode,
            emit,
            output_muted,
        )
        .await;
    }

    let host = &host;
    let mut lease = Lease::start(target.clone(), Scope::Computer).await?;
    let peer_cfg = match &provider {
        RealtimeProvider::GeminiLive { .. } => PeerConfig::gemini_live_video(),
        RealtimeProvider::OpenAiRealtime { .. } | RealtimeProvider::CueMeshCodex { .. } => {
            PeerConfig::openai_realtime_video()
        }
    };
    let mut peer = Peer::new_with_config(peer_cfg).await?;
    let offer = peer.offer().await?;
    let sys_prompt = live_cua_system_instruction(&target);
    let tools = cua_tool_declarations();

    emit(json!({
        "op": "status",
        "message": format!("WebRTC Video ({}) connecting…", provider.model())
    }));

    let mut cuemesh_cleanup: Option<(dcc_skydive::cuemesh::Client, String)> = None;
    let (_call_id, answer_sdp) = match &provider {
        RealtimeProvider::GeminiLive { api_key, model } => {
            dial_gemini_live(api_key, model, &sys_prompt, &tools, &offer).await?
        }
        RealtimeProvider::OpenAiRealtime { api_key, model } => {
            dial_openai_realtime(api_key, model, &sys_prompt, &tools, &offer).await?
        }
        RealtimeProvider::CueMeshCodex { .. } => {
            let (client, cid, sdp) = dial_cuemesh_codex(host, &offer, &sys_prompt).await?;
            cuemesh_cleanup = Some((client, cid.clone()));
            (cid, sdp)
        }
    };

    peer.answer(answer_sdp).await?;
    let dc_open = peer.wait_data_channel_open(Duration::from_secs(8)).await;
    ensure!(dc_open, "WebRTC DataChannel failed to open");

    let video_accepted = peer.video_accepted();
    emit(json!({
        "op": "status",
        "message": if video_accepted {
            format!("WebRTC H.264 + {} live ({})", peer.data_channel_label(), provider.model())
        } else {
            format!("WebRTC {} live (DataChannel video fallback)", peer.data_channel_label())
        }
    }));

    // Register tools over OpenAI `oai-events` DataChannel if needed.
    if matches!(provider, RealtimeProvider::OpenAiRealtime { .. }) {
        let _ = peer
            .send_event(&json!({
                "type": "session.update",
                "session": {
                    "instructions": sys_prompt,
                    "tools": tools,
                    "tool_choice": "auto",
                }
            }))
            .await;
    }

    // Optional initial text directive over DataChannel (`gemini-live-1` or OpenAI).
    if let Some(prompt) = initial_prompt.filter(|s| !s.trim().is_empty()) {
        match &provider {
            RealtimeProvider::GeminiLive { model, .. } if !model.contains("duplex") => {
                let _ = peer
                    .send_event(&json!({
                        "event_type": "input",
                        "content": [{ "type": "text", "text": prompt }],
                        "mode": "immediate",
                    }))
                    .await;
            }
            RealtimeProvider::OpenAiRealtime { .. } | RealtimeProvider::CueMeshCodex { .. } => {
                let _ = peer
                    .send_event(&json!({
                        "type": "conversation.item.create",
                        "item": {
                            "type": "message",
                            "role": "user",
                            "content": [{ "type": "input_text", "text": prompt }],
                        }
                    }))
                    .await;
                let _ = peer.send_event(&json!({ "type": "response.create" })).await;
            }
            _ => {}
        }
    }

    let mut capture = Capture::open(&device).ok();
    let speaker_focus = crate::voice::shared_speaker_focus();
    let mut speaker = Speaker::open(output_muted.clone()).ok();
    let mut encoder = ScreenH264Encoder::new(ScreenVideoConfig::default())?;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut last_fence = FrameFence::default();
    let mut video_tick = tokio::time::interval(Duration::from_millis(500));
    video_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    #[cfg_attr(not(windows), allow(unused_mut, unused_variables))]
    let mut last_video_sent = Instant::now() - Duration::from_secs(2);
    let mut muted = matches!(*mode.borrow(), Mode::Mute);
    let mut control_interrupted = false;
    lease.reset_human_interrupt();

    let result: Result<()> = async {
        loop {
            tokio::select! {
                biased;
                change = mode.changed() => {
                    if change.is_err() { break; }
                    let next_mode = *mode.borrow_and_update();
                    match next_mode {
                        Mode::Stop | Mode::Hangup => break,
                        Mode::Mute => muted = true,
                        Mode::Listen => {
                            muted = false;
                            control_interrupted = false;
                        }
                        Mode::Quiet => {
                            speaker = None;
                            while peer.audio.try_recv().is_ok() {}
                        }
                        Mode::Interrupt => {
                            control_interrupted = true;
                            speaker = None;
                            while peer.audio.try_recv().is_ok() {}
                            if peer.data_channel_open()
                                && !matches!(provider, RealtimeProvider::GeminiLive { .. })
                            {
                                let _ = peer.send_event(&json!({ "type": "response.cancel" })).await;
                            }
                        }
                        Mode::Release => (),
                    }
                }
                _ = video_tick.tick() => {
                    if peer.disconnected() {
                        bail!("WebRTC video session disconnected");
                    }
                    if lease.human_interrupted() {
                        emit(json!({"op":"status","message":"Paused: human mouse/Esc takeover detected"}));
                        break;
                    }
                    #[cfg(windows)]
                    if let Ok(frame) = lease.grab_native_frame_passive(80).await {
                        let force_idr = last_fence.frame_id == 0;
                        if let Ok(encoded) = encoder.encode_bgra(
                            &frame.bgra,
                            frame.width,
                            frame.height,
                            frame.bounds,
                            force_idr,
                        ) {
                            let due = encoded.changed
                                || encoded.is_keyframe
                                || force_idr
                                || last_video_sent.elapsed() >= Duration::from_secs(1);
                            if video_accepted {
                                // Send every H.264 access unit emitted by the stateful encoder
                                // so subsequent interframes never lose reference frames.
                                last_fence = encoded.fence;
                                let dur = last_video_sent
                                    .elapsed()
                                    .clamp(Duration::from_millis(100), Duration::from_secs(1));
                                let _ = peer.send_video_h264(&encoded.annex_b, dur).await;
                                last_video_sent = Instant::now();
                            } else if due
                                && matches!(provider, RealtimeProvider::GeminiLive { .. })
                                && let Ok(jpg) = encode_datachannel_jpeg(
                                    &frame.bgra,
                                    frame.width,
                                    frame.height,
                                    DATACHANNEL_JPEG_MAX_BYTES,
                                )
                            {
                                last_fence = encoded.fence;
                                let _ = peer
                                    .send_event(&json!({
                                        "event_type": "input.video.append",
                                        "mime_type": "image/jpeg",
                                        "data": STANDARD.encode(&jpg),
                                    }))
                                    .await;
                                last_video_sent = Instant::now();
                            }
                        }
                    }
                }
                pcm = async {
                    match &mut capture {
                        Some(cap) => cap.frames.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(mut pcm) = pcm && !muted && pcm.len() == FRAME {
                        let _ = speaker_focus.gate_live_frame(&mut pcm, crate::webrtc_peer::RATE);
                        let _ = peer.send(&pcm).await;
                    }
                }
                audio_out = peer.audio.recv() => {
                    if let Some(pcm) = audio_out
                        && !output_muted.load(Ordering::Acquire)
                        && let Some(ref spk) = speaker
                    {
                        let _ = spk.queue.try_send(pcm);
                    }
                }
                dc_raw = peer.data.recv() => {
                    let Some(raw) = dc_raw else { break; };
                    if control_interrupted {
                        continue;
                    }
                    let Ok(evt) = serde_json::from_str::<Value>(&raw) else { continue; };
                    if handle_datachannel_event(
                        &provider,
                        &evt,
                        &mut lease,
                        &peer,
                        &mut encoder,
                        &last_fence,
                        emit,
                    ).await? {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
    .await;

    if matches!(provider, RealtimeProvider::GeminiLive { .. }) && peer.data_channel_open() {
        let _ = peer
            .send_event(&json!({ "event_type": "interaction.complete" }))
            .await;
    }
    peer.close().await;
    let _ = lease.stop().await;
    if let Some((client, cid)) = cuemesh_cleanup {
        let _ = client.end_call(&cid, false).await;
    }
    result
}

/// True continuous bidirectional video + audio + function-calling Computer Use
/// over Gemini Live Interactions WebSocket (`WSS /v1beta/interactions/live`).
///
/// Streams live WGC window frames (`input.video.append` at adaptive 2 FPS) and
/// continuous 16 kHz PCM audio (WASAPI app loopback + Speaker-Focus-gated mic)
/// while dispatching incoming `function_call` actions directly in-process via
/// `dcc-cua-sdk` + 60 fps `GuideKit` overlay with sub-second reaction latency.
#[allow(clippy::too_many_arguments)]
pub async fn run_gemini_live_ws_session(
    api_key: String,
    model: String,
    target: Target,
    device: String,
    initial_prompt: Option<String>,
    mut mode: watch::Receiver<Mode>,
    emit: &Emit,
    output_muted: Arc<AtomicBool>,
) -> Result<()> {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Message, client::IntoClientRequest, http::HeaderValue},
    };

    let mut lease = Lease::start(target.clone(), Scope::Computer).await?;
    let sys_prompt = live_cua_system_instruction(&target);
    let tools = cua_tool_declarations();
    let is_duplex = model.contains("duplex");
    let thinking_level = "low";
    #[cfg(windows)]
    const WS_JPEG_MAX_BYTES: usize = 110 * 1024;

    emit(json!({
        "op": "status",
        "message": format!("Live Video Stream ({model}) connecting…")
    }));

    // Create the Live Interaction over REST first (proven reliable across
    // Windows system proxies), then attach over WSS with `interaction.connect`.
    let http = http_client()?;
    let create_body = json!({
        "model": model,
        "store": false,
        "system_instruction": sys_prompt,
        "tools": tools,
        "generation_config": {
            "thinking_level": thinking_level,
            "audio_config": {
                "input_stream": "audio/pcm;rate=16000"
            },
            "speech_config": [{ "voice": "Fola", "language": "zh-CN" }],
        }
    });
    let create_resp = http
        .post(format!("{GEMINI_API_BASE}/interactions"))
        .header("x-goog-api-key", &api_key)
        .json(&create_body)
        .send()
        .await
        .context("POST Gemini Live /v1beta/interactions")?;
    let create_status = create_resp.status();
    let create_text = create_resp.text().await.unwrap_or_default();
    ensure!(
        create_status.is_success(),
        "Gemini Live interactions.create failed ({create_status}): {}",
        crate::diag::preview(&create_text, 240)
    );
    let created: Value =
        serde_json::from_str(&create_text).context("parse Gemini Live interaction receipt")?;
    let interaction_id = created["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("Gemini Live response missing interaction `id`")?
        .to_owned();

    let mut req = GEMINI_LIVE_WS_URL
        .into_client_request()
        .context("build Gemini Live WebSocket request")?;
    req.headers_mut().insert(
        "x-goog-api-key",
        HeaderValue::from_str(&api_key).context("invalid GEMINI_API_KEY header")?,
    );

    let (ws_stream, _) = match connect_async(req).await {
        Ok(pair) => pair,
        Err(err) => {
            crate::diag::record(
                "realtime_cua.ws_connect_failed",
                json!({"error": err.to_string(), "model": model}),
            );
            return Err(err).context("connect Gemini Live Interactions WebSocket");
        }
    };
    let (mut ws_tx, mut ws_rx) = ws_stream.split();

    let connect_msg = json!({
        "event_type": "interaction.connect",
        "id": interaction_id,
    });
    ws_tx
        .send(Message::Text(connect_msg.to_string().into()))
        .await
        .context("send Gemini Live interaction.connect")?;

    // Helper to extract UTF-8 JSON from either Text or Binary WebSocket frames
    // (Gemini Live commonly sends JSON server events inside Binary WS frames).
    let ws_json_text = |msg: Message| -> Option<String> {
        match msg {
            Message::Text(txt) => Some(txt.to_string()),
            Message::Binary(bin) => String::from_utf8(bin.to_vec()).ok(),
            _ => None,
        }
    };

    // Wait briefly for `interaction.connected` / `interaction.created` before streaming media.
    let handshake_deadline = Instant::now() + Duration::from_secs(12);
    let mut connected = false;
    while Instant::now() < handshake_deadline {
        let remaining = handshake_deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(remaining, ws_rx.next()).await {
            Ok(Some(Ok(Message::Close(frame)))) => {
                crate::diag::record(
                    "realtime_cua.ws_error",
                    json!({"stage": "handshake_close", "frame": format!("{frame:?}")}),
                );
                bail!("Gemini Live WS closed during handshake: {frame:?}");
            }
            Ok(Some(Ok(msg))) => {
                if let Some(txt) = ws_json_text(msg)
                    && let Ok(evt) = serde_json::from_str::<Value>(&txt)
                {
                    match evt["event_type"].as_str() {
                        Some("interaction.created" | "interaction.connected") => {
                            connected = true;
                            break;
                        }
                        Some("error") => {
                            let msg = evt["error"]["message"]
                                .as_str()
                                .unwrap_or("Gemini Live handshake error");
                            crate::diag::record(
                                "realtime_cua.ws_error",
                                json!({"stage": "handshake", "raw": crate::diag::preview(&txt, 240)}),
                            );
                            bail!("Gemini Live WS error: {msg}");
                        }
                        other => {
                            crate::diag::record(
                                "realtime_cua.ws_handshake_event",
                                json!({"event_type": other, "raw": crate::diag::preview(&txt, 200)}),
                            );
                        }
                    }
                }
            }
            Ok(None) => {
                bail!("Gemini Live WS closed during handshake");
            }
            Ok(Some(Err(err))) => {
                crate::diag::record(
                    "realtime_cua.ws_error",
                    json!({"stage": "handshake_err", "error": err.to_string()}),
                );
                bail!("Gemini Live WS handshake failed: {err}");
            }
            Err(_) => {
                crate::diag::record(
                    "realtime_cua.ws_error",
                    json!({"stage": "handshake_timeout"}),
                );
                bail!("Gemini Live WS handshake timed out");
            }
        }
    }
    ensure!(connected, "Gemini Live WS did not acknowledge connection");

    crate::diag::record(
        "realtime_cua.ws_connected",
        json!({"model": model, "thinking_level": thinking_level, "app": target.app_name}),
    );
    emit(json!({
        "op": "status",
        "message": format!("Live Video + Audio Stream active ({model})")
    }));

    // Capture initial WGC frame immediately and send it ahead of the opening directive
    // so the model already sees frame 0 before reasoning on the prompt.
    let mut encoder = ScreenH264Encoder::new(ScreenVideoConfig::default())?;
    #[allow(unused_mut)]
    let mut last_fence = FrameFence::default();
    #[allow(unused_mut, unused_variables)]
    let mut last_frame_hash: Option<u64> = None;
    #[cfg(windows)]
    if let Ok(frame) = lease.grab_native_frame_passive(160).await
        && let Ok(jpg) =
            encode_datachannel_jpeg(&frame.bgra, frame.width, frame.height, WS_JPEG_MAX_BYTES)
    {
        last_frame_hash = Some(crate::webrtc_video::fast_frame_hash(
            &frame.bgra,
            frame.width as usize,
            frame.height as usize,
        ));
        last_fence = FrameFence {
            frame_id: 1,
            captured_at_ms: 0,
            bounds: frame.bounds,
            width: frame.width,
            height: frame.height,
        };
        let _ = ws_tx
            .send(Message::Text(
                json!({
                    "event_type": "input.video.append",
                    "mime_type": "image/jpeg",
                    "data": STANDARD.encode(&jpg),
                })
                .to_string()
                .into(),
            ))
            .await;
    }

    if let Some(prompt) = initial_prompt.filter(|s| !s.trim().is_empty())
        && !is_duplex
    {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = ws_tx
            .send(Message::Text(
                json!({
                    "event_type": "input",
                    "content": [{ "type": "text", "text": prompt }],
                    "mode": "immediate",
                })
                .to_string()
                .into(),
            ))
            .await;
    }

    // Start app loopback 16 kHz PCM tap (so Gemini hears melodies/speech natively!)
    // plus optional microphone capture gated by SpeakerFocusEngine.
    let (lb_tx, mut lb_rx) = tokio::sync::mpsc::channel::<Vec<f32>>(64);
    let _loopback = crate::loopback_audio::AppAudioListener::start_with_pcm_tap(
        Arc::new(AtomicBool::new(false)),
        Instant::now(),
        Some(lb_tx),
    );
    let mut capture = if device.is_empty() && crate::audio_io::disabled() {
        None
    } else {
        Capture::open(&device).ok()
    };
    let speaker_focus = crate::voice::shared_speaker_focus();
    let _ = output_muted;
    let mut audio_batch: Vec<f32> = Vec::with_capacity(3200);
    let mut video_tick = tokio::time::interval(Duration::from_millis(280));
    video_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    #[allow(unused_mut, unused_variables)]
    let mut last_video_sent = Instant::now();
    let mut muted = matches!(*mode.borrow(), Mode::Mute);
    let mut actions_total = 0usize;
    let mut logged_ws_events = 0usize;
    let session_started = Instant::now();
    let max_session = Duration::from_secs(180);
    lease.reset_human_interrupt();

    let result: Result<()> = async {
        loop {
            if session_started.elapsed() >= max_session {
                break;
            }
            tokio::select! {
                biased;
                change = mode.changed() => {
                    if change.is_err() { break; }
                    let next_mode = *mode.borrow_and_update();
                    match next_mode {
                        Mode::Stop | Mode::Hangup => break,
                        Mode::Mute => muted = true,
                        Mode::Listen => muted = false,
                        _ => {}
                    }
                }
                _ = video_tick.tick() => {
                    if lease.human_interrupted() {
                        emit(json!({"op":"status","message":"Paused: human mouse/Esc takeover detected"}));
                        break;
                    }
                    #[cfg(windows)]
                    if let Ok(frame) = lease.grab_native_frame_passive(60).await {
                        let hash = crate::webrtc_video::fast_frame_hash(
                            &frame.bgra,
                            frame.width as usize,
                            frame.height as usize,
                        );
                        let changed = last_frame_hash != Some(hash);
                        if (changed || last_video_sent.elapsed() >= Duration::from_secs(1))
                            && let Ok(jpg) = encode_datachannel_jpeg(
                                &frame.bgra,
                                frame.width,
                                frame.height,
                                WS_JPEG_MAX_BYTES,
                            )
                        {
                            last_frame_hash = Some(hash);
                            last_fence.frame_id = last_fence.frame_id.saturating_add(1);
                            last_fence.bounds = frame.bounds;
                            last_fence.width = frame.width;
                            last_fence.height = frame.height;
                            let _ = ws_tx
                                .send(Message::Text(
                                    json!({
                                        "event_type": "input.video.append",
                                        "mime_type": "image/jpeg",
                                        "data": STANDARD.encode(&jpg),
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                            last_video_sent = Instant::now();
                        }
                    }
                }
                lb_chunk = lb_rx.recv() => {
                    if let Some(chunk) = lb_chunk {
                        audio_batch.extend_from_slice(&chunk);
                        if audio_batch.len() >= 1600 {
                            let rms = (audio_batch.iter().map(|&s| s * s).sum::<f32>()
                                / audio_batch.len().max(1) as f32)
                                .sqrt();
                            if is_duplex || rms >= 0.0025 {
                                let pcm_bytes = encode_pcm16_le(&audio_batch);
                                let _ = ws_tx
                                    .send(Message::Text(
                                        json!({
                                            "event_type": "input.audio.append",
                                            "data": STANDARD.encode(&pcm_bytes),
                                        })
                                        .to_string()
                                        .into(),
                                    ))
                                    .await;
                            }
                            audio_batch.clear();
                        }
                    }
                }
                mic_chunk = async {
                    match &mut capture {
                        Some(cap) => cap.frames.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(mut pcm) = mic_chunk && !muted && pcm.len() == FRAME {
                        let _ = speaker_focus.gate_live_frame(&mut pcm, crate::webrtc_peer::RATE);
                        let pcm16k = crate::voice::speaker_focus::resample_to_16k(&pcm, crate::webrtc_peer::RATE);
                        audio_batch.extend_from_slice(&pcm16k);
                        if audio_batch.len() >= 1600 {
                            let pcm_bytes = encode_pcm16_le(&audio_batch);
                            audio_batch.clear();
                            let _ = ws_tx
                                .send(Message::Text(
                                    json!({
                                        "event_type": "input.audio.append",
                                        "data": STANDARD.encode(&pcm_bytes),
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                        }
                    }
                }
                incoming = ws_rx.next() => {
                    let Some(frame_res) = incoming else { break; };
                    match frame_res {
                        Ok(Message::Ping(payload)) => {
                            let _ = ws_tx.send(Message::Pong(payload)).await;
                        }
                        Ok(Message::Close(_)) => break,
                        Ok(msg) => {
                            let Some(txt) = ws_json_text(msg) else { continue; };
                            let Ok(evt) = serde_json::from_str::<Value>(&txt) else { continue; };
                            let ev_kind = evt["event_type"].as_str();
                            if logged_ws_events < 25 && ev_kind != Some("output.audio.append") {
                                logged_ws_events += 1;
                                crate::diag::record(
                                    "realtime_cua.ws_event",
                                    json!({
                                        "event_type": ev_kind,
                                        "raw": crate::diag::preview(&txt, 220),
                                    }),
                                );
                            }
                            match ev_kind {
                                Some("function_call") => {
                                    let call_id = evt["call_id"].as_str().unwrap_or_default();
                                    let name = evt["name"].as_str().unwrap_or_default();
                                    let args = &evt["arguments"];
                                    let (is_error, payload, finished) = execute_tool_call(
                                        name,
                                        args,
                                        &mut lease,
                                        &last_fence,
                                        emit,
                                    )
                                    .await;
                                    actions_total += 1;
                                    encoder.force_next_keyframe();
                                    // Immediately push fresh post-action frame before function_result
                                    // so the model sees the exact live state on the next token!
                                    #[cfg(windows)]
                                    if let Ok(post) = lease.grab_native_frame_passive(60).await
                                        && let Ok(jpg) = encode_datachannel_jpeg(
                                            &post.bgra,
                                            post.width,
                                            post.height,
                                            WS_JPEG_MAX_BYTES,
                                        )
                                    {
                                        last_fence.frame_id = last_fence.frame_id.saturating_add(1);
                                        last_fence.bounds = post.bounds;
                                        let _ = ws_tx
                                            .send(Message::Text(
                                                json!({
                                                    "event_type": "input.video.append",
                                                    "mime_type": "image/jpeg",
                                                    "data": STANDARD.encode(&jpg),
                                                })
                                                .to_string()
                                                .into(),
                                            ))
                                            .await;
                                        last_video_sent = Instant::now();
                                    }
                                    let reply = gemini_function_result_event(
                                        call_id,
                                        name,
                                        is_error,
                                        payload,
                                    );
                                    let _ = ws_tx.send(Message::Text(reply.to_string().into())).await;
                                    if finished {
                                        break;
                                    }
                                }
                                Some("output.transcript.delta" | "output.transcript.stop") => {
                                    if let Some(text) = evt["text"].as_str().filter(|s| !s.is_empty()) {
                                        let source = evt["source"].as_str().unwrap_or("model");
                                        emit(json!({
                                            "op": if source == "user" { "transcript" } else { "assistant" },
                                            "message": text,
                                        }));
                                    }
                                }
                                Some("error") => {
                                    let msg = evt["error"]["message"].as_str().unwrap_or("unknown");
                                    crate::diag::record("realtime_cua.ws_error", json!({"error": msg}));
                                    emit(json!({"op":"warning","message":format!("Live stream error: {msg}")}));
                                }
                                Some("interaction.completed" | "interaction.cancelled") => break,
                                _ => {}
                            }
                        }
                        Err(err) => bail!("Gemini Live WS read error: {err}"),
                    }
                }
            }
        }
        Ok(())
    }
    .await;

    let _ = ws_tx
        .send(Message::Text(
            json!({ "event_type": "interaction.complete" })
                .to_string()
                .into(),
        ))
        .await;
    let _ = ws_tx.close().await;
    let _ = lease.stop().await;
    crate::diag::record(
        "realtime_cua.ws_ended",
        json!({"actions": actions_total, "elapsed_ms": session_started.elapsed().as_millis()}),
    );
    result
}

/// Process one incoming DataChannel JSON event. Returns `Ok(true)` if the
/// session finished via `finish(...)`.
async fn handle_datachannel_event(
    provider: &RealtimeProvider,
    evt: &Value,
    lease: &mut Lease,
    peer: &Peer,
    encoder: &mut ScreenH264Encoder,
    last_fence: &FrameFence,
    emit: &Emit,
) -> Result<bool> {
    // 1. Gemini Live Interactions protocol (`event_type`)
    if let Some(kind) = evt["event_type"].as_str() {
        match kind {
            "function_call" => {
                let call_id = evt["call_id"].as_str().unwrap_or_default();
                let name = evt["name"].as_str().unwrap_or_default();
                let args = &evt["arguments"];
                let (is_error, payload, finished) =
                    execute_tool_call(name, args, lease, last_fence, emit).await;
                encoder.force_next_keyframe();
                let reply = gemini_function_result_event(call_id, name, is_error, payload);
                let _ = peer.send_event(&reply).await;
                return Ok(finished);
            }
            "output.transcript.delta" | "output.transcript.stop" => {
                if let Some(text) = evt["text"].as_str().filter(|s| !s.is_empty()) {
                    let source = evt["source"].as_str().unwrap_or("model");
                    emit(json!({
                        "op": if source == "user" { "transcript" } else { "assistant" },
                        "message": text,
                    }));
                }
            }
            "interaction.requires_reconnection" => {
                emit(json!({"op":"status","message":"Live session requested reconnection"}));
                return Ok(true);
            }
            "error" => {
                emit(json!({
                    "op": "status",
                    "message": format!("Live error: {}", evt["error"]["message"].as_str().unwrap_or("unknown"))
                }));
            }
            _ => {}
        }
        return Ok(false);
    }

    // 2. OpenAI Realtime / Codex protocol (`type`)
    if let Some(kind) = evt["type"].as_str() {
        match kind {
            "response.function_call_arguments.done" => {
                let call_id = evt["call_id"].as_str().unwrap_or_default();
                let name = evt["name"].as_str().unwrap_or_default();
                let args: Value = evt["arguments"]
                    .as_str()
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or_else(|| evt["arguments"].clone());
                let (_is_error, payload, finished) =
                    execute_tool_call(name, &args, lease, last_fence, emit).await;
                encoder.force_next_keyframe();
                if matches!(
                    provider,
                    RealtimeProvider::OpenAiRealtime { .. } | RealtimeProvider::CueMeshCodex { .. }
                ) {
                    let _ = peer
                        .send_event(&openai_function_result_event(call_id, &payload))
                        .await;
                    let _ = peer.send_event(&json!({ "type": "response.create" })).await;
                }
                return Ok(finished);
            }
            "response.output_audio_transcript.done" => {
                if let Some(text) = evt["transcript"].as_str().filter(|s| !s.is_empty()) {
                    emit(json!({"op": "assistant", "message": text}));
                }
            }
            _ => {}
        }
    }
    Ok(false)
}

async fn execute_tool_call(
    name: &str,
    args: &Value,
    lease: &mut Lease,
    last_fence: &FrameFence,
    emit: &Emit,
) -> (bool, Value, bool) {
    let cmd = match parse_tool_command(name, args) {
        Ok(c) => c,
        Err(err) => {
            return (
                true,
                json!({ "ok": false, "error": err.to_string() }),
                false,
            );
        }
    };

    if let ToolCommand::Finish { summary } = cmd {
        emit(json!({"op": "assistant", "message": summary}));
        return (
            false,
            json!({ "ok": true, "finished": true, "frame_id": last_fence.frame_id }),
            true,
        );
    }

    if let ToolCommand::Wait { ms } = cmd {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        return (
            false,
            json!({ "ok": true, "waited_ms": ms, "frame_id": last_fence.frame_id }),
            false,
        );
    }

    #[cfg(windows)]
    {
        use dcc_cua_sdk::native::{CoordinateSpace, NativeAction, WindowsPointerButton};

        struct PreparedAction {
            action: NativeAction,
            label: String,
            preview_pt: Option<[u16; 2]>,
            preview_stroke: Option<Vec<[u16; 2]>>,
        }

        let prepared = match cmd {
            ToolCommand::Click {
                x,
                y,
                button,
                count,
                label,
            } => {
                let btn = match button.as_str() {
                    "right" => WindowsPointerButton::Right,
                    "middle" => WindowsPointerButton::Middle,
                    _ => WindowsPointerButton::Left,
                };
                PreparedAction {
                    action: NativeAction::Click {
                        x,
                        y,
                        space: CoordinateSpace::Normalized1000,
                        button: Some(btn),
                        count: Some(count),
                        modifiers: Vec::new(),
                        pacing: None,
                    },
                    label,
                    preview_pt: Some([x as u16, y as u16]),
                    preview_stroke: None,
                }
            }
            ToolCommand::Drag {
                from,
                to,
                duration_ms,
                label,
            } => PreparedAction {
                action: NativeAction::Drag {
                    from_x: from[0],
                    from_y: from[1],
                    to_x: to[0],
                    to_y: to[1],
                    space: CoordinateSpace::Normalized1000,
                    button: Some(WindowsPointerButton::Left),
                    duration_ms,
                    modifiers: Vec::new(),
                    pacing: None,
                },
                label,
                preview_pt: None,
                preview_stroke: Some(vec![
                    [from[0] as u16, from[1] as u16],
                    [to[0] as u16, to[1] as u16],
                ]),
            },
            ToolCommand::Stroke {
                points,
                duration_ms,
                label,
            } => {
                let norm_pts: Vec<[u16; 2]> =
                    points.iter().map(|p| [p[0] as u16, p[1] as u16]).collect();
                PreparedAction {
                    action: NativeAction::Stroke {
                        points,
                        space: CoordinateSpace::Normalized1000,
                        button: Some(WindowsPointerButton::Left),
                        duration_ms,
                        modifiers: Vec::new(),
                        pacing: None,
                    },
                    label,
                    preview_pt: None,
                    preview_stroke: Some(norm_pts),
                }
            }
            ToolCommand::TypeText { text, label } => PreparedAction {
                action: NativeAction::TypeText {
                    text,
                    cadence: None,
                },
                label,
                preview_pt: None,
                preview_stroke: None,
            },
            ToolCommand::Keypress { keys, label } => PreparedAction {
                action: NativeAction::Keypress {
                    keys,
                    duration_ms: None,
                },
                label,
                preview_pt: None,
                preview_stroke: None,
            },
            ToolCommand::Scroll {
                x,
                y,
                delta_x,
                delta_y,
                label,
            } => PreparedAction {
                action: NativeAction::Scroll {
                    x,
                    y,
                    space: CoordinateSpace::Normalized1000,
                    delta_x,
                    delta_y,
                    modifiers: Vec::new(),
                    pacing: None,
                },
                label,
                preview_pt: Some([x as u16, y as u16]),
                preview_stroke: None,
            },
            ToolCommand::Wait { .. } | ToolCommand::Finish { .. } => unreachable!(),
        };

        if let Some(overlay) = lease.guide_overlay() {
            overlay.show_preview(
                last_fence.bounds,
                name,
                &prepared.label,
                prepared.preview_pt,
                prepared.preview_stroke.as_deref(),
            );
        }
        let _ = cua::activate(&lease.target).await;
        match lease.execute_native_direct(prepared.action).await {
            Ok(res) => (
                false,
                json!({
                    "ok": res.ok,
                    "elapsed_ms": res.elapsed_ms,
                    "events_sent": res.events_sent,
                    "human_interrupted": res.human_interrupted,
                    "frame_id": last_fence.frame_id,
                }),
                false,
            ),
            Err(err) => (
                true,
                json!({
                    "ok": false,
                    "error": err.to_string(),
                    "frame_id": last_fence.frame_id,
                }),
                false,
            ),
        }
    }

    #[cfg(not(windows))]
    {
        let _ = (lease, last_fence, emit);
        (
            true,
            json!({ "ok": false, "error": "in-process native CUA execution requires Windows" }),
            false,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_declarations_cover_full_cua_primitives() {
        let tools = cua_tool_declarations();
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(
            names,
            vec![
                "click",
                "drag",
                "stroke",
                "type_text",
                "keypress",
                "scroll",
                "wait",
                "finish"
            ]
        );
    }

    #[test]
    fn parse_tool_command_clamps_normalized_coords_and_strokes() -> Result<()> {
        assert_eq!(
            parse_tool_command("click", &json!({"x": 1200, "y": -10, "button": "right"}))?,
            ToolCommand::Click {
                x: 999,
                y: 0,
                button: "right".into(),
                count: 1,
                label: "click".into(),
            }
        );
        let stroke = parse_tool_command(
            "stroke",
            &json!({"points": [{"x": 100, "y": 500}, {"x": 300, "y": 420}, {"x": 550, "y": 520}]}),
        )?;
        assert!(matches!(stroke, ToolCommand::Stroke { points, .. } if points.len() == 3));
        Ok(())
    }

    #[test]
    fn wire_function_result_events_match_gemini_and_openai_contracts() {
        let gem = gemini_function_result_event("c1", "click", false, json!({"ok": true}));
        assert_eq!(gem["event_type"], "function_result");
        assert_eq!(gem["call_id"], "c1");
        assert_eq!(gem["is_error"], false);

        let oai = openai_function_result_event("c2", &json!({"ok": true}));
        assert_eq!(oai["type"], "conversation.item.create");
        assert_eq!(oai["item"]["type"], "function_call_output");
        assert_eq!(oai["item"]["call_id"], "c2");
    }
}
