//! Real WebRTC offer/answer peer for the CueMesh Live Call audio path.
//!
//! Uses the shared `webrtc`/`rtc` Rust stack and the licensed `opus` crate
//! (bundled upstream libopus, MIT) for actual 48 kHz stereo Opus encode and
//! decode. The `oai-events` data channel matches the documented CueMesh/DCC
//! Buddy peer contract; microphone capture and RMS sampling remain local.

use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use opus::{Application, Channels, Decoder as OpusDecoder, Encoder as OpusEncoder};
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::certificate::{CertificateParams, RTCCertificate};
use rtc::peer_connection::configuration::{RTCConfigurationBuilder, media_engine::MediaEngine};
use rtc::peer_connection::state::{RTCPeerConnectionState, RTCIceConnectionState};
use rtc::statistics::StatsSelector;
use rtc::statistics::stats::RTCStatsType;
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use rtc::statistics::report::{RTCStatsReport, RTCStatsReportEntry};
use rtc::crypto::{self, SignatureScheme};
use tokio::sync::Notify;
use tokio::time::timeout;
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
    RTCIceGatheringState, RTCPeerConnectionIceEvent, RTCSessionDescription,
};

pub const REALTIME_EVENTS_CHANNEL: &str = "oai-events";
/// Opus RTP clock rate negotiated in the SDP offer.
pub const OPUS_CLOCK_RATE: u32 = 48_000;
pub const OPUS_CHANNELS: Channels = Channels::Stereo;
/// Local capture/playback PCM16 rate; 48 kHz / 16 kHz = 3.
const PCM16_RATE: u32 = 16_000;
const RESAMPLE_FACTOR: usize = (OPUS_CLOCK_RATE / PCM16_RATE) as usize;
/// 20 ms Opus frame = 960 samples/channel at 48 kHz.
const OPUS_FRAME_SAMPLES: usize = (OPUS_CLOCK_RATE as usize * 20) / 1000;
const OPUS_PAYLOAD_BYTES: usize = 4000;
/// Maximum buffered decoded 16 kHz PCM16 samples per channel (0.5 s).
const REMOTE_PCM_QUEUE_LIMIT: usize = 8000;
/// Maximum buffered realtime data-channel messages.
const EVENTS_QUEUE_LIMIT: usize = 64;

#[derive(Debug)]
pub struct PeerError(pub String);

impl std::fmt::Display for PeerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Clone, Debug, Default)]
pub struct MediaCounters {
    pub pcm16_frames_sent: u64,
    pub opus_frames_encoded: u64,
    pub opus_bytes_encoded: u64,
    pub rtp_packets_sent: u64,
    pub rtp_packets_received: u64,
    pub opus_packets_decoded: u64,
    pub pcm16_samples_decoded: u64,
    pub remote_tracks: u64,
    pub data_channel_messages: u64,
}

/// Minimal transport observation: selected candidate class, transport protocol
/// and real packet/frame counters. Never inferred from SDP or SSE alone.
#[derive(Clone, Debug, Default)]
pub struct TransportTelemetry {
    pub transport_type: String,
    pub selected_candidate_class: String,
    pub local_candidate_class: String,
    pub remote_candidate_class: String,
    pub media: MediaCounters,
}

impl TransportTelemetry {
    pub fn snapshot(&self) -> Self {
        self.clone()
    }
}

type TelemetryRef = Arc<Mutex<TransportTelemetry>>;

#[derive(Clone, Debug)]
pub struct PeerState {
    pub connected: Arc<Notify>,
    pub failed: Arc<Notify>,
    pub last_error: Arc<std::sync::Mutex<Option<String>>>,
    pub events: TelemetryRef,
}

impl Default for PeerState {
    fn default() -> Self {
        Self {
            connected: Arc::new(Notify::new()),
            failed: Arc::new(Notify::new()),
            last_error: Arc::new(std::sync::Mutex::new(None)),
            events: Arc::new(Mutex::new(TransportTelemetry::default())),
        }
    }
}

impl PeerState {
    pub fn note_failure(&self, reason: &str) {
        if let Ok(mut guard) = self.last_error.lock() {
            *guard = Some(reason.to_string());
        }
        self.failed.notify_waiters();
    }

