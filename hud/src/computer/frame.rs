use crate::cua::{Lease, Target};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    DynamicImage, GenericImageView, ImageFormat, codecs::jpeg::JpegEncoder, imageops::FilterType,
};
use serde_json::Value;
use std::{
    io::Cursor,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const SLOW_UPLOAD_THRESHOLD: Duration = Duration::from_millis(1200);
static AUTO_WEAK_NETWORK: AtomicBool = AtomicBool::new(false);

/// Adaptive image upload budget. Normalized `[0..999]` coordinates always map
/// against `Frame::size` (exact full-resolution capture pixels), so downsizing
/// the uploaded JPEG preserves click precision while slashing weak-link latency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JpegProfile {
    Standard,
    WeakNetwork,
}

impl JpegProfile {
    pub(crate) fn current() -> Self {
        if AUTO_WEAK_NETWORK.load(Ordering::Relaxed)
            || std::env::var("DCC_BUDDY_WEAK_NETWORK")
                .ok()
                .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
        {
            Self::WeakNetwork
        } else {
            Self::Standard
        }
    }
    fn limits(self) -> (u32, &'static [u8], usize) {
        match self {
            Self::Standard => (1600, &[78, 62, 46], 450_000),
            Self::WeakNetwork => (1280, &[70, 54, 42], 220_000),
        }
    }
}

/// Downshift to `WeakNetwork` JPEG budgets when an image upload takes too long,
/// and return to `Standard` if a fast upload proves bandwidth recovered.
pub(crate) fn note_upload_duration(elapsed: Duration) {
    if elapsed >= SLOW_UPLOAD_THRESHOLD {
        if !AUTO_WEAK_NETWORK.swap(true, Ordering::Relaxed) {
            crate::timing::mark("weak_network_jpeg_enabled");
        }
    } else if elapsed <= Duration::from_millis(450) {
        AUTO_WEAK_NETWORK.store(false, Ordering::Relaxed);
    }
}

pub(super) struct Frame {
    pub id: String,
    pub title: String,
    pub size: [u32; 2],
    pub rect: [i32; 4],
    image: DynamicImage,
}

impl Frame {
    pub async fn read(lease: &mut Lease) -> Result<Self> {
        let state = lease.frame().await?;
        Self::decode_state(&lease.target, state).await
    }

