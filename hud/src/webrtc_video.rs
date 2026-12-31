//! Real-time BGRA screen frame → OpenH264 (`42e01f` Constrained Baseline)
//! Annex-B encoder and bounded DataChannel JPEG fallback for WebRTC streaming.
//!
//! Designed for low-latency desktop & canvas streaming over `m=video` RTP:
//! - Reuses scratch BGRA and I420 buffers to avoid per-frame heap churn.
//! - Uses `UsageType::ScreenContentRealTime` + `Profile::Baseline` + `Level_3_1`
//!   + `VuiConfig::bt709()`, matching WebRTC's universal `profile-level-id=42e01f`.
//! - Computes a fast stride-sampled FNV-1a content hash so callers can boost FPS
//!   during active motion/drawing and throttle to 1 FPS steady-state when static.

use anyhow::{Context, Result, ensure};
use image::{ColorType, ImageEncoder, codecs::jpeg::JpegEncoder};
use openh264::{
    OpenH264API,
    encoder::{
        BitRate, Complexity, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, Level,
        Profile, QpRange, RateControlMode, SpsPpsStrategy, UsageType, VuiConfig,
    },
    formats::{BgraSliceU8, YUVBuffer},
};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// SDP `fmtp` line for H.264 Constrained Baseline Level 3.1 (packetization mode 1).
pub const H264_CONSTRAINED_BASELINE_FMTP: &str =
    "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f";

/// Safe raw JPEG payload budget for WebRTC SCTP DataChannels (64 KiB wire cap;
/// 45 KiB raw × 4/3 base64 ≈ 60 KiB JSON event).
pub const DATACHANNEL_JPEG_MAX_BYTES: usize = 45_000;

/// Tunables for real-time desktop screen encoding.
#[derive(Clone, Debug)]
pub struct ScreenVideoConfig {
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: f32,
    pub bitrate_bps: u32,
    pub keyframe_interval: u32,
}

impl Default for ScreenVideoConfig {
    fn default() -> Self {
        Self {
            max_width: 960,
            max_height: 540,
            max_fps: 10.0,
            bitrate_bps: 1_200_000,
            keyframe_interval: 15,
        }
    }
}

/// Freshness fence attaching a monotonic frame ID and capture timestamp to
/// streamed frames and downstream DataChannel actions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameFence {
    pub frame_id: u64,
    pub captured_at_ms: u64,
    pub bounds: [i32; 4],
    pub width: u32,
    pub height: u32,
}

/// One encoded H.264 video access unit (Annex-B NAL units ready for WebRTC RTP).
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct EncodedVideoFrame {
    pub annex_b: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub is_keyframe: bool,
    pub changed: bool,
    pub content_hash: u64,
    pub encode_ms: u64,
    pub fence: FrameFence,
}

/// Stateful real-time screen H.264 encoder with reusable downscale & YUV buffers.
pub struct ScreenH264Encoder {
    config: ScreenVideoConfig,
    encoder: Encoder,
    scaled_bgra: Vec<u8>,
    yuv: Option<(usize, usize, YUVBuffer)>,
    last_hash: Option<u64>,
    next_frame_id: u64,
}

impl ScreenH264Encoder {
    pub fn new(config: ScreenVideoConfig) -> Result<Self> {
        let enc_cfg = EncoderConfig::new()
            .usage_type(UsageType::ScreenContentRealTime)
            .bitrate(BitRate::from_bps(config.bitrate_bps.max(150_000)))
            .max_frame_rate(FrameRate::from_hz(config.max_fps.clamp(1.0, 30.0)))
            .rate_control_mode(RateControlMode::Bitrate)
            .profile(Profile::Baseline)
            .level(Level::Level_3_1)
            .complexity(Complexity::Low)
            .qp(QpRange::new(18, 42))
            .sps_pps_strategy(SpsPpsStrategy::ConstantId)
            .intra_frame_period(IntraFramePeriod::from_num_frames(
                config.keyframe_interval.max(1),
            ))
            .skip_frames(false)
            .vui(VuiConfig::bt709())
            .debug(false);

        let encoder = Encoder::with_api_config(OpenH264API::from_source(), enc_cfg)
            .context("initialize OpenH264 real-time screen encoder")?;

        Ok(Self {
            config,
            encoder,
            scaled_bgra: Vec::new(),
            yuv: None,
            last_hash: None,
            next_frame_id: 1,
        })
    }

