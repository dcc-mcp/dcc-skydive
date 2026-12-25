//! Opus over Rust WebRTC. Only CueMesh negotiates upstream provider sessions.
//! Audio and data channels are bounded and no trace contains SDP, addresses or PCM.
use anyhow::{Context, Result, ensure};
use rtc::{
    crypto::{self, SignatureScheme},
    media::Sample,
    media_stream::MediaStreamTrack,
    peer_connection::{
        certificate::{CertificateParams, RTCCertificate},
        configuration::{
            RTCConfigurationBuilder,
            media_engine::{MIME_TYPE_OPUS, MediaEngine},
        },
        state::RTCPeerConnectionState as State,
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

/// ICE never found a working audio path (e.g. UDP blocked on this network).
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
        // foundation component transport priority address port typ ...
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
pub const RATE: u32 = 48000;
const VOICE_BITRATE_BPS: i32 = 24_000;
const EXPECTED_PACKET_LOSS_PERC: i32 = 15;
const MAX_PLC_FRAMES: usize = 4;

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
    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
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
    events: Arc<dyn DataChannel>,
    reader: tokio::task::JoinHandle<()>,
    encoder: opus::Encoder,
    pub audio: mpsc::Receiver<Vec<f32>>,
    pub data: mpsc::Receiver<String>,
}
impl Peer {
    pub async fn new() -> Result<Self> {
        Self::bind("0.0.0.0:0").await
    }

    async fn bind(address: &str) -> Result<Self> {
        let mut media = MediaEngine::default();
        media.register_default_codecs()?;
        let crypto = crypto::default_provider()?;
        let certificate = RTCCertificate::generate(
            crypto.crypto(),
            SignatureScheme::EcdsaP256Sha256,
            CertificateParams::new(vec!["localhost".into()])?,
        )?;
        let mut config = RTCConfigurationBuilder::new().with_certificates(vec![certificate]);
        if address != "127.0.0.1:0"
            && let Ok(url) = std::env::var("DCC_BUDDY_TURN_URL")
        {
            use rtc::peer_connection::transport::RTCIceServer;
            ensure!(
                (url.starts_with("turn:") || url.starts_with("turns:"))
                    && !url.contains(['@', ' ', '\n', '\r']),
                "{}",
                tr!("voice.rtc.turn_url_invalid")
            );
            config = config.with_ice_servers(vec![RTCIceServer {
                urls: vec![url],
                username: std::env::var("DCC_BUDDY_TURN_USER")
                    .context(tr!("voice.rtc.turn_user_missing"))?,
                credential: std::env::var("DCC_BUDDY_TURN_CREDENTIAL")
                    .context(tr!("voice.rtc.turn_credential_missing"))?,
            }]);
        }
        let conf = config.build();
        let (tx, audio) = mpsc::channel(8);
        let (con, state) = watch::channel(State::New);
        let done = Arc::new(Notify::new());
        let pc: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_media_engine(media)
                .with_configuration(conf)
                .with_handler(Arc::new(Events {
                    done: done.clone(),
                    state: con,
                    audio: tx,
                }))
                .with_udp_addrs(vec![address.to_string()])
                .with_tcp_addrs(vec![address.to_string()])
                .build()
                .await?,
        );
        let codec = RTCRtpCodec {
            mime_type: MIME_TYPE_OPUS.into(),
            clock_rate: RATE,
            channels: 2,
            sdp_fmtp_line: "minptime=10;useinbandfec=1".into(),
            rtcp_feedback: vec![],
        };
        let ssrc = uuid::Uuid::new_v4().as_fields().0.max(1);
        let stream = MediaStreamTrack::new(
            "dcc-buddy".into(),
            "voice".into(),
            "Microphone".into(),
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
        let mic = Arc::new(TrackLocalStaticSample::new(Instant::now(), stream)?);
        pc.add_track(mic.clone()).await?;
        let events = pc.create_data_channel("oai-events", None).await?;
        let (sender, data) = mpsc::channel(128);
        let channel = events.clone();
        let reader = tokio::spawn(async move {
            while let Some(event) = channel.poll().await {
                match event {
                    DataChannelEvent::OnMessage(msg) if msg.data.len() <= 65536 => {
                        if let Ok(text) = std::str::from_utf8(&msg.data) {
                            let _ = sender.try_send(text.to_owned());
                        }
                    }
                    DataChannelEvent::OnClose | DataChannelEvent::OnError => break,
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
            events,
            reader,
            encoder: build_voice_encoder()?,
            audio,
            data,
        })
    }
    async fn gather(&self, desc: RTCSessionDescription) -> Result<String> {
        self.pc.set_local_description(desc).await?;
        let completed = timeout(Duration::from_secs(6), self.done.notified())
            .await
            .is_ok();
        let sdp = self
            .pc
            .local_description()
            .await
            .context("No local SDP")?
            .sdp;
        ensure!(
            sdp.contains("a=candidate:")
                && sdp.contains("m=audio")
                && sdp.contains("m=application"),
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
            // Counts and ports only; never addresses.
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
        Ok(())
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
    pub async fn cancel_audio(&self, response: &str) -> Result<()> {
        let event = serde_json::json!({"type":"response.cancel","response_id":response});
        self.events.send_text(&event.to_string()).await?;
        Ok(())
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

    #[test]
    fn voice_encoder_uses_weak_network_fec_bitrate_and_burst_plc() -> Result<()> {
        let mut encoder = build_voice_encoder()?;
        let mut decoder = opus::Decoder::new(RATE, opus::Channels::Mono)?;
        let tone: Vec<f32> = (0..FRAME).map(|i| (i as f32 * 0.08).sin() * 0.45).collect();
        let mut packets = Vec::new();
        for _ in 0..8 {
            let mut buf = [0u8; 1500];
            let n = encoder.encode_float(&tone, &mut buf)?;
            // 24 kbps @ 20 ms averages ~60 bytes/packet (far smaller than 64 kbps ~160 bytes).
            assert!(n <= 120, "unexpected large VoIP frame: {n} bytes");
            packets.push(buf[..n].to_vec());
        }
        let (tx, mut rx) = mpsc::channel(16);
        let mut pcm = [0f32; 5760];
        // Decode packet 0 cleanly, then simulate single-packet loss (delta=2, FEC) and burst loss (delta=4, PLC).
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