    /// A post-action image is evidence for the next planning step only. It
    /// never substitutes for the fresh comparison immediately before input.
    pub async fn after(lease: &mut Lease, mut receipt: Value, previous: &Self) -> Result<Self> {
        let mut post = receipt["post_snapshot"].take();
        if receipt["observation_required"] == true
            || !post.is_object()
            || !receipt["frame_png"].is_string()
        {
            return Self::read(lease).await;
        }
        ensure!(
            lease.target.matches(&post["observation"])
                && post["observation_id"].is_string()
                && post["observation_id"] != previous.id
                && post["observation_id"] == post["observation"]["observation_id"],
            "动作后画面与窗口或观察编号不匹配，已暂停"
        );
        post["target"] = post["observation"].clone();
        post["frame_png"] = receipt["frame_png"].take();
        let image = Self::decode_state(&lease.target, post).await?;
        crate::timing::mark("post_frame_received");
        if !previous.changed(&image) {
            // Some applications paint only after returning from the input.
            // Re-observe once without ever replaying the command.
            return Self::read(lease).await;
        }
        Ok(image)
    }
    async fn decode_state(target: &Target, mut state: Value) -> Result<Self> {
        ensure!(target.matches(&state["target"]), "目标窗口已变化");
        match state
            .pointer("/desktop_lease/fingerprint/foreground")
            .and_then(Value::as_bool)
        {
            Some(true) => (),
            Some(false) => return Err(crate::cua::FocusLeft.into()),
            None => anyhow::bail!("无法验证目标窗口焦点，已停止"),
        }
        let geometry = &state["coordinate_space"];
        ensure!(
            geometry["kind"] == "exact_window_image_pixels",
            "未取得窗口坐标"
        );
        let width = geometry["width"].as_u64().context("窗口宽度无效")?;
        let height = geometry["height"].as_u64().context("窗口高度无效")?;
        ensure!(
            width >= 128
                && height >= 80
                && width <= 8192
                && height <= 8192
                && width * height <= 34_000_000,
            "当前窗口尺寸不支持视觉操作"
        );
        let rect = serde_json::from_value(geometry["source_rect"].clone())?;
        let id = state["observation_id"]
            .as_str()
            .context("缺少画面编号")?
            .to_owned();
        let Value::String(encoded) = state["frame_png"].take() else {
            anyhow::bail!("未取得 DCC-CUA 窗口画面")
        };
        let size = [width as u32, height as u32];
        let image = tokio::task::spawn_blocking(move || decode(&encoded, size)).await??;
        Ok(Self {
            id,
            title: state["target"]["window_title"]
                .as_str()
                .context("窗口标识不完整")?
                .to_owned(),
            size,
            rect,
            image,
        })
    }
    #[cfg(test)]
    pub fn jpeg_with(&self, profile: JpegProfile) -> Result<String> {
        encode_jpeg(&self.image, self.size, profile)
    }
    pub async fn jpeg_async(&self, profile: JpegProfile) -> Result<String> {
        let image = self.image.clone();
        let size = self.size;
        tokio::task::spawn_blocking(move || encode_jpeg(&image, size, profile)).await?
    }
    pub fn same_surface(&self, other: &Self) -> bool {
        self.same_window(other) && !self.changed(other)
    }
    pub(super) fn same_window(&self, other: &Self) -> bool {
        self.size == other.size && self.title == other.title && self.rect == other.rect
    }
    /// The input receipt can precede the application's repaint. Use the
    /// newest frame for planning, and still revalidate before any next input.
    pub(super) async fn settled(lease: &mut Lease, before: Option<&Self>) -> Result<Self> {
        let started = std::time::Instant::now();
        let mut prior = Self::read(lease).await?;
        for _ in 0..4 {
            let waiting = before.is_some_and(|old| old.same_surface(&prior))
                && started.elapsed() < std::time::Duration::from_millis(450);
            if waiting {
                crate::timing::mark("awaiting_first_repaint");
                tokio::time::sleep(std::time::Duration::from_millis(65)).await;
            }
            let next = Self::read(lease).await?;
            if !prior.same_surface(&next) {
                crate::timing::mark("post_input_repaint");
            } else if !waiting {
                return Ok(next);
            }
            prior = next;
        }
        Ok(prior)
    }
    pub fn changed(&self, other: &Self) -> bool {
        self.size != other.size
            || self.image.color() != other.image.color()
            || self.image.as_bytes() != other.image.as_bytes()
    }
    /// A blinking insertion caret often changes between two observations.
    /// Recheck locally first, still requiring an exact match for admission.
    pub async fn refresh(&self, lease: &mut Lease) -> Result<Self> {
        let mut next = Self::read(lease).await?;
        for _ in 0..2 {
            if self.same_surface(&next)
                || self.size != next.size
                || self.rect != next.rect
                || self.title != next.title
            {
                break;
            }
            // A large change calls for a new plan immediately. A small
            // difference only grants another read, never an action.
            if self
                .image
                .as_bytes()
                .iter()
                .zip(next.image.as_bytes())
                .filter(|(a, b)| a != b)
                .take(2049)
                .count()
                > 2048
            {
                break;
            }
            crate::timing::mark("rechecking_minor_change");
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            next = Self::read(lease).await?;
        }
        Ok(next)
    }
}

fn encode_jpeg(image: &DynamicImage, size: [u32; 2], profile: JpegProfile) -> Result<String> {
    let (max_edge, qualities, budget) = profile.limits();
    let resized = if size[0].max(size[1]) > max_edge {
        image.resize(max_edge, max_edge, FilterType::Triangle)
    } else {
        image.clone()
    };
    let rgb = resized.to_rgb8();
    let mut smallest = None;
    for &quality in qualities {
        let mut bytes = Vec::new();
        JpegEncoder::new_with_quality(&mut bytes, quality).encode_image(&rgb)?;
        if bytes.len() <= budget {
            return Ok(STANDARD.encode(bytes));
        }
        if bytes.len() <= 1_048_576 {
            smallest = Some(bytes);
        }
    }
    if let Some(bytes) = smallest {
        return Ok(STANDARD.encode(bytes));
    }
    anyhow::bail!("当前画面超过模型输入限制，未上传")
}