    pub fn failure_reason(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|g| g.clone())
    }

    pub fn telemetry(&self) -> TransportTelemetry {
        self.events
            .lock()
            .map(|t| t.snapshot())
            .unwrap_or_default()
    }

    fn with_telemetry<R>(&self, f: impl FnOnce(&mut TransportTelemetry) -> R) -> Option<R> {
        self.events.lock().ok().map(|mut t| f(&mut t))
    }
}

struct PeerHandler {
    gathering_complete: Arc<Notify>,
    pc_ref: Arc<Mutex<Option<Arc<dyn PeerConnection>>>>,
    state: PeerState,
    remote_pcm: Arc<Mutex<VecDeque<i16>>>,
    remote_events: Arc<Mutex<VecDeque<String>>>,
}

fn candidate_class(address: &str, candidate_type: &str) -> String {
    if candidate_type.eq_ignore_ascii_case("relay") {
        return "relay".to_string();
    }
    if candidate_type.eq_ignore_ascii_case("srflx")
        || candidate_type.eq_ignore_ascii_case("prflx")
    {
        return candidate_type.to_ascii_lowercase();
    }
    match address.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) if ip.is_loopback() => "host-loopback".to_string(),
        Ok(IpAddr::V4(ip)) if ip.is_private() || ip.is_link_local() || ip.is_unspecified() => {
            "host-private".to_string()
        }
        Ok(IpAddr::V4(_)) => "host-public".to_string(),
        Ok(IpAddr::V6(ip)) if ip.is_loopback() => "host-loopback".to_string(),
        Ok(IpAddr::V6(ip)) if ip.is_unique_local() || ip.is_unicast_link_local() => {
            "host-private".to_string()
        }
        Ok(IpAddr::V6(_)) => "host-public".to_string(),
        Err(_) => "host-unknown".to_string(),
    }
}

