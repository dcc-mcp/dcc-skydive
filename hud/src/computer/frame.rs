use crate::cua::{Lease, Target};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    DynamicImage, GenericImageView, ImageFormat, codecs::jpeg::JpegEncoder, imageops::FilterType,
};
use serde_json::Value;
use std::{
    io::Cursor,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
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
    FastRoi,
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
            Self::Standard => (1280, &[68, 54, 42], 220_000),
            Self::WeakNetwork => (1024, &[60, 48, 38], 140_000),
            Self::FastRoi => (640, &[58, 46, 36], 60_000),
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
    image: Arc<DynamicImage>,
}

/// Active Coarse-to-Fine Region-of-Interest crop (`0..999` normalized window space).
/// Maps VLM coordinates predicted on the native-resolution zoomed crop back to
/// normalized `0..999` full-window coordinates without losing sub-pixel accuracy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RoiCrop {
    pub norm: [u16; 4],
}

impl RoiCrop {
    pub fn is_full_window(&self) -> bool {
        self.norm[0] <= 5 && self.norm[1] <= 5 && self.norm[2] >= 994 && self.norm[3] >= 994
    }

    pub fn map_point(&self, [lx, ly]: [u16; 2]) -> [u16; 2] {
        let [x1, y1, x2, y2] = self.norm;
        let span_x = u32::from(x2.saturating_sub(x1)).max(1);
        let span_y = u32::from(y2.saturating_sub(y1)).max(1);
        let gx = u32::from(x1) + (u32::from(lx.min(999)) * span_x + 500) / 1000;
        let gy = u32::from(y1) + (u32::from(ly.min(999)) * span_y + 500) / 1000;
        [gx.min(999) as u16, gy.min(999) as u16]
    }

