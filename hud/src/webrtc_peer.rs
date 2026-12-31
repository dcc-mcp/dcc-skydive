//! Tri-track Rust WebRTC engine: Opus 48 kHz audio + optional H.264 (`42e01f`)
//! screen video stream + bounded bidirectional JSON DataChannel (`events` / `oai-events`).
//! Audio, video, and data channels are bounded and no trace contains SDP, addresses, or PCM.

use anyhow::{Context, Result, ensure};
use rtc::{
    crypto::{self, SignatureScheme},
    media::Sample,
    media_stream::MediaStreamTrack,
    peer_connection::{
        certificate::{CertificateParams, RTCCertificate},
        configuration::{
            RTCConfigurationBuilder,
            media_engine::{MIME_TYPE_H264, MIME_TYPE_OPUS, MediaEngine},
        },
        state::RTCPeerConnectionState as State,
        transport::RTCIceServer,
    },
    rtp_transceiver::rtp_sender::{
        RTCRtpCodec, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
    },
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{Notify, mpsc, watch},
    time::timeout,
};
use webrtc::{
    data_channel::{DataChannel, DataChannelEvent},
    media_stream::{
        track_local::static_sample::TrackLocalStaticSample,
        track_remote::{TrackRemote, TrackRemoteEvent},
    },
    peer_connection::{
        PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceGatheringState,
        RTCSessionDescription,
    },
};

pub const FRAME: usize = 960;
pub const RATE: u32 = 48000;
const VOICE_BITRATE_BPS: i32 = 24_000;
const EXPECTED_PACKET_LOSS_PERC: i32 = 15;
const MAX_PLC_FRAMES: usize = 4;
const DEFAULT_H264_PAYLOAD_TYPE: u8 = 102;
const MAX_DATACHANNEL_BYTES: usize = 65_536;

/// Configuration for a Rust WebRTC peer connection.
#[derive(Clone, Debug)]
pub struct PeerConfig {
    /// Advertise and attach a send-only H.264 (`42e01f`) screen video track.
    pub enable_video: bool,
    /// SCTP DataChannel label (`"oai-events"` for OpenAI/Codex, `"events"` for Gemini Live).
    pub data_channel_label: String,
    /// Optional STUN/TURN URLs (in addition to `DCC_BUDDY_TURN_URL`).
    pub stun_urls: Vec<String>,
}

impl Default for PeerConfig {
    fn default() -> Self {
        Self::audio_only()
    }
}

impl PeerConfig {
    #[must_use]
    pub fn audio_only() -> Self {
        Self {
            enable_video: false,
            data_channel_label: "oai-events".into(),
            stun_urls: Vec::new(),
        }
    }

    #[must_use]
    pub fn openai_realtime_video() -> Self {
        Self {
            enable_video: true,
            data_channel_label: "oai-events".into(),
            stun_urls: Vec::new(),
        }
    }

    #[must_use]
    pub fn gemini_live_video() -> Self {
        Self {
            enable_video: true,
            data_channel_label: "events".into(),
            stun_urls: Vec::new(),
        }
    }
}

/// Negotiated `m=video` media section summary extracted from the remote SDP answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct VideoNegotiation {
    pub offered: bool,
    pub accepted: bool,
    pub payload_type: Option<u8>,
    pub codec: Option<String>,
}

