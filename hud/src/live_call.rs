//! CueMesh Live Call control-plane client.
//!
//! Mirrors the documented `/api/v1/live/*` contract: WebRTC SDP negotiation,
//! sequenced SSE events with `after` replay, separate interrupt and hangup,
//! final-only utterances, and fail-closed DCC target verification.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const LIVE_SESSIONS_PATH: &str = "/api/v1/live/sessions";
pub const LIVE_DCC_SESSIONS_PATH: &str = "/api/v1/live/dcc-sessions";
pub const LIVE_CONFIG_PATH: &str = "/api/v1/live/config";
/// Read-only turn: CueMesh must answer without dispatching DCC input.
pub const READ_ONLY_PERMISSION_MODE: &str = "read-only";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DccTarget {
    pub app: String,
    pub instance_id: String,
    pub pid: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NegotiatedCall {
    pub call_id: String,
    pub session_id: String,
    pub sdp: String,
    pub events_url: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub dcc_target: Option<Value>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct LiveEvent {
    pub seq: u64,
    pub event: String,
    #[serde(default)]
    pub data: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct InterruptReceipt {
    pub accepted: bool,
    pub interrupted: bool,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub transport: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HangupReceipt {
    pub closed: bool,
    #[allow(dead_code)]
    pub call_id: String,
}

#[derive(Clone, Debug)]
pub enum LiveError {
    Http(String),
    InvalidResponse(String),
    TargetMismatch(String),
}

impl std::fmt::Display for LiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(msg) | Self::InvalidResponse(msg) | Self::TargetMismatch(msg) => {
                write!(f, "{msg}")
            }
        }
    }
}

/// Minimal HTTP transport boundary so integration tests can use a real local
/// loopback CueMesh service without pulling the whole SDK binary into `hud`.
pub trait LiveTransport: Send + Sync {
    fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, LiveError>;
    fn sse_events(&self, path: &str, after: u64) -> Result<Vec<LiveEvent>, LiveError>;
}

#[derive(Clone)]
pub struct LiveCallClient {
    transport: Arc<dyn LiveTransport>,
}

impl std::fmt::Debug for LiveCallClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveCallClient").finish_non_exhaustive()
    }
}

impl LiveCallClient {
    pub fn new(transport: Arc<dyn LiveTransport>) -> Self {
        Self { transport }
    }

    pub fn negotiate(
        &self,
        sdp: &str,
        session_id: Option<&str>,
        dcc_target: Option<&DccTarget>,
    ) -> Result<NegotiatedCall, LiveError> {
        if !sdp.trim().starts_with("v=") {
            return Err(LiveError::InvalidResponse(
                "offer SDP must start with v=".to_string(),
            ));
        }
        let (path, payload) = match dcc_target {
            Some(target) => (
                LIVE_DCC_SESSIONS_PATH,
                json!({
                    "sdp": sdp,
                    "dccTarget": target,
                    "permissionMode": READ_ONLY_PERMISSION_MODE,
                    "replaceExisting": true,
                }),
            ),
            None => (
                LIVE_SESSIONS_PATH,
                json!({
                    "sdp": sdp,
                    "permissionMode": READ_ONLY_PERMISSION_MODE,
                    "replaceExisting": true,
                }),
            ),
        };
        // Omit sessionId so CueMesh creates a fresh dedicated voice conversation
        // instead of reusing an unrelated default session.
        let _ = session_id;
        let value = self.transport.request("POST", path, Some(payload))?;
        let call: NegotiatedCall = serde_json::from_value(value)
            .map_err(|e| LiveError::InvalidResponse(format!("invalid call receipt: {e}")))?;
        if !call.sdp.trim().starts_with("v=") {
            return Err(LiveError::InvalidResponse(
                "answer SDP is empty or malformed".to_string(),
            ));
        }
        if call.call_id.is_empty() || call.session_id.is_empty() || call.events_url.is_empty() {
            return Err(LiveError::InvalidResponse(
                "call receipt missing callId, sessionId or eventsUrl".to_string(),
            ));
        }
        if let Some(expected) = dcc_target {
            let Some(returned) = call.dcc_target.as_ref() else {
                return Err(LiveError::TargetMismatch(
                    "DCC-bound call did not return dccTarget".to_string(),
                ));
            };
            let app = returned.get("app").and_then(Value::as_str);
            let instance_id = returned.get("instanceId").and_then(Value::as_str);
            let pid = returned.get("pid").and_then(Value::as_u64);
            if app != Some(expected.app.as_str())
                || instance_id != Some(expected.instance_id.as_str())
                || pid != Some(expected.pid as u64)
            {
                return Err(LiveError::TargetMismatch(
                    "returned DCC target differs from selection".to_string(),
                ));
            }
        }
        Ok(call)
    }

