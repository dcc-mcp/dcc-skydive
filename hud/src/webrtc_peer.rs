//! Media transport only. CueMesh owns signaling, session identity and execution.
use anyhow::{Context, Result, ensure};
use std::{sync::Arc, time::Duration};
use tokio::{sync::mpsc, time::timeout};
use webrtc::{
    api::{
        APIBuilder,
        interceptor_registry::register_default_interceptors,
        media_engine::{MIME_TYPE_OPUS, MediaEngine},
        setting_engine::SettingEngine,
    },
    data_channel::RTCDataChannel,
    interceptor::registry::Registry,
    media::Sample,
    peer_connection::{
        RTCPeerConnection, peer_connection_state::RTCPeerConnectionState as State,
        sdp::session_description::RTCSessionDescription,
    },
    rtp_transceiver::rtp_codec::{RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType},
    track::track_local::track_local_static_sample::TrackLocalStaticSample,
};

pub const FRAME: usize = 960;
pub const RATE: u32 = 48000;
pub struct Peer {
    pc: Arc<RTCPeerConnection>,
    mic: Arc<TrackLocalStaticSample>,
    events: Arc<RTCDataChannel>,
    encoder: opus::Encoder,
    pub audio: mpsc::Receiver<Vec<f32>>,
    pub data: mpsc::Receiver<String>,
}

impl Peer {
    pub async fn new() -> Result<Self> {
        // No video track or desktop capture. Never negotiate a codec we cannot decode.
        let mut media = MediaEngine::default();
        let codec = RTCRtpCodecCapability {
            mime_type: MIME_TYPE_OPUS.into(),
            clock_rate: RATE,
            channels: 2,
            sdp_fmtp_line: "minptime=10;useinbandfec=1".into(),
            ..Default::default()
        };
        media.register_codec(
            RTCRtpCodecParameters {
                capability: codec.clone(),
                payload_type: 111,
                ..Default::default()
            },
            RTPCodecType::Audio,
        )?;
        let registry = register_default_interceptors(Registry::new(), &mut media)?;
        let mut settings = SettingEngine::default();
        settings.set_include_loopback_candidate(cfg!(test));
        let api = APIBuilder::new()
            .with_media_engine(media)
            .with_setting_engine(settings)
            .with_interceptor_registry(registry)
            .build();
        let pc = Arc::new(api.new_peer_connection(Default::default()).await?);
        let mic = Arc::new(TrackLocalStaticSample::new(
            codec,
            "voice".into(),
            "dcc-buddy".into(),
        ));
        let sender = pc.add_track(mic.clone()).await?;
        tokio::spawn(async move {
            let mut buf = [0; 1500];
            while sender.read(&mut buf).await.is_ok() {}
        });
        let (tx, audio) = mpsc::channel(8);
        pc.on_track(Box::new(move |track, _, _| {
            let tx = tx.clone();
            Box::pin(async move {
                let Ok(mut decoder) = opus::Decoder::new(RATE, opus::Channels::Mono) else {
                    return;
                };
                let mut pcm = [0f32; 5760];
                let mut last: Option<u16> = None;
                while let Ok((packet, _)) = track.read_rtp().await {
                    let seq = packet.header.sequence_number;
                    if let Some(prev) = last {
                        let delta = seq.wrapping_sub(prev);
                        if delta == 0 || delta > 32768 {
                            continue;
                        }
                        if delta == 2
                            && let Ok(len) =
                                decoder.decode_float(&packet.payload, &mut pcm[..FRAME], true)
                        {
                            let _ = tx.try_send(pcm[..len].to_vec());
                        }
                    }
                    last = Some(seq);
                    if let Ok(len) = decoder.decode_float(&packet.payload, &mut pcm, false) {
                        if tx.is_closed() {
                            break;
                        }
                        let _ = tx.try_send(pcm[..len].to_vec());
                    }
                }
            })
        }));
        let events = pc.create_data_channel("oai-events", None).await?;
        let (evt, data) = mpsc::channel(128);
        events.on_message(Box::new(move |msg| {
            if msg.is_string
                && msg.data.len() <= 65536
                && let Ok(text) = std::str::from_utf8(&msg.data)
            {
                let _ = evt.try_send(text.to_owned());
            }
            Box::pin(async {})
        }));
        Ok(Self {
            pc,
            mic,
            events,
            audio,
            data,
            encoder: opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip)?,
        })
    }

    async fn gather(&self, desc: RTCSessionDescription) -> Result<String> {
        let mut done = self.pc.gathering_complete_promise().await;
        self.pc.set_local_description(desc).await?;
        timeout(Duration::from_secs(6), done.recv())
            .await
            .context("ICE gathering timed out")?;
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
            "Incomplete media offer"
        );
        Ok(sdp)
    }

    pub async fn offer(&self) -> Result<String> {
        self.gather(self.pc.create_offer(None).await?).await
    }
    pub async fn answer(&self, sdp: String) -> Result<()> {
        self.pc
            .set_remote_description(RTCSessionDescription::answer(sdp)?)
            .await?;
        timeout(Duration::from_secs(15), async {
            loop {
                match self.pc.connection_state() {
                    State::Connected => return Ok(()),
                    State::Failed | State::Closed => anyhow::bail!("RTC connection failed"),
                    _ => tokio::time::sleep(Duration::from_millis(15)).await,
                }
            }
        })
        .await
        .context("RTC handshake timed out")?
    }

    pub fn disconnected(&self) -> bool {
        matches!(
            self.pc.connection_state(),
            State::Disconnected | State::Closed | State::Failed
        )
    }
    pub async fn send(&mut self, pcm: &[f32]) -> Result<()> {
        ensure!(
            pcm.len() == FRAME,
            "One frame must contain 20 ms of mono audio"
        );
        let mut buf = [0u8; 1500];
        let n = self.encoder.encode_float(pcm, &mut buf)?;
        self.mic
            .write_sample(&Sample {
                data: bytes::Bytes::copy_from_slice(&buf[..n]),
                duration: Duration::from_millis(20),
                ..Default::default()
            })
            .await?;
        Ok(())
    }
    pub async fn cancel_audio(&self) -> Result<()> {
        self.events
            .send_text(r#"{"type":"response.cancel"}"#)
            .await?;
        Ok(())
    }
    pub async fn close(&self) {
        let _ = self.pc.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn real_two_way_opus_between_two_rust_peers() -> Result<()> {
        let mut a = Peer::new().await?;
        let mut b = Peer::new().await?;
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
}