    pub fn unmap_step(&self, step: &mut super::input::Step) {
        use super::input::Step;
        match step {
            Step::Move { point }
            | Step::MiddleClick { point }
            | Step::Click { point, .. }
            | Step::DoubleClick { point }
            | Step::RightClick { point }
            | Step::Scroll { point, .. } => {
                *point = self.map_point(*point);
            }
            Step::Drag { from, to, .. } => {
                *from = self.map_point(*from);
                *to = self.map_point(*to);
            }
            Step::Zoom { rect } | Step::LockRoi { rect } => {
                let p1 = self.map_point([rect[0], rect[1]]);
                let p2 = self.map_point([rect[2], rect[3]]);
                *rect = [p1[0], p1[1], p2[0].max(p1[0] + 1), p2[1].max(p1[1] + 1)];
            }
            _ => {}
        }
    }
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
            "{}",
            tr!("computer.frame_mismatch")
        );
        post["target"] = post["observation"].clone();
        post["frame_png"] = receipt["frame_png"].take();
        let image = Self::decode_state(&lease.target, post).await?;
        crate::timing::mark("post_frame_received");
        if !previous.changed(&image) {
            // Some applications paint only after returning from the input.
            // Give the target one frame to repaint before re-observing once.
            tokio::time::sleep(Duration::from_millis(25)).await;
            return Self::read(lease).await;
        }
        Ok(image)
    }
    async fn decode_state(target: &Target, mut state: Value) -> Result<Self> {
        ensure!(
            target.matches(&state["target"]),
            "{}",
            tr!("computer.frame_window_changed")
        );
        match state
            .pointer("/desktop_lease/fingerprint/foreground")
            .and_then(Value::as_bool)
        {
            Some(true) => (),
            Some(false) => return Err(crate::cua::FocusLeft::default().into()),
            None => anyhow::bail!("{}", tr!("computer.frame_focus_left")),
        }
        let geometry = &state["coordinate_space"];
        ensure!(
            geometry["kind"] == "exact_window_image_pixels",
            "{}",
            tr!("computer.frame_coord_missing")
        );
        let width = geometry["width"]
            .as_u64()
            .context(tr!("computer.frame_width_invalid"))?;
        let height = geometry["height"]
            .as_u64()
            .context(tr!("computer.frame_height_invalid"))?;
        ensure!(
            width >= 128
                && height >= 80
                && width <= 8192
                && height <= 8192
                && width * height <= 34_000_000,
            "{}",
            tr!("computer.frame_size_unsupported")
        );
        let rect = serde_json::from_value(geometry["source_rect"].clone())?;
        let id = state["observation_id"]
            .as_str()
            .context(tr!("computer.frame_id_missing"))?
            .to_owned();
        let Value::String(encoded) = state["frame_png"].take() else {
            anyhow::bail!("{}", tr!("computer.frame_image_missing"))
        };
        let size = [width as u32, height as u32];
        let image = tokio::task::spawn_blocking(move || decode(&encoded, size)).await??;
        Ok(Self {
            id,
            title: state["target"]["window_title"]
                .as_str()
                .context(tr!("computer.frame_title_incomplete"))?
                .to_owned(),
            size,
            rect,
            image: Arc::new(image),
        })
    }
    #[cfg(test)]
    pub fn jpeg_with(&self, profile: JpegProfile) -> Result<String> {
        encode_jpeg(&self.image, self.size, profile)
    }
    /// Launch off-thread JPEG encoding immediately so prompt construction and
    /// read-only probes can run concurrently with image compression.
    pub fn spawn_jpeg(&self, profile: JpegProfile) -> tokio::task::JoinHandle<Result<String>> {
        let image = Arc::clone(&self.image);
        let size = self.size;
        tokio::task::spawn_blocking(move || encode_jpeg(&image, size, profile))
    }
    /// Crop `[x1, y1, x2, y2]` (`0..999` normalized window coordinates) directly
    /// from the full-resolution in-memory RGBA buffer at 1:1 native detail.
    pub fn spawn_roi_jpeg(
        &self,
        roi: RoiCrop,
        profile: JpegProfile,
    ) -> tokio::task::JoinHandle<Result<String>> {
        let image = Arc::clone(&self.image);
        let [w, h] = self.size;
        tokio::task::spawn_blocking(move || {
            let [x1, y1, x2, y2] = roi.norm;
            let px1 =
                ((u64::from(x1) * u64::from(w)) / 1000).min(u64::from(w.saturating_sub(2))) as u32;
            let py1 =
                ((u64::from(y1) * u64::from(h)) / 1000).min(u64::from(h.saturating_sub(2))) as u32;
            let px2 = ((u64::from(x2) * u64::from(w)).div_ceil(1000))
                .clamp(u64::from(px1 + 2), u64::from(w)) as u32;
            let py2 = ((u64::from(y2) * u64::from(h)).div_ceil(1000))
                .clamp(u64::from(py1 + 2), u64::from(h)) as u32;
            let cw = px2 - px1;
            let ch = py2 - py1;
            let cropped = image.crop_imm(px1, py1, cw, ch);
            encode_jpeg(&cropped, [cw, ch], profile)
        })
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
                tokio::time::sleep(std::time::Duration::from_millis(35)).await;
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
    /// Short animation-settle loop for locked ROI fast-loops (40 ms polls up
    /// to 260 ms) so slide/merge transitions settle before capturing.
    pub(super) async fn settled_fast(lease: &mut Lease, before: Option<&Self>) -> Result<Self> {
        let _ = before;
        let started = std::time::Instant::now();
        let mut prior = Self::read(lease).await?;
        while started.elapsed() < Duration::from_millis(260) {
            tokio::time::sleep(Duration::from_millis(40)).await;
            let next = Self::read(lease).await?;
            let changed = adjacent_frame_changed(&prior, &next, 1024);
            prior = next;
            if !changed {
                return Ok(prior);
            }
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
        for _ in 0..1 {
            if self.same_surface(&next)
                || self.size != next.size
                || self.image.color() != next.image.color()
                || self.rect != next.rect
                || self.title != next.title
            {
                break;
            }
            // A large change calls for a new plan immediately. A small
            // difference only grants another read, never an action.
            if diff_bytes_exceeds(self.image.as_bytes(), next.image.as_bytes(), 2048) {
                break;
            }
            crate::timing::mark("rechecking_minor_change");
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            next = Self::read(lease).await?;
        }
        Ok(next)
    }
}

/// Exact byte-difference check with 4 KiB block skipping so `memcmp`/SIMD skips
/// unchanged spans of 4K (33 MB) frames in sub-millisecond time while yielding
/// the identical count boundary as byte-by-byte comparison.
fn adjacent_frame_changed(prior: &Frame, next: &Frame, threshold: usize) -> bool {
    prior.size != next.size
        || prior.image.color() != next.image.color()
        || diff_bytes_exceeds(prior.image.as_bytes(), next.image.as_bytes(), threshold)
}

fn diff_bytes_exceeds(a: &[u8], b: &[u8], limit: usize) -> bool {
    const CHUNK: usize = 4096;
    let mut diff = 0usize;
    let (a_chunks, _) = a.as_chunks::<CHUNK>();
    let (b_chunks, _) = b.as_chunks::<CHUNK>();
    let paired = a_chunks.len().min(b_chunks.len());
    for (ac, bc) in a_chunks[..paired].iter().zip(&b_chunks[..paired]) {
        if ac == bc {
            continue;
        }
        for (&x, &y) in ac.iter().zip(bc.iter()) {
            if x != y {
                diff += 1;
                if diff > limit {
                    return true;
                }
            }
        }
    }
    let tail = paired * CHUNK;
    for (&x, &y) in a[tail..].iter().zip(&b[tail..]) {
        if x != y {
            diff += 1;
            if diff > limit {
                return true;
            }
        }
    }
    diff.saturating_add(a.len().abs_diff(b.len())) > limit
}

fn encode_jpeg(image: &DynamicImage, size: [u32; 2], profile: JpegProfile) -> Result<String> {
    let (max_edge, qualities, budget) = profile.limits();
    let resized_owned;
    let source: &DynamicImage = if size[0].max(size[1]) > max_edge {
        resized_owned = image.resize(max_edge, max_edge, FilterType::Triangle);
        &resized_owned
    } else {
        image
    };
    let rgb_owned;
    let rgb: &image::RgbImage = match source {
        DynamicImage::ImageRgb8(buf) => buf,
        other => {
            rgb_owned = other.to_rgb8();
            &rgb_owned
        }
    };
    let mut smallest = None;
    for &quality in qualities {
        let mut bytes = Vec::with_capacity(budget.min(262_144));
        JpegEncoder::new_with_quality(&mut bytes, quality).encode_image(rgb)?;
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
    anyhow::bail!("{}", tr!("computer.frame_encode_too_large"))
}

#[inline]
fn luma_approx(r: u8, g: u8, b: u8) -> u8 {
    ((u32::from(r) * 3 + u32::from(g) * 6 + u32::from(b)) / 10) as u8
}

/// Zero-allocation direct-stride detail check matching the original 192x108
/// grid against the center-row reference sample `(0, 54 * height / 108)`.
fn has_sufficient_detail(image: &DynamicImage, size: [u32; 2]) -> bool {
    const GRID_X: usize = 192;
    const GRID_Y: usize = 108;
    const SAMPLES: usize = GRID_X * GRID_Y;
    const MIN_DETAILS: usize = SAMPLES / 250 + 1;

    let width = size[0] as usize;
    let height = size[1] as usize;
    let mid_y = 54 * height / GRID_Y;

    let count_from_raw = |raw: &[u8], bpp: usize| -> bool {
        let row_stride = width * bpp;
        let mid_idx = mid_y * row_stride;
        let mid = usize::from(luma_approx(
            raw[mid_idx],
            raw[mid_idx + 1],
            raw[mid_idx + 2],
        ));
        let mut x_offsets = [0usize; GRID_X];
        for (x, slot) in x_offsets.iter_mut().enumerate() {
            *slot = (x * width / GRID_X) * bpp;
        }
        let mut details = 0usize;
        for y in 0..GRID_Y {
            let row = (y * height / GRID_Y) * row_stride;
            for &x_off in &x_offsets {
                let idx = row + x_off;
                let v = luma_approx(raw[idx], raw[idx + 1], raw[idx + 2]) as usize;
                if mid.abs_diff(v) > 12 {
                    details += 1;
                    if details >= MIN_DETAILS {
                        return true;
                    }
                }
            }
        }
        false
    };

    match image {
        DynamicImage::ImageRgb8(buf) => count_from_raw(buf.as_raw(), 3),
        DynamicImage::ImageRgba8(buf) => count_from_raw(buf.as_raw(), 4),
        other => {
            let p_mid = other.get_pixel(0, mid_y as u32);
            let mid = usize::from(luma_approx(p_mid[0], p_mid[1], p_mid[2]));
            let mut details = 0usize;
            for y in 0..GRID_Y as u32 {
                let py = y * size[1] / GRID_Y as u32;
                for x in 0..GRID_X as u32 {
                    let p = other.get_pixel(x * size[0] / GRID_X as u32, py);
                    let v = luma_approx(p[0], p[1], p[2]) as usize;
                    if mid.abs_diff(v) > 12 {
                        details += 1;
                        if details >= MIN_DETAILS {
                            return true;
                        }
                    }
                }
            }
            false
        }
    }
}

fn decode(raw: &str, size: [u32; 2]) -> Result<DynamicImage> {
    let png = STANDARD.decode(raw)?;
    ensure!(
        png.len() >= 24 && png.len() <= 32 * 1024 * 1024,
        "{}",
        tr!("computer.frame_invalid")
    );
    let reader = image::ImageReader::with_format(Cursor::new(&png), ImageFormat::Png);
    ensure!(
        reader.into_dimensions()? == (size[0], size[1]),
        "{}",
        tr!("computer.frame_size_mismatch")
    );
    let image = image::load_from_memory_with_format(&png, ImageFormat::Png)?;
    ensure!(
        has_sufficient_detail(&image, size),
        "{}",
        tr!("computer.frame_blank")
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
        let first = Frame {
            id: "new".into(),
            title: "test".into(),
            size: [640, 360],
            rect: [0, 0, 640, 360],
            image: Arc::new(DynamicImage::new_rgb8(640, 360)),
        };
        let mut modified = DynamicImage::new_rgb8(640, 360);
        modified.as_mut_rgb8().unwrap().get_pixel_mut(531, 273)[1] = 255;
        let second = Frame {
            id: "new".into(),
            title: "test".into(),
            size: [640, 360],
            rect: [0, 0, 640, 360],
            image: Arc::new(modified),
        };
        assert!(first.same_surface(&first));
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
            image: Arc::new(dyn_img.clone()),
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

    #[test]
    fn chunked_4k_diff_and_direct_stride_detail_match_exact_boundaries() {
        let len = 3840 * 2160 * 4; // 4K RGBA (~33.1 MB)
        let a = vec![42u8; len];
        let mut b = a.clone();
        // Blinking caret near bottom-right: 64 bytes differ -> well below 2048 limit.
        for slot in &mut b[len - 512..len - 448] {
            *slot = 255;
        }
        let t0 = std::time::Instant::now();
        let fast_small = diff_bytes_exceeds(&a, &b, 2048);
        let fast_us = t0.elapsed().as_micros();

        let t1 = std::time::Instant::now();
        let naive_small = a
            .iter()
            .zip(b.iter())
            .filter(|(x, y)| x != y)
            .take(2049)
            .count()
            > 2048;
        let naive_us = t1.elapsed().as_micros();
        eprintln!(
            "4K RGBA caret diff (33.1 MB): chunked={} us vs naive={} us",
            fast_us, naive_us
        );
        assert!(!fast_small);
        assert_eq!(fast_small, naive_small);

        // Exact boundary: 2048 differing bytes is NOT exceeding; 2049 IS exceeding.
        let mut edge = a.clone();
        for i in 0..2048 {
            edge[i * 100] ^= 0xff;
        }
        assert!(!diff_bytes_exceeds(&a, &edge, 2048));
        edge[2048 * 100] ^= 0xff;
        assert!(diff_bytes_exceeds(&a, &edge, 2048));

        // Direct-stride detail check agrees on blank vs detailed 4K RGBA frames.
        let blank = DynamicImage::new_rgba8(3840, 2160);
        assert!(!has_sufficient_detail(&blank, [3840, 2160]));
        let mut detailed = image::RgbaImage::from_pixel(3840, 2160, image::Rgba([30, 30, 30, 255]));
        for x in 0..3840 {
            detailed.put_pixel(x, 0, image::Rgba([240, 240, 240, 255]));
        }
        let detailed_img = DynamicImage::ImageRgba8(detailed);
        assert!(has_sufficient_detail(&detailed_img, [3840, 2160]));
    }

    #[test]
    fn fast_roi_profile_stays_compact_and_roi_maps_roundtrip() {
        let img = DynamicImage::ImageRgba8(image::RgbaImage::from_fn(960, 720, |x, y| {
            let cell = ((x / 240) * 4 + (y / 180)) as u8;
            let border = x % 240 < 6 || y % 180 < 6;
            if border {
                image::Rgba([40, 44, 52, 255])
            } else {
                image::Rgba([
                    cell.wrapping_mul(37).wrapping_add(80),
                    cell.wrapping_mul(23).wrapping_add(100),
                    cell.wrapping_mul(53).wrapping_add(60),
                    255,
                ])
            }
        }));
        let b64 = encode_jpeg(&img, [960, 720], JpegProfile::FastRoi).unwrap();
        let weak = encode_jpeg(&img, [960, 720], JpegProfile::WeakNetwork).unwrap();
        let decoded_len = (b64.len() * 3) / 4;
        assert!(
            decoded_len <= 60_000,
            "FastRoi JPEG exceeded 60 KB: {decoded_len}"
        );
        assert!(decoded_len < (weak.len() * 3) / 4);
        let roi = RoiCrop {
            norm: [200, 150, 800, 850],
        };
        assert_eq!(roi.map_point([0, 0]), [200, 150]);
        assert_eq!(roi.map_point([500, 500]), [500, 500]);
        assert_eq!(roi.map_point([999, 999]), [799, 849]);
    }

    #[test]
    fn adjacent_frame_changed_handles_caret_jitter_and_real_motion() {
        let make = |byte: u8| Frame {
            id: "obs-1".into(),
            title: "Test".into(),
            size: [64, 64],
            rect: [0, 0, 64, 64],
            image: Arc::new(DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
                64,
                64,
                image::Rgba([byte, byte, byte, 255]),
            ))),
        };
        let a = make(10);
        let mut jitter_img = image::RgbaImage::from_pixel(64, 64, image::Rgba([10, 10, 10, 255]));
        for x in 0..8 {
            jitter_img.put_pixel(x, 0, image::Rgba([200, 200, 200, 255]));
        }
        let jitter = Frame {
            id: "obs-2".into(),
            title: "Test".into(),
            size: [64, 64],
            rect: [0, 0, 64, 64],
            image: Arc::new(DynamicImage::ImageRgba8(jitter_img)),
        };
        assert!(!adjacent_frame_changed(&a, &jitter, 1024));
        let b = make(90);
        assert!(adjacent_frame_changed(&a, &b, 1024));
    }
}