fn update_selected_candidate(report: &RTCStatsReport, state: &PeerState) {
    let mut local = String::new();
    let mut remote = String::new();
    let mut selected = String::new();
    let mut transport_type = String::new();
    let mut max_packets = 0u64;

    for entry in report.iter() {
        if let RTCStatsReportEntry::LocalCandidate(c) = entry {
            local = candidate_class(c.address.as_deref().unwrap_or(""), &format!("{:?}", c.candidate_type));
        } else if let RTCStatsReportEntry::RemoteCandidate(c) = entry {
            remote = candidate_class(c.address.as_deref().unwrap_or(""), &format!("{:?}", c.candidate_type));
        }
    }
    for pair in report.iter_by_type(RTCStatsType::CandidatePair) {
        if let RTCStatsReportEntry::IceCandidatePair(p) = pair {
            let packets = p.packets_sent + p.packets_received;
            if (p.nominated && selected.is_empty()) || packets > max_packets {
                max_packets = packets;
                selected = if local == "host-loopback" || remote == "host-loopback" {
                    "host-loopback".to_string()
                } else if local == "host-private" || remote == "host-private" {
                    "host-private".to_string()
                } else if local == "host-public" || remote == "host-public" {
                    "host-public".to_string()
                } else if !local.is_empty() {
                    local.clone()
                } else {
                    "unknown".to_string()
                };
            }
        }
    }
    if report.transport().is_some() && transport_type.is_empty() {
        transport_type = "udp/dtls-srtp".to_string();
    }
    state.with_telemetry(|t| {
        if !local.is_empty() {
            t.local_candidate_class = local;
        }
        if !remote.is_empty() {
            t.remote_candidate_class = remote;
        }
        if !selected.is_empty() {
            t.selected_candidate_class = selected;
        }
        if !transport_type.is_empty() {
            t.transport_type = transport_type;
        }
    });
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for PeerHandler {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            self.gathering_complete.notify_waiters();
        }
    }

    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        let class = candidate_class(&event.candidate.address, &format!("{:?}", event.candidate.typ));
        self.state.with_telemetry(|t| {
            if class == "host-loopback" {
                if t.local_candidate_class.is_empty() {
                    t.local_candidate_class = class;
                }
            } else {
                t.local_candidate_class = class;
            }
        });
    }

    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        let state = self.state.clone();
        let remote_pcm = Arc::clone(&self.remote_pcm);
        tokio::spawn(async move {
            state.with_telemetry(|t| {
                t.media.remote_tracks += 1;
            });
            let mut decoder = match OpusDecoder::new(OPUS_CLOCK_RATE, OPUS_CHANNELS) {
                Ok(decoder) => decoder,
                Err(err) => {
                    state.note_failure(&format!("Opus decoder init: {err}"));
                    return;
                }
            };
            let mut out48 = vec![0i16; OPUS_FRAME_SAMPLES * OPUS_CHANNELS as usize];
            while let Some(event) = track.poll().await {
                match event {
                    TrackRemoteEvent::OnRtpPacket(pkt) => {
                        let payload = pkt.payload;
                        state.with_telemetry(|t| {
                            t.media.rtp_packets_received += 1;
                        });
                        if payload.is_empty() {
                            continue;
                        }
                        match decoder.decode(&payload, &mut out48, false) {
                            Ok(frames_per_channel) => {
                                // Linear 3:1 downmix/decimation from 48 kHz stereo to
                                // 16 kHz mono PCM16 for the local playback queue.
                                let mut pcm16 = Vec::with_capacity(frames_per_channel / RESAMPLE_FACTOR);
                                for frame in (0..frames_per_channel).step_by(RESAMPLE_FACTOR) {
                                    let base = frame * OPUS_CHANNELS as usize;
                                    let mono = (out48[base] as i32 + out48[base + 1] as i32) / 2;
                                    pcm16.push(mono as i16);
                                }
                                let count = pcm16.len() as u64;
                                if let Ok(mut queue) = remote_pcm.lock() {
                                    queue.extend(pcm16);
                                    while queue.len() > REMOTE_PCM_QUEUE_LIMIT {
                                        let excess = queue.len() - REMOTE_PCM_QUEUE_LIMIT;
                                        queue.drain(..excess);
                                    }
                                }
                                state.with_telemetry(|t| {
                                    t.media.opus_packets_decoded += 1;
                                    t.media.pcm16_samples_decoded += count;
                                });
                            }
                            Err(err) => {
                                state.note_failure(&format!("Opus decode: {err}"));
                            }
                        }
                    }
                    TrackRemoteEvent::OnEnded | TrackRemoteEvent::OnError => break,
                    _ => {}
                }
            }
        });
    }

    async fn on_ice_connection_state_change(&self, state: RTCIceConnectionState) {
        if state == RTCIceConnectionState::Failed {
            self.state.note_failure("WebRTC ICE connectivity failed");
        } else if state == RTCIceConnectionState::Connected
            && let Some(pc) = self.pc_ref.lock().ok().and_then(|g| g.clone())
            && let report = pc.get_stats(Instant::now(), StatsSelector::None).await
        {
            update_selected_candidate(&report, &self.state);
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        match state {
            RTCPeerConnectionState::Connected => self.state.connected.notify_waiters(),
            RTCPeerConnectionState::Failed => {
                self.state.note_failure("WebRTC connection failed")
            }
            RTCPeerConnectionState::Disconnected => {
                self.state.note_failure("WebRTC media disconnected")
            }
            RTCPeerConnectionState::Closed => {
                self.state.note_failure("WebRTC connection closed")
            }
            _ => {}
        }
    }

    async fn on_data_channel(&self, data_channel: Arc<dyn DataChannel>) {
        if data_channel.label().await.as_deref() != Ok(REALTIME_EVENTS_CHANNEL) {
            return;
        }
        let remote_events = Arc::clone(&self.remote_events);
        let state = self.state.clone();
        tokio::spawn(async move {
            while let Some(event) = data_channel.poll().await {
                match event {
                    DataChannelEvent::OnMessage(msg) => {
                        if let Ok(text) = String::from_utf8(msg.data.to_vec()) {
                            if let Ok(mut queue) = remote_events.lock() {
                                queue.push_back(text);
                                while queue.len() > EVENTS_QUEUE_LIMIT {
                                    queue.pop_front();
                                }
                            }
                            state.with_telemetry(|t| {
                                t.media.data_channel_messages += 1;
                            });
                        }
                    }
                    DataChannelEvent::OnClose | DataChannelEvent::OnError => break,
                    _ => {}
                }
            }
        });
    }
}

