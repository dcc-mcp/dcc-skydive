//! Voice-first adaptive island state machine.
//!
//! Owns one durable CueMesh conversation across voice and text modes. Audio
//! amplitude comes exclusively from measured local capture/playback samples;
//! no decorative animation or synthetic transcript is produced.

use std::time::Instant;

use serde::Serialize;
use serde_json::Value;

use crate::live_call::{
    AmplitudeEnvelope, DccTarget, EventCursor, InterruptReceipt, LiveCallClient, LiveError,
    LiveEvent, pcm16_rms,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub enum VoicePhase {
    Idle,
    Dialing,
    Listening,
    Thinking,
    Speaking,
    Paused,
    Disconnected,
    Stopped,
    Error,
}

impl VoicePhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Quiet",
            Self::Dialing => "Connecting",
            Self::Listening => "Listening",
            Self::Thinking => "Thinking",
            Self::Speaking => "Speaking",
            Self::Paused => "Paused",
            Self::Disconnected => "Disconnected",
            Self::Stopped => "Stopped",
            Self::Error => "Unavailable",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceMode {
    Text,
    Voice,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Turn {
    pub id: u64,
    pub role: String,
    pub text: String,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default)]
    pub route: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct VoiceSnapshot {
    pub phase: VoicePhase,
    pub phase_label: &'static str,
    pub mode: VoiceMode,
    pub expanded: bool,
    pub muted: bool,
    pub call_id: Option<String>,
    pub session_id: String,
    pub mic_amplitude: f32,
    pub playback_amplitude: f32,
    pub turns: Vec<Turn>,
    pub interrupt_receipt: Option<InterruptReceipt>,
    pub hangup_receipt: bool,
    pub first_feedback_ms: Option<f64>,
    pub first_response_audio_ms: Option<f64>,
    pub stop_to_local_silence_ms: Option<f64>,
    pub backend_cancel_ms: Option<f64>,
    pub status: String,
    pub error: Option<String>,
    pub transport_error: Option<String>,
    pub test_audio: bool,
}

pub struct VoiceController {
    client: Option<LiveCallClient>,
    target: Option<DccTarget>,
    phase: VoicePhase,
    mode: VoiceMode,
    expanded: bool,
    muted: bool,
    call_id: Option<String>,
    session_id: String,
    events_url: Option<String>,
    cursor: EventCursor,
    mic_envelope: AmplitudeEnvelope,
    playback_envelope: AmplitudeEnvelope,
    turns: Vec<Turn>,
    next_turn_id: u64,
    next_utterance_id: u64,
    active_run_id: Option<String>,
    interrupt_receipt: Option<InterruptReceipt>,
    hangup_receipt: bool,
    first_feedback_ms: Option<f64>,
    first_response_audio_ms: Option<f64>,
    stop_to_local_silence_ms: Option<f64>,
    backend_cancel_ms: Option<f64>,
    utterance_started_at: Option<Instant>,
    started_at: Option<Instant>,
    status: String,
    error: Option<String>,
    transport_error: Option<String>,
    test_audio: bool,
}

impl Default for VoiceController {
    fn default() -> Self {
        Self {
            client: None,
            target: None,
            phase: VoicePhase::Idle,
            mode: VoiceMode::Text,
            expanded: false,
            muted: false,
            call_id: None,
            session_id: "voice-session-1".to_string(),
            events_url: None,
            cursor: EventCursor::default(),
            mic_envelope: AmplitudeEnvelope::default(),
            playback_envelope: AmplitudeEnvelope::default(),
            turns: Vec::new(),
            next_turn_id: 1,
            next_utterance_id: 1,
            active_run_id: None,
            interrupt_receipt: None,
            hangup_receipt: false,
            first_feedback_ms: None,
            first_response_audio_ms: None,
            stop_to_local_silence_ms: None,
            backend_cancel_ms: None,
            utterance_started_at: None,
            started_at: None,
            status: "CueMesh Live Call not connected".to_string(),
            error: None,
            transport_error: None,
            test_audio: false,
        }
    }
}

fn elapsed_ms(started: Option<Instant>) -> Option<f64> {
    started.map(|t| (t.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0)
}

#[allow(dead_code)]
impl VoiceController {
    pub fn with_client(mut self, client: LiveCallClient, target: Option<DccTarget>) -> Self {
        self.client = Some(client);
        self.target = target;
        self.status = "CueMesh Live Call ready".to_string();
        self
    }

    pub fn with_test_audio(mut self, enabled: bool) -> Self {
        self.test_audio = enabled;
        self
    }

    pub fn client(&self) -> Option<&LiveCallClient> {
        self.client.as_ref()
    }

    pub fn phase(&self) -> VoicePhase {
        self.phase
    }

    pub fn mode(&self) -> VoiceMode {
        self.mode
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self.phase,
            VoicePhase::Dialing
                | VoicePhase::Listening
                | VoicePhase::Thinking
                | VoicePhase::Speaking
        )
    }

    pub fn call_id(&self) -> Option<&str> {
        self.call_id.as_deref()
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn expanded(&self) -> bool {
        self.expanded
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    pub fn events_url(&self) -> Option<&str> {
        self.events_url.as_deref()
    }

    pub fn event_after(&self) -> u64 {
        self.cursor.after()
    }

    #[cfg(test)]
    pub fn turns_for_debug(&self) -> &[Turn] {
        &self.turns
    }

    pub fn snapshot(&self) -> VoiceSnapshot {
        VoiceSnapshot {
            phase: self.phase,
            phase_label: self.phase.label(),
            mode: self.mode,
            expanded: self.expanded,
            muted: self.muted,
            call_id: self.call_id.clone(),
            session_id: self.session_id.clone(),
            mic_amplitude: self.mic_envelope.value(),
            playback_amplitude: self.playback_envelope.value(),
            turns: self.turns.clone(),
            interrupt_receipt: self.interrupt_receipt.clone(),
            hangup_receipt: self.hangup_receipt,
            first_feedback_ms: self.first_feedback_ms,
            first_response_audio_ms: self.first_response_audio_ms,
            stop_to_local_silence_ms: self.stop_to_local_silence_ms,
            backend_cancel_ms: self.backend_cancel_ms,
            status: self.status.clone(),
            error: self.error.clone(),
            transport_error: self.transport_error.clone(),
            test_audio: self.test_audio,
        }
    }

    /// The only trusted failure reason, combining control-plane and WebRTC errors.
    pub fn failure_reason(&self) -> Option<&str> {
        self.transport_error
            .as_deref()
            .or(self.error.as_deref())
            .filter(|reason| !reason.trim().is_empty())
    }

    /// Explicit user opt-in starts the WebRTC negotiation. A target-bound
    /// selection uses `/live/dcc-sessions` and fails closed on any mismatch.
    /// This only registers the control-plane receipt; `Listening` is admitted
    /// later by `mark_transport_ready` once the answer and audio path succeed.
    pub fn start_voice_call(&mut self, offer_sdp: &str) -> Result<Value, LiveError> {
        let Some(client) = self.client.clone() else {
            self.fail_call("CueMesh Live Call service is not connected");
            return Err(LiveError::Http(
                "CueMesh Live Call service is not connected".to_string(),
            ));
        };
        self.phase = VoicePhase::Dialing;
        self.error = None;
        self.transport_error = None;
        self.hangup_receipt = false;
        let started = Instant::now();
        let negotiated = client.negotiate(offer_sdp, None, self.target.as_ref());
        let call = match negotiated {
            Ok(call) => call,
            Err(err) => {
                self.fail_call(&err.to_string());
                return Err(err);
            }
        };
        self.first_feedback_ms =
            Some((started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0);
        self.call_id = Some(call.call_id.clone());
        self.session_id = call.session_id.clone();
        self.events_url = Some(call.events_url.clone());
        self.mode = VoiceMode::Voice;
        self.phase = VoicePhase::Dialing;
        self.status = "Negotiated; waiting for WebRTC media".to_string();
        Ok(serde_json::to_value(call).unwrap_or(Value::Null))
    }

    /// Only admit `Listening` once the remote SDP answer and local capture/playback
    /// transport are live. On failure, keep text fallback usable in the same session.
    pub fn mark_transport_ready(&mut self, test_audio: bool) {
        if self.call_id.is_none() || self.phase != VoicePhase::Dialing {
            return;
        }
        self.phase = VoicePhase::Listening;
        self.transport_error = None;
        self.error = None;
        self.status = if test_audio {
            "Listening · controlled audio".to_string()
        } else {
            "Listening · WebRTC audio connected".to_string()
        };
    }

    pub fn fail_call(&mut self, reason: &str) {
        let reason = reason.trim();
        let reason = if reason.is_empty() {
            "Live Call connection failed"
        } else {
            reason
        };
        self.phase = VoicePhase::Error;
        self.mode = VoiceMode::Text;
        self.transport_error = Some(reason.to_string());
        self.status = "Live Call failed; text fallback ready".to_string();
        self.playback_envelope.reset();
        self.mic_envelope.reset();
    }

    /// Microphone mute: audio capture stays alive, call is not ended.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        if muted {
            self.mic_envelope.reset();
            self.status = "Microphone muted (call active)".to_string();
        } else {
            self.status = "Microphone active (call active)".to_string();
        }
    }

    /// Capture amplitude from real local PCM16 samples. Returns `0.0` when muted.
    pub fn capture_pcm16(&mut self, samples: &[i16], dt_secs: f32) -> f32 {
        if self.phase != VoicePhase::Listening || self.muted {
            self.mic_envelope.reset();
            return 0.0;
        }
        self.mic_envelope.update(pcm16_rms(samples), dt_secs)
    }

    /// Playback amplitude from real output PCM16 samples.
    pub fn playback_pcm16(&mut self, samples: &[i16], dt_secs: f32) -> f32 {
        if self.phase != VoicePhase::Speaking && self.phase != VoicePhase::Thinking {
            self.playback_envelope.reset();
            return 0.0;
        }
        self.playback_envelope.update(pcm16_rms(samples), dt_secs)
    }

    /// Called when the WebRTC remote track actually delivers output audio.
    pub fn note_response_audio_started(&mut self) {
        if let Some(started) = self.utterance_started_at.take() {
            self.first_response_audio_ms = Some(
                (started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0,
            );
        }
        self.phase = VoicePhase::Speaking;
    }

    fn push_turn(&mut self, role: &str, text: &str, route: &str) {
        if text.trim().is_empty() {
            return;
        }
        self.turns.push(Turn {
            id: self.next_turn_id,
            role: role.to_string(),
            text: text.to_string(),
            run_id: self.active_run_id.clone(),
            cancelled: false,
            route: route.to_string(),
        });
        self.next_turn_id += 1;
    }

    /// Submit only a final transcript or typed text. Partials never reach here.
    /// Text typed while a call is active uses the same call and session; after a
    /// failed dial it falls back to the host's local text path.
    pub fn submit_final_utterance(&mut self, text: &str) -> Result<Option<Value>, LiveError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(LiveError::InvalidResponse(
                "empty transcript is ignored".to_string(),
            ));
        }
        let Some(client) = self.client.clone() else {
            return Ok(None);
        };
        let Some(call_id) = self.call_id.clone() else {
            return Ok(None);
        };
        if self.phase == VoicePhase::Error || self.phase == VoicePhase::Disconnected {
            return Ok(None);
        }
        self.push_turn("user", text, if self.mode == VoiceMode::Voice { "voice" } else { "text" });
        self.utterance_started_at = Some(Instant::now());
        self.phase = VoicePhase::Thinking;
        self.error = None;
        let utterance_id = format!("utt-{}", self.next_utterance_id);
        self.next_utterance_id += 1;
        client
            .submit_utterance(&call_id, &utterance_id, text, true)
            .map(Some)
    }

    /// Consume sequenced SSE events, deduplicating by `seq` and attaching
    /// without ever creating a new session.
    pub fn poll_events(&mut self) -> Result<usize, LiveError> {
        let Some(client) = self.client.clone() else {
            return Ok(0);
        };
        let Some(url) = self.events_url.clone() else {
            return Ok(0);
        };
        let events = client.events(&url, self.cursor.after())?;
        let mut accepted = 0;
        for event in events {
            if self.apply_event(&event) {
                accepted += 1;
            }
        }
        Ok(accepted)
    }

    pub fn apply_event(&mut self, event: &LiveEvent) -> bool {
        if !self.cursor.accept(event) {
            return false;
        }
        match event.event.as_str() {
            "live.connected" => {
                if let Some(session) = event.data.get("sessionId").and_then(Value::as_str)
                    && !session.is_empty()
                {
                    self.session_id = session.to_string();
                }
                self.phase = VoicePhase::Listening;
            }
            "live.transcript.delta" => {
                // Partial recognition is a caption only; never dispatches control.
                self.status = "Recognizing speech (partial)".to_string();
            }
            "live.transcript.done" => {
                if let Some(text) = event.data.get("text").and_then(Value::as_str)
                    && !self.turns.iter().any(|t| t.role == "user" && t.text == text)
                {
                    self.push_turn("user", text, "voice");
                    self.utterance_started_at = Some(Instant::now());
                }
                self.phase = VoicePhase::Thinking;
            }
            "live.reply.delta" => {
                if let Some(run) = event.data.get("runId").and_then(Value::as_str) {
                    self.active_run_id = Some(run.to_string());
                }
                self.phase = VoicePhase::Speaking;
            }
            "live.reply.done" => {
                if let Some(run) = event.data.get("runId").and_then(Value::as_str) {
                    self.active_run_id = Some(run.to_string());
                }
                let cancelled = event
                    .data
                    .get("cancelled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if let Some(text) = event.data.get("text").and_then(Value::as_str)
                    && !text.trim().is_empty()
                {
                    let run_matches = self
                        .turns
                        .last()
                        .and_then(|t| t.run_id.as_deref())
                        == self.active_run_id.as_deref();
                    if self.turns.last().is_some_and(|t| t.role == "assistant")
                        && run_matches
                        && !cancelled
                    {
                        if let Some(last) = self.turns.last_mut() {
                            last.text.push_str(text);
                        }
                    } else {
                        self.push_turn("assistant", text, "cue_mesh");
                        if let Some(last) = self.turns.last_mut() {
                            last.cancelled = cancelled;
                        }
                    }
                }
                if !cancelled {
                    self.phase = VoicePhase::Listening;
                }
            }
            "live.interrupted" => {
                if let Ok(receipt) = serde_json::from_value::<InterruptReceipt>(event.data.clone()) {
                    self.interrupt_receipt = Some(receipt);
                }
                self.backend_cancel_ms = elapsed_ms(self.started_at);
                self.started_at = None;
                self.phase = VoicePhase::Stopped;
            }
            "live.closed" => {
                self.call_id = None;
                self.events_url = None;
                self.mode = VoiceMode::Text;
                self.phase = VoicePhase::Disconnected;
                self.status = "Call closed; conversation preserved".to_string();
            }
            "live.session.warning" | "live.transcript.rejected" => {
                let reason = event
                    .data
                    .get("reason")
                    .or_else(|| event.data.get("message"))
                    .or_else(|| event.data.get("code"))
                    .and_then(Value::as_str)
                    .unwrap_or("CueMesh reported a voice session warning");
                self.error = Some(reason.to_string());
                if self.phase != VoicePhase::Speaking {
                    self.phase = VoicePhase::Error;
                    self.mode = VoiceMode::Text;
                }
            }
            _ => {}
        }
        true
    }

    /// Handle one JSON frame received on the `oai-events` data channel.
    /// Matches the CueMesh/Codex realtime event names used by the Desktop
    /// live-call peer; unknown frames are ignored without changing call state.
    pub fn apply_realtime_event(&mut self, event: &Value) -> bool {
        let Some(kind) = event.get("type").and_then(Value::as_str) else {
            return false;
        };
        let text = |keys: &[&str]| {
            keys.iter()
                .find_map(|k| event.get(k).and_then(Value::as_str))
                .filter(|s| !s.is_empty())
        };
        match kind {
            "session.input_transcript.delta" => {
                if text(&["delta"]).is_some() {
                    self.status = "Recognizing speech (partial)".to_string();
                    return true;
                }
            }
            "session.input_transcript.done"
            | "conversation.item.input_audio_transcription.completed" => {
                if let Some(final_text) = text(&["text", "transcript"])
                    && !self.turns.iter().any(|t| t.role == "user" && t.text == final_text)
                {
                    self.push_turn("user", final_text, "voice");
                    self.utterance_started_at = Some(Instant::now());
                    self.phase = VoicePhase::Thinking;
                    return true;
                }
            }
            "session.output_transcript.delta" | "response.audio_transcript.delta" => {
                if text(&["delta"]).is_some() {
                    self.phase = VoicePhase::Speaking;
                    return true;
                }
            }
            "session.closed" => {
                self.call_id = None;
                self.events_url = None;
                self.mode = VoiceMode::Text;
                self.phase = VoicePhase::Disconnected;
                self.status = "Call closed; conversation preserved".to_string();
                return true;
            }
            "error" => {
                let reason = text(&["message"])
                    .or_else(|| {
                        event
                            .get("error")
                            .and_then(|e| e.get("message"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("Realtime data channel error");
                self.error = Some(reason.to_string());
                self.phase = VoicePhase::Error;
                self.mode = VoiceMode::Text;
                return true;
            }
            _ => {}
        }
        false
    }

    /// Interrupt: stop local playback immediately and request backend
    /// cancellation separately. Never ends the call.
    pub fn interrupt(&mut self) -> Result<InterruptReceipt, LiveError> {
        let silence_started = Instant::now();
        self.playback_envelope.reset();
        self.mic_envelope.reset();
        self.stop_to_local_silence_ms = Some(
            (silence_started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0,
        );
        self.started_at = Some(silence_started);
        self.phase = VoicePhase::Stopped;
        let Some(client) = self.client.clone() else {
            return Err(LiveError::Http(
                "CueMesh Live Call service is not connected".to_string(),
            ));
        };
        let Some(call_id) = self.call_id.clone() else {
            return Err(LiveError::InvalidResponse("no active live call".to_string()));
        };
        let receipt = client.interrupt(&call_id)?;
        self.backend_cancel_ms = elapsed_ms(self.started_at);
        self.started_at = None;
        self.interrupt_receipt = Some(receipt.clone());
        Ok(receipt)
    }

    /// Hang up: close the call, release capture/playback, switch to text mode
    /// while preserving the same conversation and session.
    pub fn hangup(&mut self) -> Result<bool, LiveError> {
        let closed = if let (Some(client), Some(call_id)) = (self.client.clone(), self.call_id.clone())
        {
            let receipt = client.hangup(&call_id)?;
            receipt.closed
        } else {
            false
        };
        self.playback_envelope.reset();
        self.mic_envelope.reset();
        self.call_id = None;
        self.events_url = None;
        self.mode = VoiceMode::Text;
        self.phase = VoicePhase::Idle;
        self.muted = false;
        self.error = None;
        self.transport_error = None;
        self.hangup_receipt = closed;
        self.status = "Text mode · same conversation".to_string();
        Ok(closed)
    }

    /// Task Stop: stops active work and audio but leaves the call admitted
    /// until explicit hangup; distinct from mute and hangup.
    pub fn stop_task(&mut self) -> Result<Option<InterruptReceipt>, LiveError> {
        self.playback_envelope.reset();
        self.mic_envelope.reset();
        if self.call_id.is_some() {
            return self.interrupt().map(Some);
        }
        self.phase = VoicePhase::Stopped;
        self.status = "Task stopped; conversation preserved".to_string();
        Ok(None)
    }

    pub fn toggle_expanded(&mut self) -> bool {
        // Expanding/collapsing never creates a new session or clears turns.
        self.expanded = !self.expanded;
        self.expanded
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_call::test_server::FakeCueMesh;
    use std::sync::Arc;

    struct LoopbackTransport {
        base: String,
    }

    impl crate::live_call::LiveTransport for LoopbackTransport {
        fn request(
            &self,
            method: &str,
            path: &str,
            body: Option<Value>,
        ) -> Result<Value, LiveError> {
            let client = reqwest::blocking::Client::builder()
                .timeout(crate::live_call::http_timeout())
                .build()
                .map_err(|e| LiveError::Http(e.to_string()))?;
            let mut req = client.request(
                reqwest::Method::from_bytes(method.as_bytes()).unwrap(),
                format!("{}{}", self.base, path),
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
                .timeout(crate::live_call::http_timeout())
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
            Ok(crate::live_call::parse_sse_frames(&text))
        }
    }

    const OFFER: &str = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n";

    #[test]
    fn full_voice_turn_interrupt_hangup_text_and_continuity() {
        let target = DccTarget {
            app: "blender".to_string(),
            instance_id: "blender-live".to_string(),
            pid: 712,
        };
        let (url, _handle) = FakeCueMesh::new(Some(target.clone()), true).spawn();
        let client = LiveCallClient::new(Arc::new(LoopbackTransport { base: url }));
        let mut voice = VoiceController::default().with_client(client, Some(target));

        voice.start_voice_call(OFFER).expect("negotiate");
        let session = voice.session_id().to_string();
        assert_eq!(voice.phase(), VoicePhase::Dialing);
        voice.mark_transport_ready(false);
        assert_eq!(voice.phase(), VoicePhase::Listening);

        // Real amplitude only follows measured samples.
        voice.poll_events().unwrap();
        assert!(voice.capture_pcm16(&[16384; 128], 0.02) > 0.0);
        voice.set_muted(true);
        assert_eq!(voice.capture_pcm16(&[16384; 128], 0.02), 0.0);
        assert!(voice.call_id().is_some());
        voice.set_muted(false);

        voice.submit_final_utterance("Shade smooth").unwrap();
        voice.note_response_audio_started();
        assert!(voice.first_response_audio_ms.is_some());
        voice.poll_events().unwrap();
        assert!(voice.snapshot().turns.iter().any(|t| t.text == "Reply"));

        let interrupt = voice.interrupt().unwrap();
        assert_eq!(interrupt.transport.as_deref(), Some("client_managed"));
        assert!(voice.snapshot().stop_to_local_silence_ms.is_some());
        assert!(voice.call_id().is_some(), "interrupt must keep transport alive");
        let interrupt_events = voice.poll_events().unwrap();
        assert_eq!(interrupt_events, 2, "interrupt SSE events={:?}", voice.turns_for_debug());

        assert!(voice.hangup().unwrap());
        assert_eq!(voice.mode(), VoiceMode::Text);
        assert!(voice.call_id().is_none());
        assert_eq!(voice.session_id(), session);
        assert_eq!(voice.snapshot().turns.len(), 3, "turns={:?}", voice.turns_for_debug());
        voice.toggle_expanded();
        assert!(voice.expanded());
        assert_eq!(voice.session_id(), session);
        voice.toggle_expanded();
        assert!(!voice.expanded());
        assert_eq!(voice.snapshot().turns.len(), 3);
    }

    #[test]
    fn target_mismatch_fails_closed_without_listening() {
        let target = DccTarget {
            app: "blender".to_string(),
            instance_id: "blender-live".to_string(),
            pid: 712,
        };
        let wrong = DccTarget {
            instance_id: "replaced".to_string(),
            ..target.clone()
        };
        let (url, _handle) = FakeCueMesh::new(Some(target), true).spawn();
        let client = LiveCallClient::new(Arc::new(LoopbackTransport { base: url }));
        let mut voice = VoiceController::default().with_client(client, Some(wrong));
        assert!(voice.start_voice_call(OFFER).is_err());
        assert_eq!(voice.phase(), VoicePhase::Error);
        assert_eq!(voice.mode(), VoiceMode::Text);
        assert!(voice.failure_reason().is_some());
    }

    #[test]
    fn failed_dial_exposes_reason_and_keeps_text_fallback() {
        let (url, _handle) = FakeCueMesh::new(None, false).spawn();
        let client = LiveCallClient::new(Arc::new(LoopbackTransport { base: url }));
        let mut voice = VoiceController::default().with_client(client, None);
        // A target-bound HUD dialing a generic server fails with a concrete reason.
        assert!(voice.start_voice_call(OFFER).is_ok());
        voice.fail_call("WebRTC answer rejected by peer");
        assert_eq!(voice.phase(), VoicePhase::Error);
        assert_eq!(voice.mode(), VoiceMode::Text);
        assert_eq!(voice.failure_reason(), Some("WebRTC answer rejected by peer"));
        assert!(voice.submit_final_utterance("hello").unwrap().is_none());
    }

    #[test]
    fn partial_transcripts_never_dispatch_control() {
        let mut voice = VoiceController::default();
        let seq = |n, event: &str, data: Value| LiveEvent {
            seq: n,
            event: event.to_string(),
            data,
        };
        voice.apply_event(&seq(1, "live.transcript.delta", serde_json::json!({"delta": "Shade"})));
        assert!(voice.snapshot().turns.is_empty());
        assert!(voice.call_id().is_none());
    }
}