    pub fn config(&self) -> Result<Value, LiveError> {
        self.transport.request("GET", LIVE_CONFIG_PATH, None)
    }

    pub fn submit_utterance(
        &self,
        call_id: &str,
        utterance_id: &str,
        text: &str,
        final_transcript: bool,
    ) -> Result<Value, LiveError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(LiveError::InvalidResponse(
                "final transcript must not be empty".to_string(),
            ));
        }
        self.transport.request(
            "POST",
            &format!("{LIVE_SESSIONS_PATH}/{call_id}/utterances"),
            Some(json!({
                "text": text,
                "utteranceId": utterance_id,
                "final": final_transcript,
                "permissionMode": READ_ONLY_PERMISSION_MODE,
            })),
        )
    }

    /// Cancel the active backend turn while keeping the WebRTC transport alive.
    pub fn interrupt(&self, call_id: &str) -> Result<InterruptReceipt, LiveError> {
        let value = self.transport.request(
            "POST",
            &format!("{LIVE_SESSIONS_PATH}/{call_id}/interrupt"),
            None,
        )?;
        serde_json::from_value(value)
            .map_err(|e| LiveError::InvalidResponse(format!("invalid interrupt receipt: {e}")))
    }

    /// Hang up and close the call.
    pub fn hangup(&self, call_id: &str) -> Result<HangupReceipt, LiveError> {
        let value = self.transport.request(
            "DELETE",
            &format!("{LIVE_SESSIONS_PATH}/{call_id}"),
            None,
        )?;
        serde_json::from_value(value)
            .map_err(|e| LiveError::InvalidResponse(format!("invalid hangup receipt: {e}")))
    }

    pub fn events(&self, events_url: &str, after: u64) -> Result<Vec<LiveEvent>, LiveError> {
        self.transport.sse_events(events_url, after)
    }
}

/// Parses CueMesh's `text/event-stream` wire format (`id:` + `event:` + `data:`).
pub fn parse_sse_frames(raw: &str) -> Vec<LiveEvent> {
    let mut events = Vec::new();
    let mut seq = None;
    let mut name = None;
    let mut data = String::new();
    for line in raw.lines() {
        if line.is_empty() {
            if let (Some(seq), Some(event)) = (seq.take(), name.take())
                && let Ok(value) = serde_json::from_str::<Value>(data.trim())
            {
                events.push(LiveEvent {
                    seq,
                    event,
                    data: value,
                });
            }
            data.clear();
            continue;
        }
        if let Some(rest) = line.strip_prefix("id:") {
            seq = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("event:") {
            name = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.trim_start());
        }
    }
    if let (Some(seq), Some(event)) = (seq, name)
        && let Ok(value) = serde_json::from_str::<Value>(data.trim())
    {
        events.push(LiveEvent {
            seq,
            event,
            data: value,
        });
    }
    events
}

/// Compute local RMS amplitude from 16-bit PCM samples (`0.0..=1.0`).
pub fn pcm16_rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples
        .iter()
        .map(|s| {
            let v = *s as f64 / 32768.0;
            v * v
        })
        .sum();
    (sum / samples.len() as f64).sqrt().clamp(0.0, 1.0) as f32
}