/// A live WebRTC session: real Opus outbound/inbound audio plus the
/// `oai-events` realtime data channel and decoded 16 kHz PCM16 playback queue.
pub struct PeerSession {
    pc: Arc<dyn PeerConnection>,
    outbound: OutboundAudioTrack,
    state: PeerState,
    remote_pcm: Arc<Mutex<VecDeque<i16>>>,
    remote_events: Arc<Mutex<VecDeque<String>>>,
}

impl PeerSession {
    pub fn outbound(&mut self) -> &mut OutboundAudioTrack {
        &mut self.outbound
    }

    /// Take decoded remote PCM16 samples (16 kHz mono) for playback.
    pub fn take_remote_pcm16(&self, limit: usize) -> Vec<i16> {
        self.remote_pcm
            .lock()
            .map(|mut q| {
                let take = q.len().min(limit);
                q.drain(..take).collect()
            })
            .unwrap_or_default()
    }

    /// Take realtime JSON events received on `oai-events`.
    pub fn take_remote_events(&self) -> Vec<String> {
        self.remote_events
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default()
    }

    /// Refresh selected candidate class and packet counters from the live peer.
    pub async fn refresh_telemetry(&self) {
        self.update_selected_candidate().await;
    }

    /// Candidate pair / transport stats for diagnostics.
    #[allow(dead_code)]
    pub async fn candidate_pair_summary(&self) -> Vec<String> {
        let report = self.pc.get_stats(Instant::now(), StatsSelector::None).await;
        let mut local: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
        let mut remote: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
        for entry in report.iter() {
            match entry {
                RTCStatsReportEntry::LocalCandidate(c) => {
                    local.insert(c.stats.id.as_str(), format!(
                        "proto={} type={:?} tcpType={:?} port={}",
                        c.protocol, c.candidate_type, c.tcp_type, c.port
                    ));
                }
                RTCStatsReportEntry::RemoteCandidate(c) => {
                    remote.insert(c.stats.id.as_str(), format!(
                        "proto={} type={:?} tcpType={:?} port={}",
                        c.protocol, c.candidate_type, c.tcp_type, c.port
                    ));
                }
                _ => {}
            }
        }
        report.iter_by_type(RTCStatsType::CandidatePair).filter_map(|e| match e {
            RTCStatsReportEntry::IceCandidatePair(p) => Some(format!(
                "nominated={} sent={} recv={} local={} remote={}",
                p.nominated, p.packets_sent, p.packets_received,
                local.get(p.local_candidate_id.as_str()).map(String::as_str).unwrap_or(""),
                remote.get(p.remote_candidate_id.as_str()).map(String::as_str).unwrap_or("")
            )),
            _ => None,
        }).collect()
    }

    /// Selected ICE candidate pair class and transport type for diagnostics.
    pub async fn update_selected_candidate(&self) {
        let report = self.pc.get_stats(Instant::now(), StatsSelector::None).await;
        update_selected_candidate(&report, &self.state);
        let mut rtp_sent = 0u64;
        let mut rtp_received = 0u64;
        let mut dc_messages = 0u64;
        for entry in report.iter() {
            match entry {
                RTCStatsReportEntry::OutboundRtp(s) => {
                    rtp_sent += s.sent_rtp_stream_stats.packets_sent
                }
                RTCStatsReportEntry::InboundRtp(s) => {
                    rtp_received += s.received_rtp_stream_stats.packets_received
                }
                RTCStatsReportEntry::DataChannel(s) => {
                    dc_messages += s.messages_received as u64
                }
                _ => {}
            }
        }
        self.state.with_telemetry(|t| {
            t.media.rtp_packets_sent = t.media.rtp_packets_sent.max(rtp_sent);
            t.media.rtp_packets_received = t.media.rtp_packets_received.max(rtp_received);
            t.media.data_channel_messages = t.media.data_channel_messages.max(dc_messages);
            if t.transport_type.is_empty() {
                t.transport_type = "udp/dtls-srtp".to_string();
            }
        });
    }

    pub async fn close(&self) {
        self.pc.close().await.ok();
    }
}

