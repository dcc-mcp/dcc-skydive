//! Real WebRTC offer/answer peer for the CueMesh Live Call audio path.
//!
//! Uses the shared `webrtc` Rust stack rather than a hand-written SDP. The
//! `oai-events` data channel matches the documented CueMesh/DCC Buddy peer
//! contract; microphone capture and RMS sampling remain local.

use std::sync::Arc;
use std::time::Duration;

use rtc::rtp_transceiver::rtp_sender::RtpCodecKind;
use tokio::sync::Notify;
use tokio::time::timeout;
use webrtc::peer_connection::{
    MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
    RTCIceGatheringState, RTCSessionDescription,
};

pub const REALTIME_EVENTS_CHANNEL: &str = "oai-events";

#[derive(Debug)]
pub struct PeerError(pub String);

impl std::fmt::Display for PeerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

struct GatherHandler {
    complete: Arc<Notify>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for GatherHandler {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            self.complete.notify_waiters();
        }
    }
}

/// Negotiates a real WebRTC SDP offer with an audio transceiver and the
/// `oai-events` data channel. Credentials are never embedded in the SDP offer.
pub async fn create_offer(
    ice_timeout: Duration,
) -> Result<(Arc<dyn PeerConnection>, String), PeerError> {
    let mut media_engine = MediaEngine::default();
    media_engine
        .register_default_codecs()
        .map_err(|e| PeerError(format!("media codecs: {e}")))?;
    let complete = Arc::new(Notify::new());
    let pc: Arc<dyn PeerConnection> = Arc::new(
        PeerConnectionBuilder::new()
            .with_media_engine(media_engine)
            .with_handler(Arc::new(GatherHandler {
                complete: Arc::clone(&complete),
            }))
            .with_udp_addrs(vec!["127.0.0.1:0".to_string()])
            .build()
            .await
            .map_err(|e| PeerError(format!("peer connection: {e}")))?,
    );
    pc.add_transceiver_from_kind(RtpCodecKind::Audio, None)
        .await
        .map_err(|e| PeerError(format!("audio transceiver: {e}")))?;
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
    let _ = timeout(ice_timeout, complete.notified()).await;
    let sdp = pc
        .local_description()
        .await
        .map(|d| d.sdp)
        .filter(|s| s.starts_with("v="))
        .ok_or_else(|| PeerError("ICE gathering produced no SDP offer".to_string()))?;
    Ok((pc, sdp))
}

pub async fn apply_answer(
    pc: &Arc<dyn PeerConnection>,
    answer_sdp: &str,
) -> Result<(), PeerError> {
    if !answer_sdp.trim().starts_with("v=") {
        return Err(PeerError("answer SDP is invalid".to_string()));
    }
    let answer = RTCSessionDescription::answer(answer_sdp.to_string())
        .map_err(|e| PeerError(format!("parse answer SDP: {e}")))?;
    pc.set_remote_description(answer)
        .await
        .map_err(|e| PeerError(format!("set remote description: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn real_webrtc_offer_has_audio_and_events_channel() {
        let (pc, sdp) = create_offer(Duration::from_millis(600))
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
        pc.close().await.ok();
    }
}