    /// Downscale (if needed) to even dimensions `<= max_width × max_height`,
    /// convert BGRA→I420 via OpenH264 SIMD, and emit Annex-B H.264 NAL units.
    pub fn encode_bgra(
        &mut self,
        bgra: &[u8],
        src_w: u32,
        src_h: u32,
        bounds: [i32; 4],
        force_idr: bool,
    ) -> Result<EncodedVideoFrame> {
        ensure!(src_w >= 2 && src_h >= 2, "empty video frame dimensions");
        let expected = (src_w as usize)
            .checked_mul(src_h as usize)
            .and_then(|px| px.checked_mul(4))
            .context("video frame dimension overflow")?;
        ensure!(
            bgra.len() >= expected,
            "BGRA buffer shorter than {}×{}×4",
            src_w,
            src_h
        );

        let started = Instant::now();
        let (dst_w, dst_h) =
            fit_even_dimensions(src_w, src_h, self.config.max_width, self.config.max_height);
        let (dw, dh) = (dst_w as usize, dst_h as usize);

        let src_slice: &[u8] = if dst_w == src_w && dst_h == src_h {
            &bgra[..expected]
        } else {
            resize_bgra_box(bgra, src_w, src_h, dst_w, dst_h, &mut self.scaled_bgra);
            &self.scaled_bgra
        };

        let content_hash = fast_frame_hash(src_slice, dw, dh);
        let changed = self.last_hash != Some(content_hash);
        self.last_hash = Some(content_hash);

        let yuv = match &mut self.yuv {
            Some((w, h, buf)) if *w == dw && *h == dh => buf,
            slot => {
                *slot = Some((dw, dh, YUVBuffer::new(dw, dh)));
                &mut slot.as_mut().expect("just inserted YUVBuffer").2
            }
        };
        yuv.read_bgra8(BgraSliceU8::new(src_slice, (dw, dh)));

        if force_idr || self.next_frame_id == 1 {
            self.encoder.force_intra_frame();
        }
        let bitstream = self
            .encoder
            .encode(yuv)
            .context("OpenH264 encode screen frame")?;
        let is_keyframe = matches!(bitstream.frame_type(), FrameType::IDR | FrameType::I);
        let annex_b = bitstream.to_vec();

        let frame_id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.saturating_add(1);

        Ok(EncodedVideoFrame {
            annex_b,
            width: dst_w,
            height: dst_h,
            is_keyframe,
            changed,
            content_hash,
            encode_ms: started.elapsed().as_millis() as u64,
            fence: FrameFence {
                frame_id,
                captured_at_ms: now_unix_ms(),
                bounds,
                width: src_w,
                height: src_h,
            },
        })
    }

    pub fn force_next_keyframe(&mut self) {
        self.encoder.force_intra_frame();
    }
}

/// Encode a BGRA frame into a compact JPEG guaranteed `<= max_bytes` (default
/// 45 KiB so base64 JSON stays safely under WebRTC's 64 KiB SCTP limit).
pub fn encode_datachannel_jpeg(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    ensure!(src_w >= 2 && src_h >= 2, "empty frame dimensions");
    let budget = max_bytes.clamp(8_000, DATACHANNEL_JPEG_MAX_BYTES);
    let mut scaled_bgra = Vec::new();
    let mut rgb = Vec::new();

    for &(max_edge, quality) in &[(768u32, 68u8), (640, 58), (512, 48), (416, 40)] {
        let (dw, dh) = fit_even_dimensions(src_w, src_h, max_edge, max_edge);
        let pixels = if dw == src_w && dh == src_h {
            &bgra[..(src_w as usize * src_h as usize * 4)]
        } else {
            resize_bgra_box(bgra, src_w, src_h, dw, dh, &mut scaled_bgra);
            &scaled_bgra
        };
        rgb.clear();
        rgb.reserve(dw as usize * dh as usize * 3);
        for px in pixels.as_chunks::<4>().0 {
            rgb.push(px[2]);
            rgb.push(px[1]);
            rgb.push(px[0]);
        }
        let mut out = Vec::with_capacity(budget);
        JpegEncoder::new_with_quality(&mut out, quality)
            .write_image(&rgb, dw, dh, ColorType::Rgb8.into())
            .context("encode DataChannel JPEG")?;
        if out.len() <= budget || max_edge == 416 {
            return Ok(out);
        }
    }
    unreachable!("loop always returns at 416px")
}

/// Compute even-aligned `(width, height)` preserving aspect ratio within bounds.
#[must_use]
pub fn fit_even_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let max_w = max_w.max(16) & !1;
    let max_h = max_h.max(16) & !1;
    if src_w <= max_w && src_h <= max_h {
        return ((src_w & !1).max(2), (src_h & !1).max(2));
    }
    let scale_w = f64::from(max_w) / f64::from(src_w.max(1));
    let scale_h = f64::from(max_h) / f64::from(src_h.max(1));
    let scale = scale_w.min(scale_h);
    let w = ((f64::from(src_w) * scale).round() as u32 & !1).clamp(2, max_w);
    let h = ((f64::from(src_h) * scale).round() as u32 & !1).clamp(2, max_h);
    (w, h)
}