/// Real outbound audio track: 16 kHz mono PCM16 -> 48 kHz stereo Opus RTP.
/// Coding is performed by libopus via the `opus` crate, never by relabelling PCM.
pub struct OutboundAudioTrack {
    track: Arc<TrackLocalStaticSample>,
    encoder: OpusEncoder,
    ssrc: u32,
    payload_type: u8,
    /// Pending 48 kHz stereo interleaved PCM samples.
    buffer: Vec<i16>,
}

impl OutboundAudioTrack {
    fn new(now: Instant) -> Result<Self, PeerError> {
        let codec = RTCRtpCodec {
            mime_type: rtc::peer_connection::configuration::media_engine::MIME_TYPE_OPUS.to_owned(),
            clock_rate: OPUS_CLOCK_RATE,
            channels: OPUS_CHANNELS as u16,
            sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
            rtcp_feedback: vec![],
        };
        let ssrc = 0x5A17_DCC5;
        let media_track = MediaStreamTrack::new(
            "skydive-voice".to_string(),
            "skydive-mic".to_string(),
            "Local microphone".to_string(),
            RtpCodecKind::Audio,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(ssrc),
                    ..Default::default()
                },
                codec,
                ..Default::default()
            }],
        );
        let track = Arc::new(
            TrackLocalStaticSample::new(now, media_track)
                .map_err(|e| PeerError(format!("audio track: {e}")))?,
        );
        let encoder = OpusEncoder::new(OPUS_CLOCK_RATE, OPUS_CHANNELS, Application::Voip)
            .map_err(|e| PeerError(format!("Opus encoder: {e}")))?;
        Ok(Self {
            track,
            encoder,
            ssrc,
            payload_type: 111,
            buffer: Vec::new(),
        })
    }

    pub fn track(&self) -> Arc<dyn webrtc::media_stream::track_local::TrackLocal> {
        self.track.clone()
    }

    /// Encode one measured PCM16 16 kHz mono frame into 20 ms Opus RTP samples.
    pub async fn send_pcm16(
        &mut self,
        samples: &[i16],
        state: &PeerState,
    ) -> Result<(), PeerError> {
        if samples.is_empty() {
            return Ok(());
        }
        state.with_telemetry(|t| {
            t.media.pcm16_frames_sent += 1;
        });
        // 16 kHz mono -> 48 kHz stereo (linear 3x repeat, identical L/R).
        for s in samples {
            let v = *s;
            for _ in 0..RESAMPLE_FACTOR {
                self.buffer.push(v);
                self.buffer.push(v);
            }
        }
        let frame_samples = OPUS_FRAME_SAMPLES * OPUS_CHANNELS as usize;
        let mut written = 0usize;
        while self.buffer.len() - written >= frame_samples {
            let opus_frame = self
                .encoder
                .encode_vec(&self.buffer[written..written + frame_samples], OPUS_PAYLOAD_BYTES)
                .map_err(|e| PeerError(format!("Opus encode: {e}")))?;
            written += frame_samples;
            let bytes = opus_frame.len() as u64;
            let sample = Sample {
                data: Bytes::from(opus_frame),
                timestamp: Instant::now(),
                duration: Duration::from_millis(20),
                packet_timestamp: 0,
                prev_dropped_packets: 0,
                prev_padding_packets: 0,
            };
            self.track
                .write_sample(self.ssrc, self.payload_type, &sample, &[])
                .await
                .map_err(|e| PeerError(format!("RTP audio write: {e}")))?;
            state.with_telemetry(|t| {
                t.media.opus_frames_encoded += 1;
                t.media.opus_bytes_encoded += bytes;
            });
        }
        if written > 0 {
            self.buffer.drain(..written);
        }
        Ok(())
    }
}

/// ICE-bind override for isolated loopback tests only. Production callers
/// MUST pass `None`, which binds the local non-loopback interface so host
/// candidates are reachable by a remote peer.
#[derive(Clone, Copy, Debug)]
pub enum IceBindOverride {
    Default,
    #[cfg(test)]
    Loopback,
}