fn decode(raw: &str, size: [u32; 2]) -> Result<DynamicImage> {
    let png = STANDARD.decode(raw)?;
    ensure!(
        png.len() >= 24 && png.len() <= 32 * 1024 * 1024,
        "无效窗口帧"
    );
    let reader = image::ImageReader::with_format(Cursor::new(&png), ImageFormat::Png);
    ensure!(
        reader.into_dimensions()? == (size[0], size[1]),
        "编码画面尺寸不匹配"
    );
    let image = image::load_from_memory_with_format(&png, ImageFormat::Png)?;
    let mut fingerprint = Vec::with_capacity(192 * 108);
    for y in 0..108 {
        for x in 0..192 {
            let p = image.get_pixel(x * size[0] / 192, y * size[1] / 108);
            let v = ((p[0] as u32 * 3 + p[1] as u32 * 6 + p[2] as u32) / 10) as u8;
            fingerprint.push(v);
        }
    }
    let mid = usize::from(fingerprint[fingerprint.len() / 2]);
    let details = fingerprint
        .iter()
        .filter(|p| mid.abs_diff(**p as usize) > 12)
        .count();
    ensure!(
        details * 250 > fingerprint.len(),
        "窗口仍为空白或未就绪，未发送画面或操作"
    );
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blank_or_mismatched_frames_do_not_authorize_input() {
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(500, 300)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        let encoded = STANDARD.encode(bytes.get_ref());
        assert!(decode(&encoded, [500, 300]).is_err());
        assert!(decode(&encoded, [300, 500]).is_err());
    }

    #[test]
    fn even_a_single_pixel_change_invalidates_a_planned_input() {
        let make = || Frame {
            id: "new".into(),
            title: "test".into(),
            size: [640, 360],
            rect: [0, 0, 640, 360],
            image: DynamicImage::new_rgb8(640, 360),
        };
        let first = make();
        let mut second = make();
        assert!(first.same_surface(&second));
        second.image.as_mut_rgb8().unwrap().get_pixel_mut(531, 273)[1] = 255;
        assert!(first.changed(&second));
        assert!(!first.same_surface(&second));
    }

    #[test]
    fn adaptive_jpeg_profiles_shrink_high_res_uploads_for_weak_networks() {
        // Synthesize a realistic high-detail 1920x1080 UI canvas (toolbars, grids, text-like edges).
        let mut img = image::RgbImage::new(1920, 1080);
        for (x, y, px) in img.enumerate_pixels_mut() {
            let panel = (x / 160 + y / 90) % 2 == 0;
            let edge = x % 24 == 0 || y % 18 == 0;
            let checker = ((x ^ y) & 7) == 0;
            let r = if edge {
                235
            } else if panel {
                38 + ((x * 3) % 40) as u8
            } else {
                64 + ((y * 5) % 50) as u8
            };
            let g = if checker { 190 } else { r.saturating_add(14) };
            let b = if edge { 245 } else { 90 + ((x + y) % 60) as u8 };
            *px = image::Rgb([r, g, b]);
        }
        let dyn_img = DynamicImage::ImageRgb8(img);
        let frame = Frame {
            id: "obs-1".into(),
            title: "DCC Viewport".into(),
            size: [1920, 1080],
            rect: [0, 0, 1920, 1080],
            image: dyn_img.clone(),
        };
        let mut legacy = Vec::new();
        JpegEncoder::new_with_quality(&mut legacy, 86)
            .encode_image(&dyn_img.to_rgb8())
            .unwrap();
        let legacy_b64 = STANDARD.encode(&legacy);
        let std_b64 = frame.jpeg_with(JpegProfile::Standard).unwrap();
        let weak_b64 = frame.jpeg_with(JpegProfile::WeakNetwork).unwrap();
        eprintln!(
            "1080p UI JPEG Base64: legacy={} KB, standard={} KB (-{:.1}%), weak={} KB (-{:.1}%)",
            legacy_b64.len() / 1024,
            std_b64.len() / 1024,
            (1.0 - std_b64.len() as f64 / legacy_b64.len() as f64) * 100.0,
            weak_b64.len() / 1024,
            (1.0 - weak_b64.len() as f64 / legacy_b64.len() as f64) * 100.0,
        );
        assert!(std_b64.len() < legacy_b64.len());
        assert!(weak_b64.len() < std_b64.len());
        // Full-resolution coordinate size is never mutated by JPEG profile downsizing.
        assert_eq!(frame.size, [1920, 1080]);
    }
}