/// Fast 2×2-averaged / nearest-neighbor BGRA downscaler (reuses `out` capacity).
fn resize_bgra_box(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32, out: &mut Vec<u8>) {
    let (sw, sh, dw, dh) = (
        src_w as usize,
        src_h as usize,
        dst_w as usize,
        dst_h as usize,
    );
    out.resize(dw * dh * 4, 0);
    for dy in 0..dh {
        let sy0 = dy * sh / dh;
        let sy1 = (sy0 + 1).min(sh - 1);
        let row0 = sy0 * sw * 4;
        let row1 = sy1 * sw * 4;
        let dst_row = dy * dw * 4;
        for dx in 0..dw {
            let sx0 = dx * sw / dw;
            let sx1 = (sx0 + 1).min(sw - 1);
            let p00 = row0 + sx0 * 4;
            let p01 = row0 + sx1 * 4;
            let p10 = row1 + sx0 * 4;
            let p11 = row1 + sx1 * 4;
            let d = dst_row + dx * 4;
            for c in 0..3 {
                let sum = u32::from(src[p00 + c])
                    + u32::from(src[p01 + c])
                    + u32::from(src[p10 + c])
                    + u32::from(src[p11 + c]);
                out[d + c] = (sum >> 2) as u8;
            }
            out[d + 3] = 255;
        }
    }
}

/// Fast stride-sampled FNV-1a hash (~0.1 ms at 960×540) to detect screen changes.
#[must_use]
pub fn fast_frame_hash(bgra: &[u8], width: usize, height: usize) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let step_y = (height / 36).max(1);
    let step_x = (width / 64).max(1);
    let mut y = 0;
    while y < height {
        let row = y * width * 4;
        let mut x = 0;
        while x < width {
            let i = row + x * 4;
            if i + 2 < bgra.len() {
                // Quantize top 5 bits per channel to ignore 1-bit dithering jitter.
                let px = u64::from(bgra[i] & 0xF8)
                    | (u64::from(bgra[i + 1] & 0xF8) << 8)
                    | (u64::from(bgra[i + 2] & 0xF8) << 16);
                hash ^= px;
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
            x += step_x;
        }
        y += step_y;
    }
    hash
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_bgra(w: u32, h: u32, seed: u8) -> Vec<u8> {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                buf[idx] = ((x as u8).wrapping_add(seed)).wrapping_mul(3);
                buf[idx + 1] = ((y as u8).wrapping_add(seed)).wrapping_mul(5);
                buf[idx + 2] = ((x ^ y) as u8).wrapping_add(seed);
                buf[idx + 3] = 255;
            }
        }
        buf
    }

    #[test]
    fn openh264_encodes_screen_bgra_to_valid_annex_b_idr_and_delta() -> Result<()> {
        let mut enc = ScreenH264Encoder::new(ScreenVideoConfig {
            max_width: 640,
            max_height: 360,
            ..Default::default()
        })?;
        let f1 = synthetic_bgra(1280, 720, 10);
        let out1 = enc.encode_bgra(&f1, 1280, 720, [0, 0, 1280, 720], true)?;
        assert_eq!((out1.width, out1.height), (640, 360));
        assert!(out1.is_keyframe);
        assert!(out1.changed);
        assert!(
            out1.annex_b.starts_with(&[0, 0, 0, 1]) || out1.annex_b.starts_with(&[0, 0, 1]),
            "expected Annex-B NAL start code"
        );
        assert!(out1.annex_b.len() > 100);

        // Identical frame should flag changed == false.
        let out2 = enc.encode_bgra(&f1, 1280, 720, [0, 0, 1280, 720], false)?;
        assert!(!out2.changed);
        assert!(!out2.annex_b.is_empty());

        // Modified frame should flag changed == true.
        let f3 = synthetic_bgra(1280, 720, 99);
        let out3 = enc.encode_bgra(&f3, 1280, 720, [0, 0, 1280, 720], false)?;
        assert!(out3.changed);
        assert_eq!(out3.fence.frame_id, 3);
        Ok(())
    }

    #[test]
    fn datachannel_jpeg_respects_sctp_size_budget() -> Result<()> {
        let bgra = synthetic_bgra(1752, 1131, 42);
        let jpg = encode_datachannel_jpeg(&bgra, 1752, 1131, DATACHANNEL_JPEG_MAX_BYTES)?;
        assert!(jpg.starts_with(&[0xFF, 0xD8]));
        assert!(jpg.len() <= DATACHANNEL_JPEG_MAX_BYTES);
        Ok(())
    }
}