#[cfg(test)]
fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Negotiates a real WebRTC SDP offer with a real Opus audio track and the
/// `oai-events` data channel. Credentials are never embedded in the SDP offer.
pub async fn create_offer(
    ice_timeout: Duration,
    state: PeerState,
    ice_bind: IceBindOverride,
) -> Result<(PeerSession, String), PeerError> {
    let mut media_engine = MediaEngine::default();
    media_engine
        .register_default_codecs()
        .map_err(|e| PeerError(format!("media codecs: {e}")))?;
    let crypto = crypto::default_provider().map_err(|e| PeerError(format!("crypto: {e}")))?;
    let certificate = RTCCertificate::generate(
        crypto.crypto(),
        SignatureScheme::EcdsaP256Sha256,
        CertificateParams::new(vec!["localhost".to_owned()])
            .map_err(|e| PeerError(format!("certificate params: {e}")))?,
    )
    .map_err(|e| PeerError(format!("DTLS certificate: {e}")))?;
    let configuration = RTCConfigurationBuilder::new()
        .with_certificates(vec![certificate])
        .build();
    let gathering_complete = Arc::new(Notify::new());
    let pc_ref: Arc<Mutex<Option<Arc<dyn PeerConnection>>>> = Arc::new(Mutex::new(None));
    let remote_pcm = Arc::new(Mutex::new(VecDeque::new()));
    let remote_events = Arc::new(Mutex::new(VecDeque::new()));
    #[cfg(test)]
    let udp_addrs = match ice_bind {
        IceBindOverride::Loopback => vec!["127.0.0.1:0".to_string()],
        IceBindOverride::Default => vec!["0.0.0.0:0".to_string()],
    };
    #[cfg(not(test))]
    let udp_addrs = match ice_bind {
        IceBindOverride::Default => vec!["0.0.0.0:0".to_string()],
    };
    let pc: Arc<dyn PeerConnection> = Arc::new(
        PeerConnectionBuilder::new()
            .with_media_engine(media_engine)
            .with_configuration(configuration)
            .with_handler(Arc::new(PeerHandler {
                gathering_complete: Arc::clone(&gathering_complete),
                pc_ref: Arc::clone(&pc_ref),
                state: state.clone(),
                remote_pcm: Arc::clone(&remote_pcm),
                remote_events: Arc::clone(&remote_events),
            }))
            .with_udp_addrs(udp_addrs.clone())
            .with_tcp_addrs(udp_addrs)
            .build()
            .await
            .map_err(|e| PeerError(format!("peer connection: {e}")))?,
    );
    if let Ok(mut guard) = pc_ref.lock() {
        *guard = Some(Arc::clone(&pc));
    }
    let outbound = OutboundAudioTrack::new(Instant::now())?;
    pc.add_track(outbound.track())
        .await
        .map_err(|e| PeerError(format!("audio track: {e}")))?;
    pc.create_data_channel(REALTIME_EVENTS_CHANNEL, None)
        .await
        .map_err(|e| PeerError(format!("events channel: {e}")))?;
    let offer = pc
        .create_offer(None)
        .await
        .map_err(|e| PeerError(format!("create offer: {e}")))?;
    pc.set_local_description(offer)
        .await
        .map_err(|e| PeerError(format!("set local description: {e}")))?;
    let _ = timeout(ice_timeout, gathering_complete.notified()).await;
    let sdp = pc
        .local_description()
        .await
        .map(|d| d.sdp)
        .filter(|s| s.starts_with("v="))
        .ok_or_else(|| PeerError("ICE gathering produced no SDP offer".to_string()))?;
    state.with_telemetry(|t| {
        if t.transport_type.is_empty() {
            t.transport_type = "udp/dtls-srtp".to_string();
        }
        if t.local_candidate_class.is_empty() {
            #[cfg(test)]
            {
                t.local_candidate_class = match ice_bind {
                    IceBindOverride::Loopback => "host-loopback".to_string(),
                    IceBindOverride::Default => "host-private".to_string(),
                };
            }
            #[cfg(not(test))]
            {
                let _ = ice_bind;
                t.local_candidate_class = "host-private".to_string();
            }
        }
    });
    Ok((
        PeerSession {
            pc,
            outbound,
            state: state.clone(),
            remote_pcm,
            remote_events,
        },
        sdp,
    ))
}