/// Inspect a remote SDP answer to determine whether `m=video` was accepted
/// (non-zero port and not `a=inactive`) and resolve the negotiated H.264 payload type.
#[must_use]
pub fn parse_video_negotiation(answer_sdp: &str, offered: bool) -> VideoNegotiation {
    let mut in_video = false;
    let mut port = 0u16;
    let mut inactive = false;
    let mut h264_pts: Vec<u8> = Vec::new();
    let mut preferred_pt: Option<u8> = None;
    let mut first_codec: Option<(u8, String)> = None;

    for raw in answer_sdp.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("m=") {
            in_video = rest.starts_with("video ");
            if in_video {
                port = rest
                    .split_whitespace()
                    .nth(1)
                    .and_then(|p| p.parse::<u16>().ok())
                    .unwrap_or(0);
            }
            continue;
        }
        if !in_video {
            continue;
        }
        if line == "a=inactive" {
            inactive = true;
        } else if let Some(rest) = line.strip_prefix("a=rtpmap:") {
            let mut parts = rest.split_whitespace();
            if let (Some(pt_s), Some(codec_s)) = (parts.next(), parts.next())
                && let Ok(pt) = pt_s.parse::<u8>()
            {
                let name = codec_s.split('/').next().unwrap_or("").to_ascii_uppercase();
                if first_codec.is_none() && !matches!(name.as_str(), "RTX" | "RED" | "ULPFEC") {
                    first_codec = Some((pt, name.clone()));
                }
                if name == "H264" {
                    h264_pts.push(pt);
                }
            }
        } else if let Some(rest) = line.strip_prefix("a=fmtp:") {
            let mut parts = rest.splitn(2, ' ');
            if let (Some(pt_s), Some(params)) = (parts.next(), parts.next())
                && let Ok(pt) = pt_s.parse::<u8>()
                && h264_pts.contains(&pt)
                && params.contains("packetization-mode=1")
                && (params.to_ascii_lowercase().contains("42e01f")
                    || params.to_ascii_lowercase().contains("42001f"))
            {
                preferred_pt.get_or_insert(pt);
            }
        }
    }

    let accepted = offered && port > 0 && !inactive;
    let (payload_type, codec) = if accepted {
        if let Some(pt) = preferred_pt.or_else(|| h264_pts.first().copied()) {
            (Some(pt), Some("H264".into()))
        } else if let Some((pt, name)) = first_codec {
            (Some(pt), Some(name))
        } else {
            (Some(DEFAULT_H264_PAYLOAD_TYPE), Some("H264".into()))
        }
    } else {
        (None, None)
    };

    VideoNegotiation {
        offered,
        accepted,
        payload_type,
        codec,
    }
}

/// ICE never found a working media path (e.g. UDP blocked on this network).
/// Typed so callers can fall back to another media engine.
#[derive(Debug)]
pub struct IceUnreachable(pub String);
impl std::fmt::Display for IceUnreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for IceUnreachable {}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct CandidateSummary {
    pub udp: usize,
    pub tcp: usize,
    pub ports: Vec<u16>,
    pub ice_lite: bool,
}

/// Count remote ICE candidates by transport without retaining any address.
pub fn candidate_summary(sdp: &str) -> CandidateSummary {
    let mut out = CandidateSummary::default();
    for line in sdp.lines() {
        let line = line.trim();
        if line == "a=ice-lite" {
            out.ice_lite = true;
        }
        let Some(rest) = line.strip_prefix("a=candidate:") else {
            continue;
        };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        if fields.len() < 6 {
            continue;
        }
        match fields[2].to_ascii_lowercase().as_str() {
            "udp" => out.udp += 1,
            "tcp" => out.tcp += 1,
            _ => continue,
        }
        if let Ok(port) = fields[5].parse::<u16>()
            && !out.ports.contains(&port)
        {
            out.ports.push(port);
        }
    }
    out
}

fn build_voice_encoder() -> Result<opus::Encoder> {
    let mut encoder = opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip)?;
    encoder.set_bitrate(opus::Bitrate::Bits(VOICE_BITRATE_BPS))?;
    encoder.set_inband_fec(true)?;
    encoder.set_packet_loss_perc(EXPECTED_PACKET_LOSS_PERC)?;
    Ok(encoder)
}

fn conceal_loss(
    decoder: &mut opus::Decoder,
    delta: u16,
    payload: &[u8],
    pcm: &mut [f32; 5760],
    audio: &mpsc::Sender<Vec<f32>>,
) {
    if delta == 2 {
        if let Ok(n) = decoder.decode_float(payload, &mut pcm[..FRAME], true) {
            let _ = audio.try_send(pcm[..n].to_vec());
        }
    } else if (3..=6).contains(&delta) {
        let missing = usize::from(delta - 1).min(MAX_PLC_FRAMES);
        for _ in 0..missing {
            if let Ok(n) = decoder.decode_float(&[], &mut pcm[..FRAME], false) {
                let _ = audio.try_send(pcm[..n].to_vec());
            }
        }
    }
}