/// Bounded amplitude envelope for orb deformation; never synthesizes activity.
#[derive(Clone, Debug)]
pub struct AmplitudeEnvelope {
    value: f32,
    attack: f32,
    release: f32,
}

impl Default for AmplitudeEnvelope {
    fn default() -> Self {
        Self {
            value: 0.0,
            attack: 0.55,
            release: 0.22,
        }
    }
}

impl AmplitudeEnvelope {
    pub fn update(&mut self, measured: f32, dt_secs: f32) -> f32 {
        let measured = measured.clamp(0.0, 1.0);
        let rate = if measured >= self.value {
            self.attack
        } else {
            self.release
        };
        let alpha = (1.0 - (-dt_secs * rate * 12.0).exp()).clamp(0.0, 1.0);
        self.value += (measured - self.value) * alpha;
        if self.value < 0.002 {
            self.value = 0.0;
        }
        self.value
    }

    pub fn value(&self) -> f32 {
        self.value
    }

    pub fn reset(&mut self) {
        self.value = 0.0;
    }
}

/// Monotonic sequence filter for SSE replay and live frames.
#[derive(Clone, Debug, Default)]
pub struct EventCursor {
    last_seq: Arc<Mutex<u64>>,
}

impl EventCursor {
    pub fn accept(&self, event: &LiveEvent) -> bool {
        let Ok(mut last) = self.last_seq.lock() else {
            return false;
        };
        if event.seq <= *last {
            return false;
        }
        *last = event.seq;
        true
    }

    pub fn after(&self) -> u64 {
        self.last_seq.lock().map(|v| *v).unwrap_or(0)
    }
}

pub fn http_timeout() -> Duration {
    Duration::from_secs(8)
}

/// Real HTTP transport to a host-owned CueMesh service.
///
/// Origin and optional bearer token are supplied by the host process; raw
/// credentials never enter the WebView, SDP, or event payloads.
pub struct HttpLiveTransport {
    base: String,
    token: Option<String>,
    client: reqwest::blocking::Client,
}

impl HttpLiveTransport {
    pub fn new(base: String, token: Option<String>) -> Result<Self, LiveError> {
        let base = base.trim_end_matches('/').to_string();
        if !base.starts_with("http://127.0.0.1:") && !base.starts_with("http://localhost:") {
            return Err(LiveError::InvalidResponse(
                "live call origin must be local loopback".to_string(),
            ));
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(http_timeout())
            .no_proxy()
            .build()
            .map_err(|e| LiveError::Http(e.to_string()))?;
        Ok(Self { base, token, client })
    }

    fn apply_auth(&self, mut req: reqwest::blocking::RequestBuilder) -> reqwest::blocking::RequestBuilder {
        if let Some(token) = &self.token {
            req = req.bearer_auth(token);
        }
        req
    }
}

impl LiveTransport for HttpLiveTransport {
    fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, LiveError> {
        let url = format!("{}{}", self.base, path);
        let method = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|e| LiveError::Http(e.to_string()))?;
        let mut req = self.apply_auth(self.client.request(method, &url));
        if let Some(payload) = body {
            req = req.json(&payload);
        }
        let resp = req.send().map_err(|e| LiveError::Http(e.to_string()))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| LiveError::Http(e.to_string()))?;
        if !status.is_success() {
            return Err(LiveError::Http(format!("{status}: {text}")));
        }
        serde_json::from_str(&text)
            .map_err(|e| LiveError::InvalidResponse(format!("invalid JSON: {e}")))
    }

    fn sse_events(&self, path: &str, after: u64) -> Result<Vec<LiveEvent>, LiveError> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let url = format!("{}{}{sep}after={after}", self.base, path);
        let resp = self
            .apply_auth(self.client.get(&url))
            .send()
            .map_err(|e| LiveError::Http(e.to_string()))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| LiveError::Http(e.to_string()))?;
        if !status.is_success() {
            return Err(LiveError::Http(format!("{status}: {text}")));
        }
        Ok(parse_sse_frames(&text))
    }
}