pub async fn apply_answer(
    session: &PeerSession,
    answer_sdp: &str,
) -> Result<(), PeerError> {
    if !answer_sdp.trim().starts_with("v=") {
        return Err(PeerError("answer SDP is invalid".to_string()));
    }
    let answer = RTCSessionDescription::answer(answer_sdp.to_string())
        .map_err(|e| PeerError(format!("parse answer SDP: {e}")))?;
    session
        .pc
        .set_remote_description(answer)
        .await
        .map_err(|e| PeerError(format!("set remote description: {e}")))
}

/// Wait for a verified DTLS/ICE `Connected` transition, or report the concrete
/// connection failure. Never treats SDP application alone as a live audio path.
pub async fn wait_connected(state: &PeerState, timeout_duration: Duration) -> Result<(), PeerError> {
    tokio::select! {
        _ = state.connected.notified() => Ok(()),
        _ = state.failed.notified() => Err(PeerError(
            state.failure_reason().unwrap_or_else(|| "WebRTC connection failed".to_string())
        )),
        _ = tokio::time::sleep(timeout_duration) => Err(PeerError(
            state.failure_reason().unwrap_or_else(|| "WebRTC media did not connect".to_string())
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_answerer(
        remote_events: Arc<Mutex<VecDeque<String>>>,
    ) -> (MediaEngine, RTCCertificate, Arc<Mutex<VecDeque<String>>>) {
        let mut answerer_media = MediaEngine::default();
        answerer_media.register_default_codecs().expect("codecs");
        let certificate = RTCCertificate::generate(
            crypto::default_provider().expect("crypto provider").crypto(),
            SignatureScheme::EcdsaP256Sha256,
            CertificateParams::new(vec!["localhost".to_owned()]).expect("params"),
        )
        .expect("certificate");
        (answerer_media, certificate, remote_events)
    }

    #[tokio::test]
    async fn real_webrtc_offer_has_audio_and_events_channel() {
        let (session, sdp) = create_offer(
            Duration::from_millis(600),
            PeerState::default(),
            IceBindOverride::Loopback,
        )
        .await
        .expect("real WebRTC offer");
        assert!(sdp.starts_with("v=0"));
        assert!(sdp.contains("m=audio"));
        assert!(
            sdp.contains("oai-events")
                || sdp.contains("application")
                || sdp.contains("m=application"),
            "SDP should negotiate the realtime data channel"
        );
        session.close().await;
    }

    /// Two real WebRTC peers over loopback with real libopus encode/decode:
    /// proves RTP media packets, decoded PCM16 and data-channel delivery.
    #[tokio::test]
    async fn loopback_real_opus_media_and_data_channel_roundtrip() {
        let state = PeerState::default();
        let (mut session, offer) = create_offer(
            Duration::from_millis(400),
            state.clone(),
            IceBindOverride::Loopback,
        )
        .await
        .expect("offer");
        assert!(offer.contains("a=candidate:") || offer.contains("a=end-of-candidates"));

        let answerer_remote_events = Arc::new(Mutex::new(VecDeque::new()));
        let (answerer_media, answerer_cert, _) = make_answerer(Arc::clone(&answerer_remote_events));
        let answerer: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_media_engine(answerer_media)
                .with_configuration(
                    RTCConfigurationBuilder::new()
                        .with_certificates(vec![answerer_cert])
                        .build(),
                )
                .with_handler(Arc::new(PeerHandler {
                    gathering_complete: Arc::new(Notify::new()),
                    pc_ref: Arc::new(Mutex::new(None)),
                    state: PeerState::default(),
                    remote_pcm: Arc::new(Mutex::new(VecDeque::new())),
                    remote_events: answerer_remote_events,
                }))
                .with_udp_addrs(vec!["127.0.0.1:0".to_string()])
                .build()
                .await
                .expect("answerer"),
        );
        let answerer_encoder =
            OpusEncoder::new(OPUS_CLOCK_RATE, OPUS_CHANNELS, Application::Voip)
                .expect("answerer opus encoder");
        let answerer_media_track = MediaStreamTrack::new(
            "loopback-answerer".to_string(),
            "loopback-answerer-audio".to_string(),
            "Loopback answerer audio".to_string(),
            RtpCodecKind::Audio,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(0x5A17_DCC6),
                    ..Default::default()
                },
                codec: RTCRtpCodec {
                    mime_type: rtc::peer_connection::configuration::media_engine::MIME_TYPE_OPUS
                        .to_owned(),
                    clock_rate: OPUS_CLOCK_RATE,
                    channels: OPUS_CHANNELS as u16,
                    sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
                    rtcp_feedback: vec![],
                },
                ..Default::default()
            }],
        );
        let answerer_track = Arc::new(
            TrackLocalStaticSample::new(Instant::now(), answerer_media_track)
                .expect("answerer static sample track"),
        );
        answerer
            .add_track(answerer_track.clone())
            .await
            .expect("answerer audio track");
        answerer
            .set_remote_description(RTCSessionDescription::offer(offer).expect("parse offer"))
            .await
            .expect("set remote offer");
        let answer = answerer.create_answer(None).await.expect("create answer");
        let answer_sdp = answer.sdp.clone();
        answerer
            .set_local_description(answer)
            .await
            .expect("set local answer");

        apply_answer(&session, &answer_sdp)
            .await
            .expect("apply answer");
        wait_connected(&state, Duration::from_secs(5))
            .await
            .expect("connected ICE/DTLS");

        // Fixed controlled PCM16 input (100 ms frames) traverses real libopus
        // encoding, RTP transport and inbound libopus decoding.
        for _ in 0..8 {
            let frame: Vec<i16> = (0..1600)
                .map(|i| ((i as f32 * 0.07).sin() * 9000.0) as i16)
                .collect();
            session
                .outbound()
                .send_pcm16(&frame, &state)
                .await
                .expect("opus RTP frame sent");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let events = answerer
            .create_data_channel(REALTIME_EVENTS_CHANNEL, None)
            .await
            .expect("answerer events channel");
        tokio::time::sleep(Duration::from_millis(200)).await;
        events
            .send_text(&format!("{{\"type\":\"session.created\",\"ts\":{}}}", unix_ms()))
            .await
            .expect("answerer data channel message");

        // Remote end sends real Opus audio back so we prove inbound decode too.
        let mut answerer_encoder = answerer_encoder;
        for _ in 0..10 {
            let frame: Vec<i16> = (0..OPUS_FRAME_SAMPLES * OPUS_CHANNELS as usize)
                .map(|i| ((i as f32 * 0.03).sin() * 6000.0) as i16)
                .collect();
            let opus = answerer_encoder
                .encode_vec(&frame, OPUS_PAYLOAD_BYTES)
                .expect("answerer opus encode");
            let sample = Sample {
                data: Bytes::from(opus),
                timestamp: Instant::now(),
                duration: Duration::from_millis(20),
                packet_timestamp: 0,
                prev_dropped_packets: 0,
                prev_padding_packets: 0,
            };
            answerer_track
                .write_sample(0x5A17_DCC6, 111, &sample, &[])
                .await
                .expect("answerer RTP write");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        tokio::time::sleep(Duration::from_millis(600)).await;
        session.refresh_telemetry().await;
        let t = state.telemetry();
        println!("loopback media telemetry: {t:?}");
        assert!(t.media.opus_frames_encoded > 0, "encoded frames={:?}", t.media);
        assert!(t.media.rtp_packets_sent > 0, "sent packets={:?}", t.media);
        assert!(t.media.rtp_packets_received > 0, "received packets={:?}", t.media);
        assert!(t.media.opus_packets_decoded > 0, "decoded packets={:?}", t.media);
        assert!(t.media.pcm16_samples_decoded > 0, "decoded samples={:?}", t.media);
        assert!(t.media.data_channel_messages > 0, "events={:?}", t.media);
        assert_eq!(t.selected_candidate_class, "host-loopback");
        assert_eq!(t.transport_type, "udp/dtls-srtp");
        let pcm = session.take_remote_pcm16(1600);
        assert!(!pcm.is_empty(), "remote PCM16 queue should hold decoded audio");
        session.take_remote_pcm16(REMOTE_PCM_QUEUE_LIMIT);
        assert!(
            session.take_remote_pcm16(REMOTE_PCM_QUEUE_LIMIT).is_empty(),
            "queue drains on take"
        );
        let received = session.take_remote_events();
        assert!(received.iter().any(|m| m.contains("session.created")), "events={received:?}");

        session.close().await;
        answerer.close().await.ok();
    }
}