struct Events {
    done: Arc<Notify>,
    state: watch::Sender<State>,
    audio: mpsc::Sender<Vec<f32>>,
    #[cfg(test)]
    video_packets: Arc<std::sync::atomic::AtomicU64>,
    #[cfg(test)]
    incoming_dc_tx: mpsc::Sender<String>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Events {
    #[cfg(test)]
    async fn on_ice_connection_state_change(
        &self,
        state: webrtc::peer_connection::RTCIceConnectionState,
    ) {
        eprintln!("ICE {state:?}");
    }
    async fn on_ice_gathering_state_change(&self, status: RTCIceGatheringState) {
        if status == RTCIceGatheringState::Complete {
            self.done.notify_one()
        }
    }
    async fn on_connection_state_change(&self, state: State) {
        #[cfg(test)]
        eprintln!("WebRTC {state:?}");
        self.state.send_replace(state);
    }
    #[cfg(test)]
    async fn on_data_channel(&self, channel: Arc<dyn DataChannel>) {
        let tx = self.incoming_dc_tx.clone();
        tokio::spawn(async move {
            while let Some(event) = channel.poll().await {
                if let DataChannelEvent::OnMessage(msg) = event
                    && let Ok(text) = std::str::from_utf8(&msg.data)
                {
                    let _ = tx.try_send(text.to_owned());
                }
            }
        });
    }
    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        if track.kind().await == RtpCodecKind::Video {
            #[cfg(test)]
            {
                let counter = self.video_packets.clone();
                tokio::spawn(async move {
                    while let Some(event) = track.poll().await {
                        if let TrackRemoteEvent::OnRtpPacket(pkt) = event
                            && !pkt.payload.is_empty()
                        {
                            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                });
            }
            return;
        }
        let audio = self.audio.clone();
        tokio::spawn(async move {
            let Ok(mut decoder) = opus::Decoder::new(RATE, opus::Channels::Mono) else {
                return;
            };
            let mut last: Option<u16> = None;
            let mut pcm = [0f32; 5760];
            while let Some(event) = track.poll().await {
                let TrackRemoteEvent::OnRtpPacket(packet) = event else {
                    continue;
                };
                if packet.payload.is_empty() {
                    continue;
                }
                let seq = packet.header.sequence_number;
                if let Some(prev) = last {
                    let delta = seq.wrapping_sub(prev);
                    if delta == 0 || delta > 32768 {
                        continue;
                    }
                    conceal_loss(&mut decoder, delta, &packet.payload, &mut pcm, &audio);
                }
                last = Some(seq);
                if let Ok(n) = decoder.decode_float(&packet.payload, &mut pcm, false) {
                    if audio.is_closed() {
                        break;
                    }
                    let _ = audio.try_send(pcm[..n].to_vec());
                }
            }
        });
    }
}

pub struct Peer {
    pc: Arc<dyn PeerConnection>,
    state: watch::Receiver<State>,
    done: Arc<Notify>,
    mic: Arc<TrackLocalStaticSample>,
    ssrc: u32,
    screen: Option<Arc<TrackLocalStaticSample>>,
    video_ssrc: u32,
    video_negotiation: VideoNegotiation,
    events: Arc<dyn DataChannel>,
    dc_open: watch::Receiver<bool>,
    dc_label: String,
    reader: tokio::task::JoinHandle<()>,
    encoder: opus::Encoder,
    pub audio: mpsc::Receiver<Vec<f32>>,
    pub data: mpsc::Receiver<String>,
    #[cfg(test)]
    video_packets: Arc<std::sync::atomic::AtomicU64>,
    #[cfg(test)]
    incoming_dc_rx: mpsc::Receiver<String>,
}

impl Peer {
    pub async fn new() -> Result<Self> {
        Self::new_with_config(PeerConfig::audio_only()).await
    }

    pub async fn new_with_config(peer_config: PeerConfig) -> Result<Self> {
        Self::bind_with_config("0.0.0.0:0", peer_config).await
    }

    #[cfg(test)]
    async fn bind(address: &str) -> Result<Self> {
        Self::bind_with_config(address, PeerConfig::audio_only()).await
    }

    async fn bind_with_config(address: &str, peer_config: PeerConfig) -> Result<Self> {
        let mut media = MediaEngine::default();
        media.register_default_codecs()?;
        let crypto = crypto::default_provider()?;
        let certificate = RTCCertificate::generate(
            crypto.crypto(),
            SignatureScheme::EcdsaP256Sha256,
            CertificateParams::new(vec!["localhost".into()])?,
        )?;
        let mut ice_servers: Vec<RTCIceServer> = Vec::new();
        if address != "127.0.0.1:0" {
            for stun in &peer_config.stun_urls {
                if stun.starts_with("stun:") || stun.starts_with("stuns:") {
                    ice_servers.push(RTCIceServer {
                        urls: vec![stun.clone()],
                        ..Default::default()
                    });
                }
            }
            if let Ok(url) = std::env::var("DCC_BUDDY_TURN_URL") {
                ensure!(
                    (url.starts_with("turn:") || url.starts_with("turns:"))
                        && !url.contains(['@', ' ', '\n', '\r']),
                    "{}",
                    tr!("voice.rtc.turn_url_invalid")
                );
                ice_servers.push(RTCIceServer {
                    urls: vec![url],
                    username: std::env::var("DCC_BUDDY_TURN_USER")
                        .context(tr!("voice.rtc.turn_user_missing"))?,
                    credential: std::env::var("DCC_BUDDY_TURN_CREDENTIAL")
                        .context(tr!("voice.rtc.turn_credential_missing"))?,
                });
            }
        }
        let mut config = RTCConfigurationBuilder::new().with_certificates(vec![certificate]);
        if !ice_servers.is_empty() {
            config = config.with_ice_servers(ice_servers);
        }
        let conf = config.build();
        let (tx, audio) = mpsc::channel(8);
        let (con, state) = watch::channel(State::New);
        let done = Arc::new(Notify::new());
        #[cfg(test)]
        let video_packets = Arc::new(std::sync::atomic::AtomicU64::new(0));
        #[cfg(test)]
        let (incoming_dc_tx, incoming_dc_rx) = mpsc::channel(32);

        let pc: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_media_engine(media)
                .with_configuration(conf)
                .with_handler(Arc::new(Events {
                    done: done.clone(),
                    state: con,
                    audio: tx,
                    #[cfg(test)]
                    video_packets: video_packets.clone(),
                    #[cfg(test)]
                    incoming_dc_tx,
                }))
                .with_udp_addrs(vec![address.to_string()])
                .with_tcp_addrs(vec![address.to_string()])
                .build()
                .await?,
        );

        let audio_codec = RTCRtpCodec {
            mime_type: MIME_TYPE_OPUS.into(),
            clock_rate: RATE,
            channels: 2,
            sdp_fmtp_line: "minptime=10;useinbandfec=1".into(),
            rtcp_feedback: vec![],
        };
        let ssrc = uuid::Uuid::new_v4().as_fields().0.max(1);
        let audio_stream = MediaStreamTrack::new(
            "dcc-buddy".into(),
            "voice".into(),
            "Microphone".into(),
            RtpCodecKind::Audio,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(ssrc),
                    ..Default::default()
                },
                codec: audio_codec,
                ..Default::default()
            }],
        );
        let mic = Arc::new(TrackLocalStaticSample::new(Instant::now(), audio_stream)?);
        pc.add_track(mic.clone()).await?;

        let mut video_ssrc = 0u32;
        let screen = if peer_config.enable_video {
            video_ssrc = uuid::Uuid::new_v4().as_fields().0.max(2);
            let video_codec = RTCRtpCodec {
                mime_type: MIME_TYPE_H264.into(),
                clock_rate: 90_000,
                channels: 0,
                sdp_fmtp_line: crate::webrtc_video::H264_CONSTRAINED_BASELINE_FMTP.into(),
                rtcp_feedback: vec![],
            };
            let video_stream = MediaStreamTrack::new(
                "dcc-buddy".into(),
                "screen".into(),
                "Screen".into(),
                RtpCodecKind::Video,
                vec![RTCRtpEncodingParameters {
                    rtp_coding_parameters: RTCRtpCodingParameters {
                        ssrc: Some(video_ssrc),
                        ..Default::default()
                    },
                    codec: video_codec,
                    ..Default::default()
                }],
            );
            let track = Arc::new(TrackLocalStaticSample::new(Instant::now(), video_stream)?);
            pc.add_track(track.clone()).await?;
            Some(track)
        } else {
            None
        };

        let dc_label = if peer_config.data_channel_label.trim().is_empty() {
            "oai-events".to_owned()
        } else {
            peer_config.data_channel_label
        };
        let events = pc.create_data_channel(&dc_label, None).await?;
        let (sender, data) = mpsc::channel(256);
        let (dc_open_tx, dc_open) = watch::channel(false);
        let channel = events.clone();
        let reader = tokio::spawn(async move {
            while let Some(event) = channel.poll().await {
                match event {
                    DataChannelEvent::OnOpen => {
                        dc_open_tx.send_replace(true);
                    }
                    DataChannelEvent::OnMessage(msg) if msg.data.len() <= MAX_DATACHANNEL_BYTES => {
                        if let Ok(text) = std::str::from_utf8(&msg.data) {
                            let _ = sender.try_send(text.to_owned());
                        }
                    }
                    DataChannelEvent::OnClose | DataChannelEvent::OnError => {
                        dc_open_tx.send_replace(false);
                        break;
                    }
                    _ => (),
                }
            }
        });

        Ok(Self {
            pc,
            state,
            done,
            mic,
            ssrc,
            screen,
            video_ssrc,
            video_negotiation: VideoNegotiation {
                offered: peer_config.enable_video,
                accepted: false,
                payload_type: None,
                codec: None,
            },
            events,
            dc_open,
            dc_label,
            reader,
            encoder: build_voice_encoder()?,
            audio,
            data,
            #[cfg(test)]
            video_packets,
            #[cfg(test)]
            incoming_dc_rx,
        })
    }

    async fn gather(&self, desc: RTCSessionDescription) -> Result<String> {
        self.pc.set_local_description(desc).await?;
        let mut completed = timeout(Duration::from_millis(2200), self.done.notified())
            .await
            .is_ok();
        let mut sdp = self
            .pc
            .local_description()
            .await
            .context("No local SDP")?
            .sdp;
        if !completed && !sdp.contains("a=candidate:") {
            completed = timeout(Duration::from_millis(3800), self.done.notified())
                .await
                .is_ok();
            sdp = self
                .pc
                .local_description()
                .await
                .context("No local SDP")?
                .sdp;
        }
        ensure!(
            sdp.contains("a=candidate:")
                && sdp.contains("m=audio")
                && sdp.contains("m=application")
                && (self.screen.is_none() || sdp.contains("m=video")),
            if completed {
                "Incomplete media offer"
            } else {
                "ICE gathering timed out"
            }
        );
        if !completed {
            crate::timing::mark("ice_gather_partial_used");
        }
        Ok(sdp)
    }

    pub async fn offer(&self) -> Result<String> {
        self.gather(self.pc.create_offer(None).await?).await
    }

    pub async fn answer(&mut self, sdp: String) -> Result<()> {
        let remote = candidate_summary(&sdp);
        self.video_negotiation = parse_video_negotiation(&sdp, self.screen.is_some());
        self.pc
            .set_remote_description(RTCSessionDescription::answer(sdp)?)
            .await?;
        let result = timeout(
            Duration::from_secs(22),
            self.state
                .wait_for(|s| matches!(s, State::Connected | State::Closed | State::Failed)),
        )
        .await;
        if result.is_err() {
            use rtc::statistics::{StatsSelector, report::RTCStatsReportEntry};
            let stats = self.pc.get_stats(Instant::now(), StatsSelector::None).await;
            let (mut pairs, mut sent, mut replies) = (0, 0_u64, 0_u64);
            for item in stats.iter() {
                if let RTCStatsReportEntry::IceCandidatePair(pair) = item {
                    pairs += 1;
                    sent += pair.requests_sent;
                    replies += pair.responses_received;
                }
            }
            crate::diag::record(
                "rtc.ice_failed",
                serde_json::json!({
                    "remote_udp": remote.udp,
                    "remote_tcp": remote.tcp,
                    "remote_ports": remote.ports,
                    "ice_lite": remote.ice_lite,
                    "pairs": pairs,
                    "checks": sent,
                    "replies": replies,
                }),
            );
            return Err(IceUnreachable(tr!(
                "voice.rtc.ice_unreachable",
                udp = remote.udp,
                tcp = remote.tcp,
                pairs = pairs,
                sent = sent,
                replies = replies
            ))
            .into());
        }
        let connected = result??;
        ensure!(
            *connected == State::Connected,
            "{}",
            tr!("voice.rtc.connect_failed")
        );
        if self.video_negotiation.offered {
            crate::diag::record(
                "rtc.video_negotiation",
                serde_json::json!({
                    "accepted": self.video_negotiation.accepted,
                    "payload_type": self.video_negotiation.payload_type,
                    "codec": self.video_negotiation.codec,
                    "data_channel": self.dc_label,
                }),
            );
        }
        Ok(())
    }

    /// Wait up to `max_wait` for the SCTP DataChannel to enter the `open` state.
    pub async fn wait_data_channel_open(&mut self, max_wait: Duration) -> bool {
        if *self.dc_open.borrow() {
            return true;
        }
        timeout(max_wait, self.dc_open.wait_for(|&open| open))
            .await
            .is_ok_and(|res| res.is_ok())
    }

    #[must_use]
    pub fn data_channel_open(&self) -> bool {
        *self.dc_open.borrow()
    }

    #[must_use]
    pub fn data_channel_label(&self) -> &str {
        &self.dc_label
    }

    #[must_use]
    #[allow(dead_code)]
    pub const fn video_negotiation(&self) -> &VideoNegotiation {
        &self.video_negotiation
    }

    #[must_use]
    pub const fn video_accepted(&self) -> bool {
        self.video_negotiation.accepted
    }

    pub fn disconnected(&self) -> bool {
        matches!(
            *self.state.borrow(),
            State::Disconnected | State::Closed | State::Failed
        )
    }

    pub async fn send(&mut self, pcm: &[f32]) -> Result<()> {
        ensure!(
            pcm.len() == FRAME,
            "One frame must contain 20 ms of mono audio"
        );
        let mut payload = [0u8; 1500];
        let n = self.encoder.encode_float(pcm, &mut payload)?;
        let sample = Sample {
            data: bytes::Bytes::copy_from_slice(&payload[..n]),
            timestamp: Instant::now(),
            duration: Duration::from_millis(20),
            packet_timestamp: 0,
            prev_dropped_packets: 0,
            prev_padding_packets: 0,
        };
        self.mic.write_sample(self.ssrc, 111, &sample, &[]).await?;
        Ok(())
    }

    /// Write one Annex-B H.264 video access unit onto the negotiated `m=video` RTP track.
    pub async fn send_video_h264(&self, annex_b: &[u8], duration: Duration) -> Result<()> {
        let screen = self
            .screen
            .as_ref()
            .context("video track was not enabled on this WebRTC peer")?;
        ensure!(
            self.video_negotiation.accepted,
            "remote WebRTC peer rejected the m=video track"
        );
        if annex_b.is_empty() {
            return Ok(());
        }
        let pt = self
            .video_negotiation
            .payload_type
            .unwrap_or(DEFAULT_H264_PAYLOAD_TYPE);
        let sample = Sample {
            data: bytes::Bytes::copy_from_slice(annex_b),
            timestamp: Instant::now(),
            duration: duration.max(Duration::from_millis(16)),
            packet_timestamp: 0,
            prev_dropped_packets: 0,
            prev_padding_packets: 0,
        };
        screen
            .write_sample(self.video_ssrc, pt, &sample, &[])
            .await?;
        Ok(())
    }

    /// Send a bounded JSON control/tool/media event over the active SCTP DataChannel.
    pub async fn send_event(&self, event: &serde_json::Value) -> Result<()> {
        let payload = event.to_string();
        ensure!(
            payload.len() <= MAX_DATACHANNEL_BYTES,
            "DataChannel event ({} bytes) exceeds 64 KiB SCTP limit",
            payload.len()
        );
        self.events.send_text(&payload).await?;
        Ok(())
    }

    pub async fn cancel_audio(&self, response: &str) -> Result<()> {
        let event = serde_json::json!({"type":"response.cancel","response_id":response});
        self.send_event(&event).await
    }

    pub async fn close(&self) {
        self.reader.abort();
        let _ = self.pc.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_summary_counts_transports_and_ports_without_addresses() {
        let sdp = "v=0\r\na=ice-lite\r\na=candidate:1 1 udp 2130706431 203.0.113.7 3478 typ host\r\na=candidate:2 1 UDP 2130706431 203.0.113.8 3478 typ host\r\na=candidate:3 1 tcp 1671430143 203.0.113.7 443 typ host tcptype passive\r\na=candidate:bad\r\n";
        let s = candidate_summary(sdp);
        assert_eq!(
            s,
            CandidateSummary {
                udp: 2,
                tcp: 1,
                ports: vec![3478, 443],
                ice_lite: true
            }
        );
        let err = anyhow::Error::from(IceUnreachable("x".into())).context("call");
        assert!(err.chain().any(|c| c.is::<IceUnreachable>()));
    }

    #[test]
    fn parse_video_negotiation_handles_accepted_and_rejected_sdp() {
        let accepted = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nm=video 9 UDP/TLS/RTP/SAVPF 102 108\r\na=recvonly\r\na=rtpmap:102 H264/90000\r\na=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n";
        assert_eq!(
            parse_video_negotiation(accepted, true),
            VideoNegotiation {
                offered: true,
                accepted: true,
                payload_type: Some(102),
                codec: Some("H264".into()),
            }
        );
        let rejected =
            "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nm=video 0 UDP/TLS/RTP/SAVPF 102\r\n";
        assert_eq!(
            parse_video_negotiation(rejected, true),
            VideoNegotiation {
                offered: true,
                accepted: false,
                payload_type: None,
                codec: None,
            }
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn real_two_way_opus_between_two_rust_peers() -> Result<()> {
        let mut a = Peer::bind("127.0.0.1:0").await?;
        let mut b = Peer::bind("127.0.0.1:0").await?;
        let offer = a.offer().await?;
        assert!(!offer.contains("m=video"));
        b.pc.set_remote_description(RTCSessionDescription::offer(offer)?)
            .await?;
        let answer = b.gather(b.pc.create_answer(None).await?).await?;
        a.answer(answer).await?;
        let tone: Vec<_> = (0..FRAME).map(|i| (i as f32 * 0.09).sin() * 0.4).collect();
        let began = std::time::Instant::now();
        let mut observed = [None; 2];
        for _ in 0..120 {
            a.send(&tone).await?;
            b.send(&tone).await?;
            tokio::time::sleep(Duration::from_millis(20)).await;
            for (i, peer) in [&mut a, &mut b].into_iter().enumerate() {
                if let Ok(pcm) = peer.audio.try_recv()
                    && pcm.len() == FRAME
                    && pcm.iter().any(|v| v.abs() > 0.05)
                {
                    observed[i].get_or_insert(began.elapsed());
                }
            }
            if observed.iter().all(Option::is_some) {
                break;
            }
        }
        a.close().await;
        b.close().await;
        eprintln!("first decoded 20 ms Opus frames {observed:?}");
        assert!(observed.iter().all(Option::is_some));
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn real_tri_track_opus_h264_and_datachannel_between_two_rust_peers() -> Result<()> {
        use crate::webrtc_video::{ScreenH264Encoder, ScreenVideoConfig};
        use std::sync::atomic::Ordering;

        let mut cfg = PeerConfig::gemini_live_video();
        cfg.stun_urls.clear();
        let mut a = Peer::bind_with_config("127.0.0.1:0", cfg.clone()).await?;
        let mut b = Peer::bind_with_config("127.0.0.1:0", cfg).await?;

        let offer = a.offer().await?;
        assert!(offer.contains("m=audio"));
        assert!(offer.contains("m=video"));
        assert!(offer.contains("H264/90000"));
        assert!(offer.contains("m=application"));

        b.pc.set_remote_description(RTCSessionDescription::offer(offer)?)
            .await?;
        let answer = b.gather(b.pc.create_answer(None).await?).await?;
        a.answer(answer).await?;
        assert!(a.video_accepted(), "expected remote peer to accept m=video");
        assert!(a.wait_data_channel_open(Duration::from_secs(5)).await);

        // Encode a real H.264 IDR frame with OpenH264 and stream it over m=video RTP!
        let mut enc = ScreenH264Encoder::new(ScreenVideoConfig {
            max_width: 320,
            max_height: 180,
            ..Default::default()
        })?;
        let bgra = vec![0x66u8; 320 * 180 * 4];
        let frame = enc.encode_bgra(&bgra, 320, 180, [0, 0, 320, 180], true)?;
        assert!(frame.is_keyframe);

        a.send_event(&serde_json::json!({
            "event_type": "function_result",
            "call_id": "test_call_1",
            "name": "click",
            "is_error": false,
            "result": {"ok": true, "frame_id": frame.fence.frame_id}
        }))
        .await?;

        for _ in 0..8 {
            a.send_video_h264(&frame.annex_b, Duration::from_millis(100))
                .await?;
            tokio::time::sleep(Duration::from_millis(25)).await;
            if b.video_packets.load(Ordering::Relaxed) > 0 {
                break;
            }
        }

        let dc_msg = timeout(Duration::from_secs(3), b.incoming_dc_rx.recv())
            .await?
            .context("expected DataChannel JSON message on remote peer")?;
        assert!(dc_msg.contains("test_call_1"));
        assert!(
            b.video_packets.load(Ordering::Relaxed) > 0,
            "expected H.264 RTP video packets on remote peer"
        );

        a.close().await;
        b.close().await;
        Ok(())
    }

    #[test]
    fn voice_encoder_uses_weak_network_fec_bitrate_and_burst_plc() -> Result<()> {
        let mut encoder = build_voice_encoder()?;
        let mut decoder = opus::Decoder::new(RATE, opus::Channels::Mono)?;
        let tone: Vec<f32> = (0..FRAME).map(|i| (i as f32 * 0.08).sin() * 0.45).collect();
        let mut packets = Vec::new();
        for _ in 0..8 {
            let mut buf = [0u8; 1500];
            let n = encoder.encode_float(&tone, &mut buf)?;
            assert!(n <= 120, "unexpected large VoIP frame: {n} bytes");
            packets.push(buf[..n].to_vec());
        }
        let (tx, mut rx) = mpsc::channel(16);
        let mut pcm = [0f32; 5760];
        let n0 = decoder.decode_float(&packets[0], &mut pcm, false)?;
        assert_eq!(n0, FRAME);
        conceal_loss(&mut decoder, 2, &packets[2], &mut pcm, &tx);
        assert_eq!(rx.try_recv()?.len(), FRAME);
        conceal_loss(&mut decoder, 4, &packets[6], &mut pcm, &tx);
        for _ in 0..3 {
            assert_eq!(rx.try_recv()?.len(), FRAME);
        }
        assert!(rx.try_recv().is_err());
        Ok(())
    }
}