/// Controlled local integration harness used by unit and integration tests.
#[cfg(test)]
pub mod test_server {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    #[derive(Default)]
    pub struct FakeCueMesh {
        seq: AtomicU64,
        events: Mutex<Vec<LiveEvent>>,
        calls: Mutex<Vec<Value>>,
        expected_target: Option<DccTarget>,
        dcc_route_only: bool,
    }

    impl FakeCueMesh {
        pub fn new(expected_target: Option<DccTarget>, dcc_route_only: bool) -> Arc<Self> {
            Arc::new(Self {
                expected_target,
                dcc_route_only,
                ..Self::default()
            })
        }

        fn emit(&self, event: &str, data: Value) {
            let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
            if let Ok(mut events) = self.events.lock() {
                events.push(LiveEvent {
                    seq,
                    event: event.to_string(),
                    data,
                });
            }
        }

        pub fn spawn(self: &Arc<Self>) -> (String, thread::JoinHandle<()>) {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            let addr = listener.local_addr().expect("local addr");
            let server = Arc::clone(self);
            let handle = thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let server = Arc::clone(&server);
                    thread::spawn(move || server.handle(stream));
                }
            });
            (format!("http://{addr}"), handle)
        }

        fn handle(&self, mut stream: TcpStream) {
            let mut reader = BufReader::new(match stream.try_clone() {
                Ok(c) => c,
                Err(_) => return,
            });
            let mut line = String::new();
            let mut request_line = String::new();
            let mut content_length = 0usize;
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                if line == "\r\n" || line == "\n" {
                    break;
                }
                if request_line.is_empty() {
                    request_line = line.trim().to_string();
                } else if let Some(value) = line
                    .to_ascii_lowercase()
                    .strip_prefix("content-length:")
                {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; content_length];
            if reader.read_exact(&mut body).is_err() {
                return;
            }
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let path = parts.next().unwrap_or("").to_string();
            let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let (status, content_type, response) = self.route(&method, &path, payload);
            let reason = if status.starts_with("2") {
                "OK"
            } else if status.starts_with("4") {
                "Bad Request"
            } else {
                "Error"
            };
            let header = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&response);
            let _ = stream.flush();
        }

        fn route(&self, method: &str, path: &str, payload: Value) -> (&'static str, &'static str, Vec<u8>) {
            if method == "GET"
                && path.starts_with("/api/v1/live/sessions/")
                && path.split('?').next().unwrap_or("").ends_with("/events")
            {
                let after: u64 = path
                    .rsplit("after=")
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let events: Vec<LiveEvent> = self
                    .events
                    .lock()
                    .map(|e| e.iter().filter(|x| x.seq > after).cloned().collect())
                    .unwrap_or_default();
                let mut out = String::new();
                for ev in events {
                    out.push_str(&format!(
                        "id: {}\nevent: {}\ndata: {}\n\n",
                        ev.seq,
                        ev.event,
                        ev.data
                    ));
                }
                return ("200", "text/event-stream", out.into_bytes());
            }
            if method == "POST" && (path == LIVE_SESSIONS_PATH || path == LIVE_DCC_SESSIONS_PATH) {
                if self.dcc_route_only && path != LIVE_DCC_SESSIONS_PATH {
                    return ("404", "application/json", br#"{"error":"dcc_target_required"}"#.to_vec());
                }
                let sdp = payload.get("sdp").and_then(Value::as_str).unwrap_or("");
                if !sdp.starts_with("v=") {
                    return ("400", "application/json", br#"{"error":"bad_offer"}"#.to_vec());
                }
                let target = if let Some(expected) = &self.expected_target {
                    let got = payload.get("dccTarget");
                    let valid = got.and_then(|t| t.get("app")).and_then(Value::as_str)
                        == Some(expected.app.as_str())
                        && got.and_then(|t| t.get("instanceId")).and_then(Value::as_str)
                            == Some(expected.instance_id.as_str())
                        && got.and_then(|t| t.get("pid")).and_then(Value::as_u64)
                            == Some(expected.pid as u64);
                    if !valid {
                        return ("409", "application/json", br#"{"error":"dcc_target_changed"}"#.to_vec());
                    }
                    Some(json!(expected))
                } else {
                    payload.get("dccTarget").cloned()
                };
                let call_id = "call-test-1";
                let session_id = payload
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("session-test-1")
                    .to_string();
                if let Ok(mut calls) = self.calls.lock() {
                    calls.push(payload.clone());
                }
                self.emit(
                    "live.connected",
                    json!({ "callId": call_id, "sessionId": session_id }),
                );
                let body = json!({
                    "callId": call_id,
                    "sessionId": session_id,
                    "sdp": "v=0\r\no=- 2 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n",
                    "eventsUrl": format!("/api/v1/live/sessions/{call_id}/events"),
                    "dccTarget": target,
                });
                return ("200", "application/json", body.to_string().into_bytes());
            }
            if method == "POST" && path.ends_with("/utterances") {
                let text = payload.get("text").and_then(Value::as_str).unwrap_or("");
                let final_flag = payload.get("final").and_then(Value::as_bool).unwrap_or(true);
                let utterance_id = payload.get("utteranceId").and_then(Value::as_str).unwrap_or("u1");
                if !final_flag {
                    self.emit(
                        "live.transcript.delta",
                        json!({ "role": "user", "delta": text, "utteranceId": utterance_id }),
                    );
                    return ("202", "application/json", br#"{"accepted":true,"buffered":true}"#.to_vec());
                }
                self.emit(
                    "live.transcript.done",
                    json!({ "role": "user", "text": text, "utteranceId": utterance_id }),
                );
                self.emit(
                    "live.reply.delta",
                    json!({ "role": "assistant", "runId": "run-1", "delta": "Reply" }),
                );
                self.emit(
                    "live.reply.done",
                    json!({ "role": "assistant", "runId": "run-1", "text": "Reply" }),
                );
                return ("200", "application/json", br#"{"accepted":true,"runId":"run-1"}"#.to_vec());
            }
            if method == "POST" && path.ends_with("/interrupt") {
                self.emit(
                    "live.interrupted",
                    json!({ "runId": "run-1", "reason": "client_interrupt", "transport": "client_managed" }),
                );
                self.emit(
                    "live.reply.done",
                    json!({ "role": "assistant", "runId": "run-1", "text": "Stopped", "cancelled": true }),
                );
                let body = json!({
                    "accepted": true,
                    "interrupted": true,
                    "runId": "run-1",
                    "transport": "client_managed",
                });
                return ("202", "application/json", body.to_string().into_bytes());
            }
            if method == "DELETE" && path.starts_with("/api/v1/live/sessions/") {
                self.emit("live.closed", json!({ "callId": "call-test-1", "reason": "client_hangup" }));
                let body = json!({ "closed": true, "callId": "call-test-1" });
                return ("200", "application/json", body.to_string().into_bytes());
            }
            ("404", "application/json", br#"{"error":"not_found"}"#.to_vec())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct LoopbackTransport {
        base: String,
    }

    impl LiveTransport for LoopbackTransport {
        fn request(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value, LiveError> {
            let url = format!("{}{}", self.base, path);
            let client = reqwest::blocking::Client::builder()
                .timeout(http_timeout())
                .build()
                .map_err(|e| LiveError::Http(e.to_string()))?;
            let mut req = client.request(
                reqwest::Method::from_bytes(method.as_bytes()).unwrap(),
                &url,
            );
            if let Some(payload) = body {
                req = req.json(&payload);
            }
            let resp = req.send().map_err(|e| LiveError::Http(e.to_string()))?;
            let status = resp.status();
            let text = resp.text().map_err(|e| LiveError::Http(e.to_string()))?;
            if !status.is_success() {
                return Err(LiveError::Http(format!("{status}: {text}")));
            }
            serde_json::from_str(&text)
                .map_err(|e| LiveError::InvalidResponse(format!("invalid JSON: {e}")))
        }

        fn sse_events(&self, path: &str, after: u64) -> Result<Vec<LiveEvent>, LiveError> {
            let sep = if path.contains('?') { '&' } else { '?' };
            let url = format!("{}{}{sep}after={after}", self.base, path);
            let client = reqwest::blocking::Client::builder()
                .timeout(http_timeout())
                .build()
                .map_err(|e| LiveError::Http(e.to_string()))?;
            let resp = client
                .get(&url)
                .send()
                .map_err(|e| LiveError::Http(e.to_string()))?;
            let status = resp.status();
            let text = resp.text().map_err(|e| LiveError::Http(e.to_string()))?;
            if !status.is_success() {
                return Err(LiveError::Http(format!("{status}: {text}")));
            }
            Ok(parse_sse_frames(&text))
        }
    }

    const VALID_OFFER: &str = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n";

    #[test]
    fn dcc_bound_call_negotiates_events_interrupt_and_separate_hangup() {
        let target = DccTarget {
            app: "blender".to_string(),
            instance_id: "blender-live".to_string(),
            pid: 712,
        };
        let (url, _handle) = test_server::FakeCueMesh::new(Some(target.clone()), true).spawn();
        let client = LiveCallClient::new(Arc::new(LoopbackTransport { base: url }));

        let err = client.negotiate(VALID_OFFER, None, None).unwrap_err();
        assert!(matches!(err, LiveError::Http(_)));
        let wrong = DccTarget {
            instance_id: "other".to_string(),
            ..target.clone()
        };
        assert!(matches!(
            client.negotiate(VALID_OFFER, None, Some(&wrong)),
            Err(LiveError::Http(_))
        ));

        let call = client
            .negotiate(VALID_OFFER, None, Some(&target))
            .expect("negotiate target-bound call");
        assert_eq!(call.session_id, "session-test-1");
        assert_eq!(call.dcc_target.as_ref().and_then(|v| v.get("app")).and_then(Value::as_str), Some("blender"));

        let cursor = EventCursor::default();
        let events = client.events(&call.events_url, cursor.after()).unwrap();
        assert!(
            events.iter().any(|e| e.event == "live.connected"),
            "events={events:?}"
        );
        assert_eq!(
            events.iter().filter(|e| cursor.accept(e)).count(),
            1,
            "events={events:?}"
        );

        client
            .submit_utterance(&call.call_id, "utt-1", "Shade smooth", false)
            .unwrap();
        client
            .submit_utterance(&call.call_id, "utt-1", "Shade smooth", true)
            .unwrap();
        let events = client.events(&call.events_url, cursor.after()).unwrap();
        let names: Vec<&str> = events.iter().filter(|e| cursor.accept(e)).map(|e| e.event.as_str()).collect();
        assert!(names.contains(&"live.transcript.delta"));
        assert!(names.contains(&"live.reply.done"));

        let interrupt = client.interrupt(&call.call_id).unwrap();
        assert!(interrupt.accepted);
        assert_eq!(interrupt.transport.as_deref(), Some("client_managed"));
        let hangup = client.hangup(&call.call_id).unwrap();
        assert!(hangup.closed);
        let events = client.events(&call.events_url, 0).unwrap();
        assert!(events.iter().any(|e| e.event == "live.closed"));
    }

    #[test]
    fn rms_and_envelope_only_follow_measured_samples() {
        assert_eq!(pcm16_rms(&[]), 0.0);
        assert_eq!(pcm16_rms(&[0; 64]), 0.0);
        assert!(pcm16_rms(&[16384; 64]) > 0.49);
        let mut env = AmplitudeEnvelope::default();
        for _ in 0..30 {
            env.update(0.8, 0.02);
        }
        let raised = env.value();
        assert!(raised > 0.5);
        for _ in 0..160 {
            env.update(0.0, 0.02);
        }
        assert_eq!(env.value(), 0.0);
    }
}
