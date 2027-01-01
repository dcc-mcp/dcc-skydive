use crate::cua::{Lease, Target};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    DynamicImage, GenericImageView, ImageFormat, codecs::jpeg::JpegEncoder, imageops::FilterType,
};
use serde_json::Value;
use std::{
    collections::VecDeque,
    io::Cursor,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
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
    LiveFast,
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
            Self::Standard => (1024, &[68, 56, 44], 180_000),
            Self::WeakNetwork => (1024, &[58, 46, 38], 120_000),
            Self::LiveFast => (1024, &[62, 50, 40], 96_000),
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

/// Visual landing crosshair + full drag/stroke polyline painted strictly onto
/// the temporary upload JPEG buffer (never mutating `Frame::image`) so the VLM
/// self-calibrates on the next turn whenever a click, drag, or curve landed
/// off-target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PointerMarker {
    pub x: u32,
    pub y: u32,
    pub from: Option<[u32; 2]>,
    pub path: Vec<[u32; 2]>,
}

#[derive(Clone)]
pub(super) struct Frame {
    pub id: String,
    pub title: String,
    pub size: [u32; 2],
    pub rect: [i32; 4],
    image: Arc<DynamicImage>,
}

/// Bounded rolling ring of distinct transient keyframes captured between turns
/// (during LLM thinking or passive `wait` intervals) so brief briefing cards,
/// notifications, multi-frame slideshows, or swap sequences are preserved in
/// chronological order aligned to the shared session clock (`session_started`).
pub(super) struct FilmstripRing {
    session_started: Instant,
    entries: VecDeque<(Frame, Instant, bool)>,
}

impl Default for FilmstripRing {
    fn default() -> Self {
        Self::new(Instant::now())
    }
}

impl FilmstripRing {
    const MAX_BUFFER: usize = 24;
    const MAX_ENTRIES: usize = 6;
    const MAX_AGE: Duration = Duration::from_secs(18);
    const MIN_INTER_CHANGE: f32 = 0.045;
    const MIN_CURRENT_CHANGE: f32 = 0.055;

    pub fn new(session_started: Instant) -> Self {
        Self {
            session_started,
            entries: VecDeque::new(),
        }
    }

    pub fn has_pinned(&self) -> bool {
        self.entries.iter().any(|(_, _, pinned)| *pinned)
    }

    pub fn observe(&mut self, candidate: Frame, reference: &Frame) -> bool {
        self.observe_inner(candidate, reference, false)
    }

    /// Force-pin a high-priority cross-modal keyframe (e.g., right at desktop
    /// speech onset) so brief visual call/alert banners paired with audio are
    /// never dropped or decimated out of `TEMPORAL_FILMSTRIP`.
    pub fn observe_pinned(&mut self, candidate: Frame, reference: &Frame) -> bool {
        self.observe_inner(candidate, reference, true)
    }

    fn observe_inner(&mut self, candidate: Frame, reference: &Frame, pinned: bool) -> bool {
        if !candidate.same_window(reference) {
            self.entries.clear();
            return false;
        }
        let anchor = self.entries.back().map(|(f, _, _)| f).unwrap_or(reference);
        if !pinned && anchor.change_ratio(&candidate) < Self::MIN_INTER_CHANGE {
            return false;
        }
        self.entries.push_back((candidate, Instant::now(), pinned));
        while self.entries.len() > Self::MAX_BUFFER {
            if let Some(unpinned_idx) = self.entries.iter().position(|(_, _, p)| !*p) {
                self.entries.remove(unpinned_idx);
            } else {
                self.entries.pop_front();
            }
        }
        true
    }

    /// Sample up to `max_slots` distinct keyframes from the rolling history,
    /// prioritizing speech-pinned keyframes first, and drain consumed unpinned
    /// frames so consecutive fast interactive turns never re-upload stale tiles.
    pub fn take_for_upload_bounded(
        &mut self,
        current: &Frame,
        max_slots: usize,
        drain_unpinned: bool,
    ) -> Vec<(Frame, u64, u64)> {
        let now = Instant::now();
        self.entries.retain(|(frame, captured_at, _)| {
            now.saturating_duration_since(*captured_at) <= Self::MAX_AGE
                && frame.same_window(current)
        });
        let valid: Vec<(Frame, u64, u64, bool)> = self
            .entries
            .iter()
            .filter_map(|(frame, captured_at, pinned)| {
                if !*pinned && frame.change_ratio(current) < Self::MIN_CURRENT_CHANGE {
                    return None;
                }
                let age = now.saturating_duration_since(*captured_at);
                let session_ms = captured_at
                    .saturating_duration_since(self.session_started)
                    .as_millis() as u64;
                Some((frame.clone(), session_ms, age.as_millis() as u64, *pinned))
            })
            .collect();
        if drain_unpinned {
            // Once speech-pinned keyframes have been uploaded to the VLM once,
            // consume them so subsequent live turns stay crisp single-frame
            // requests instead of re-uploading stale 6-tile composites for 18s.
            self.entries.clear();
        }
        let cap = max_slots.clamp(1, Self::MAX_ENTRIES);
        if valid.len() <= cap {
            return valid.into_iter().map(|(f, s, a, _)| (f, s, a)).collect();
        }
        let mut keep = vec![false; valid.len()];
        let pinned_indices: Vec<usize> = valid
            .iter()
            .enumerate()
            .filter_map(|(i, (_, _, _, p))| p.then_some(i))
            .collect();
        let max_pinned = cap.div_ceil(2);
        for &idx in pinned_indices.iter().rev().take(max_pinned) {
            keep[idx] = true;
        }
        let mut kept_count = keep.iter().filter(|&&b| b).count();
        let remaining = cap.saturating_sub(kept_count);
        if remaining > 0 {
            let n = valid.len();
            for slot in 0..remaining {
                let idx = if remaining == 1 {
                    n - 1
                } else {
                    (slot * (n - 1)) / (remaining - 1)
                };
                if !keep[idx] {
                    keep[idx] = true;
                    kept_count += 1;
                }
            }
            for idx in (0..n).rev() {
                if kept_count >= cap {
                    break;
                }
                if !keep[idx] {
                    keep[idx] = true;
                    kept_count += 1;
                }
            }
        }
        valid
            .into_iter()
            .enumerate()
            .filter_map(|(i, (f, s, a, _))| keep[i].then_some((f, s, a)))
            .collect()
    }

    #[cfg(test)]
    pub fn take_for_upload(&mut self, current: &Frame) -> Vec<(Frame, u64, u64)> {
        self.take_for_upload_bounded(current, Self::MAX_ENTRIES, false)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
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

    #[cfg(test)]
    pub fn map_point(&self, [lx, ly]: [u16; 2]) -> [u16; 2] {
        self.map_point_from_space([lx, ly], [1000, 1000])
    }

    pub fn map_point_from_space(&self, [lx, ly]: [u16; 2], [sw, sh]: [u32; 2]) -> [u16; 2] {
        let sw = sw.max(1);
        let sh = sh.max(1);
        let [x1, y1, x2, y2] = self.norm;
        let span_x = u32::from(x2.saturating_sub(x1)).max(1);
        let span_y = u32::from(y2.saturating_sub(y1)).max(1);
        let cx = u32::from(lx).min(sw.saturating_sub(1));
        let cy = u32::from(ly).min(sh.saturating_sub(1));
        let gx = u32::from(x1) + (cx * span_x + sw / 2) / sw;
        let gy = u32::from(y1) + (cy * span_y + sh / 2) / sh;
        [gx.min(999) as u16, gy.min(999) as u16]
    }

    pub fn from_space_rect(rect: [u16; 4], [sw, sh]: [u32; 2]) -> Self {
        let full = Self {
            norm: [0, 0, 999, 999],
        };
        let p1 = full.map_point_from_space([rect[0], rect[1]], [sw, sh]);
        let p2 = full.map_point_from_space([rect[2], rect[3]], [sw, sh]);
        Self {
            norm: [
                p1[0],
                p1[1],
                p2[0].max(p1[0].saturating_add(1)).min(999),
                p2[1].max(p1[1].saturating_add(1)).min(999),
            ],
        }
    }

    #[allow(dead_code)]
    pub fn unmap_step(&self, step: &mut super::input::Step) {
        self.unmap_step_from_space(step, [1000, 1000]);
    }

    pub fn unmap_step_from_space(&self, step: &mut super::input::Step, space: [u32; 2]) {
        use super::input::Step;
        match step {
            Step::Move { point }
            | Step::MiddleClick { point }
            | Step::Click { point, .. }
            | Step::DoubleClick { point }
            | Step::RightClick { point }
            | Step::Scroll { point, .. }
            | Step::TrackFollow { point, .. } => {
                *point = self.map_point_from_space(*point, space);
            }
            Step::TrackHold { point, targets, .. } => {
                *point = self.map_point_from_space(*point, space);
                for t in targets {
                    t.point = self.map_point_from_space(t.point, space);
                }
            }
            Step::HoldUntil { rect, .. } => {
                let p1 = self.map_point_from_space([rect[0], rect[1]], space);
                let p2 = self.map_point_from_space([rect[2], rect[3]], space);
                *rect = [p1[0], p1[1], p2[0].max(p1[0] + 1), p2[1].max(p1[1] + 1)];
            }
            Step::WatchTriggers { triggers, .. } => {
                for t in triggers {
                    let p1 = self.map_point_from_space([t.rect[0], t.rect[1]], space);
                    let p2 = self.map_point_from_space([t.rect[2], t.rect[3]], space);
                    t.rect = [p1[0], p1[1], p2[0].max(p1[0] + 1), p2[1].max(p1[1] + 1)];
                }
            }
            Step::WatchLanes { hit_y, lanes, .. } => {
                *hit_y = self.map_point_from_space([0, *hit_y], space)[1];
                for (lx, _) in lanes {
                    *lx = self.map_point_from_space([*lx, 0], space)[0];
                }
            }
            Step::Drag { from, to, .. } => {
                *from = self.map_point_from_space(*from, space);
                *to = self.map_point_from_space(*to, space);
            }
            Step::Stroke { points, .. } => {
                for p in points {
                    *p = self.map_point_from_space(*p, space);
                }
            }
            Step::Zoom { rect } | Step::LockRoi { rect } => {
                let p1 = self.map_point_from_space([rect[0], rect[1]], space);
                let p2 = self.map_point_from_space([rect[2], rect[3]], space);
                *rect = [p1[0], p1[1], p2[0].max(p1[0] + 1), p2[1].max(p1[1] + 1)];
            }
            _ => {}
        }
    }
}

/// Enumerate visible same-PID floating popup / menu / dropdown HWNDs (such as
/// WeChat's `≡` hamburger menu -> `设置`, right-click context menus, or contact
/// search dropdowns) sitting ABOVE `main_hwnd` in Win32 Z-order and intersecting
/// `main_rect`. Returns their physical screen rects `[x, y, w, h]` in top-to-bottom
/// Z-order. Costs `< 0.1 ms` and returns empty on normal frames with no popup open.
#[cfg(windows)]
fn find_same_pid_foreground_popups(pid: u32, main_hwnd: u64, main_rect: [i32; 4]) -> Vec<[i32; 4]> {
    use windows_sys::{
        Win32::{
            Foundation::{HWND, LPARAM, RECT},
            UI::WindowsAndMessaging::{
                EnumWindows, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
            },
        },
        core::BOOL,
    };

    if pid == 0 || main_hwnd == 0 || main_rect[2] <= 0 || main_rect[3] <= 0 {
        return Vec::new();
    }
    if crate::platform::foreground_hwnd() != Some(main_hwnd) {
        return Vec::new();
    }

    struct Ctx {
        pid: u32,
        main_hwnd: u64,
        main_rect: [i32; 4],
        popups: Vec<[i32; 4]>,
    }

    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam as *mut Ctx) };
        let id = hwnd as usize as u64;
        if id == ctx.main_hwnd {
            return 0; // Reached main window; everything below is behind it in Z-order.
        }
        if unsafe { IsWindowVisible(hwnd) } == 0 || unsafe { IsIconic(hwnd) } != 0 {
            return 1;
        }
        let mut w_pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut w_pid) };
        if w_pid != ctx.pid {
            return 1;
        }
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if unsafe { GetWindowRect(hwnd, &mut rc) } == 0 {
            return 1;
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w < 20 || h < 20 {
            return 1;
        }
        let [mx, my, mw, mh] = ctx.main_rect;
        let ix1 = rc.left.max(mx);
        let iy1 = rc.top.max(my);
        let ix2 = rc.right.min(mx + mw);
        let iy2 = rc.bottom.min(my + mh);
        if ix2 - ix1 >= 12 && iy2 - iy1 >= 12 && ctx.popups.len() < 6 {
            ctx.popups.push([ix1, iy1, ix2 - ix1, iy2 - iy1]);
        }
        1
    }

    let mut ctx = Ctx {
        pid,
        main_hwnd,
        main_rect,
        popups: Vec::new(),
    };
    unsafe {
        EnumWindows(Some(visit), (&raw mut ctx) as LPARAM);
    }
    ctx.popups
}

impl Frame {
    #[cfg(windows)]
    async fn from_native(
        pid: u32,
        main_hwnd: u64,
        id: String,
        title: String,
        raw: dcc_cua_sdk::native::NativeCapturedFrame,
    ) -> Result<Self> {
        let size = [raw.width, raw.height];
        let rect = raw.bounds;
        let bgra = raw.bgra;
        let image = tokio::task::spawn_blocking(move || -> Result<DynamicImage> {
            let expected = (size[0] as usize)
                .checked_mul(size[1] as usize)
                .and_then(|p| p.checked_mul(4))
                .context("frame dimensions overflow")?;
            ensure!(bgra.len() >= expected, "native BGRA buffer truncated");
            let mut rgba = vec![0u8; expected];
            for (src, dst) in bgra[..expected]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
            {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = 255;
            }
            // Single-HWND WGC does not include separate top-level `WS_POPUP` menu
            // windows (e.g. WeChat `≡` -> `设置` menu, right-click menus, dropdowns).
            // Composite any active same-PID foreground popups onto `rgba`.
            let popups = find_same_pid_foreground_popups(pid, main_hwnd, rect);
            if !popups.is_empty()
                && rect[2] > 0
                && rect[3] > 0
                && let Ok(desk) = dcc_cua_sdk::native::capture_desktop_frame()
            {
                let [dx, dy, dw, dh] = desk.bounds;
                let desk_need = (desk.width as usize)
                    .saturating_mul(desk.height as usize)
                    .saturating_mul(4);
                if dw > 0 && dh > 0 && desk.bgra.len() >= desk_need {
                    for &[px, py, pw, ph] in popups.iter().rev() {
                        for sy in py..(py + ph) {
                            let fx = ((i64::from(sy - rect[1]) * i64::from(size[1]))
                                / i64::from(rect[3])) as i32;
                            let dsy = ((i64::from(sy - dy) * i64::from(desk.height))
                                / i64::from(dh)) as i32;
                            if fx < 0
                                || fx >= size[1] as i32
                                || dsy < 0
                                || dsy >= desk.height as i32
                            {
                                continue;
                            }
                            for sx in px..(px + pw) {
                                let wx = ((i64::from(sx - rect[0]) * i64::from(size[0]))
                                    / i64::from(rect[2]))
                                    as i32;
                                let dsx = ((i64::from(sx - dx) * i64::from(desk.width))
                                    / i64::from(dw))
                                    as i32;
                                if wx < 0
                                    || wx >= size[0] as i32
                                    || dsx < 0
                                    || dsx >= desk.width as i32
                                {
                                    continue;
                                }
                                let s_off =
                                    ((dsy as usize) * (desk.width as usize) + (dsx as usize)) * 4;
                                let d_off =
                                    ((fx as usize) * (size[0] as usize) + (wx as usize)) * 4;
                                rgba[d_off] = desk.bgra[s_off + 2];
                                rgba[d_off + 1] = desk.bgra[s_off + 1];
                                rgba[d_off + 2] = desk.bgra[s_off];
                                rgba[d_off + 3] = 255;
                            }
                        }
                    }
                }
            }
            let buf = image::RgbaImage::from_raw(size[0], size[1], rgba)
                .context("construct RGBA image from native WGC frame")?;
            Ok(DynamicImage::ImageRgba8(buf))
        })
        .await??;
        Ok(Self {
            id,
            title,
            size,
            rect,
            image: Arc::new(image),
        })
    }

    pub async fn read(lease: &mut Lease) -> Result<Self> {
        #[cfg(windows)]
        if lease.is_native() {
            let (pid, hwnd) = (lease.target.pid, lease.target.window_id);
            let (id, title, raw) = lease.grab_native_frame().await?;
            return Self::from_native(pid, hwnd, id, title, raw).await;
        }
        let state = lease.frame().await?;
        Self::decode_state(&lease.target, state).await
    }

    /// A post-action image is evidence for the next planning step only. It
    /// never substitutes for the fresh comparison immediately before input.
    pub async fn after(
        lease: &mut Lease,
        mut receipt: Value,
        previous: &Self,
        live_surface: bool,
        is_click: bool,
        is_final_substep: bool,
    ) -> Result<Self> {
        #[cfg(not(windows))]
        let _ = (live_surface, is_click, is_final_substep);
        #[cfg(windows)]
        if lease.is_native() {
            let (pid, hwnd) = (lease.target.pid, lease.target.window_id);
            let mut image = if let Some((id, title, raw)) = lease.take_native_post_frame() {
                Self::from_native(pid, hwnd, id, title, raw).await?
            } else {
                Self::read(lease).await?
            };
            crate::timing::mark("post_frame_received");
            if !is_final_substep {
                // Mid-burst substep: keep consecutive burst actions crisp (~40 ms)
                // without waiting for full modal/page transition settling.
                if previous.change_ratio(&image) < 0.004 {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    if let Ok(next) = Self::read(lease).await {
                        image = next;
                    }
                }
                return Ok(image);
            }
            if live_surface && !is_click {
                // On live animated canvases keep stroke/drag turnaround instant,
                // settling only when a genuine full-scene / level swap is in flight.
                if previous.change_ratio(&image) < 0.004 {
                    tokio::time::sleep(Duration::from_millis(45)).await;
                    image = Self::read(lease).await?;
                }
                if previous.change_ratio(&image) >= 0.25 {
                    for _ in 0..4 {
                        tokio::time::sleep(Duration::from_millis(55)).await;
                        let Ok(next) = Self::read(lease).await else {
                            break;
                        };
                        let delta = image.change_ratio(&next);
                        image = next;
                        if delta < 0.035 {
                            break;
                        }
                    }
                }
            } else {
                // EchoCUA-inspired adaptive post-action visual stabilization:
                // probe early (30 ms) so instant desktop UI clicks return immediately,
                // yet still allow CSS/modal transitions (~145 ms total) to start before
                // settling in crisp 40 ms ticks until painting stabilizes (`delta < 0.010`).
                for probe_ms in [30u64, 50, 65] {
                    if previous.change_ratio(&image) >= 0.02 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(probe_ms)).await;
                    image = Self::read(lease).await?;
                }
                if previous.change_ratio(&image) >= 0.02 {
                    for _ in 0..4 {
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        let Ok(next) = Self::read(lease).await else {
                            break;
                        };
                        let delta = image.change_ratio(&next);
                        image = next;
                        if delta < 0.010 {
                            break;
                        }
                    }
                }
            }
            return Ok(image);
        }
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
        Ok(encode_jpeg(&self.image, self.size, profile)?.0)
    }
    /// Launch off-thread JPEG encoding immediately so prompt construction and
    /// read-only probes can run concurrently with image compression.
    #[allow(dead_code)]
    pub fn spawn_jpeg(
        &self,
        profile: JpegProfile,
    ) -> tokio::task::JoinHandle<Result<(String, [u32; 2])>> {
        self.spawn_jpeg_with_marker(profile, None)
    }
    /// Encode the full frame with an optional red crosshair landing marker
    /// drawn only onto the temporary RGB upload buffer.
    #[allow(dead_code)]
    pub fn spawn_jpeg_with_marker(
        &self,
        profile: JpegProfile,
        marker: Option<PointerMarker>,
    ) -> tokio::task::JoinHandle<Result<(String, [u32; 2])>> {
        self.spawn_jpeg_with_overlays(profile, marker, Vec::new())
    }
    /// Encode the full frame with optional pointer landing crosshair AND
    /// live cyan motion-prediction arrows drawn strictly onto the temporary upload buffer.
    /// Returns `(base64_jpeg, [encoded_width, encoded_height])`.
    pub fn spawn_jpeg_with_overlays(
        &self,
        profile: JpegProfile,
        marker: Option<PointerMarker>,
        actors: Vec<super::motion::TrackedActor>,
    ) -> tokio::task::JoinHandle<Result<(String, [u32; 2])>> {
        let h = self.spawn_jpeg_with_filmstrip(profile, marker, actors, Vec::new());
        tokio::spawn(async move {
            let (b64, main_dims, _) = h.await??;
            Ok((b64, main_dims))
        })
    }

    /// Encode the full frame with optional overlays plus 1-6 intermediate
    /// keyframes composited BELOW the main frame (`y >= main_h`) so transient
    /// cards/briefings stay readable with ZERO coordinate shift on the main frame.
    /// Returns `(base64_jpeg, [main_width, main_height], composite_jpeg_height)`.
    pub fn spawn_jpeg_with_filmstrip(
        &self,
        profile: JpegProfile,
        marker: Option<PointerMarker>,
        actors: Vec<super::motion::TrackedActor>,
        filmstrip: Vec<(Frame, u64, u64)>,
    ) -> tokio::task::JoinHandle<Result<(String, [u32; 2], u32)>> {
        let image = Arc::clone(&self.image);
        let size = self.size;
        let strip_sources: Vec<(Arc<DynamicImage>, u64)> = filmstrip
            .into_iter()
            .take(FilmstripRing::MAX_ENTRIES)
            .map(|(f, session_ms, _age_ms)| (Arc::clone(&f.image), session_ms))
            .collect();
        tokio::task::spawn_blocking(move || {
            encode_jpeg_with_filmstrip(
                &image,
                size,
                profile,
                marker.as_ref(),
                &actors,
                &strip_sources,
            )
        })
    }
    /// Fast downsampled 96×54 grayscale luma grid (`~0.3 ms`) for live motion tracking.
    pub fn luma_grid(&self) -> super::motion::LumaGrid {
        super::motion::LumaGrid::from_image(&self.image, self.size)
    }
    /// Higher-resolution `256×172` luma grid (`< 0.5 ms`) for sub-millisecond
    /// Local-Patch Visual Servoing right before input dispatch.
    pub fn servo_grid(&self) -> super::motion::VisualServoGrid {
        super::motion::VisualServoGrid::from_image(&self.image, self.size)
    }
    /// Crop `[x1, y1, x2, y2]` (`0..999` normalized window coordinates) directly
    /// from the full-resolution in-memory RGBA buffer at 1:1 native detail.
    pub fn spawn_roi_jpeg_with_marker(
        &self,
        roi: RoiCrop,
        profile: JpegProfile,
        marker: Option<PointerMarker>,
    ) -> tokio::task::JoinHandle<Result<(String, [u32; 2])>> {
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
            let roi_marker = marker.and_then(|m| {
                if m.x >= px1 && m.x < px2 && m.y >= py1 && m.y < py2 {
                    let from = m.from.and_then(|[fx, fy]| {
                        (fx >= px1 && fx < px2 && fy >= py1 && fy < py2)
                            .then(|| [fx - px1, fy - py1])
                    });
                    let path = m
                        .path
                        .into_iter()
                        .filter(|&[px, py]| px >= px1 && px < px2 && py >= py1 && py < py2)
                        .map(|[px, py]| [px - px1, py - py1])
                        .collect();
                    Some(PointerMarker {
                        x: m.x - px1,
                        y: m.y - py1,
                        from,
                        path,
                    })
                } else {
                    None
                }
            });
            encode_jpeg_with_marker(&cropped, [cw, ch], profile, roi_marker.as_ref())
        })
    }
    pub fn same_surface(&self, other: &Self) -> bool {
        self.same_window(other) && !self.changed(other)
    }
    /// Fast direct-stride visual difference ratio (`0.0..=1.0`) sampled on a
    /// 192×108 grid so 60 fps games, clocks, and timers can be separated from
    /// genuine scene switches or popups in sub-millisecond time.
    pub fn change_ratio(&self, other: &Self) -> f32 {
        if self.size != other.size || self.image.color() != other.image.color() {
            return 1.0;
        }
        frame_change_ratio(&self.image, &other.image, self.size)
    }
    /// Sub-millisecond localized delta bounding box (`[x1, y1, x2, y2]` in
    /// `[sw, sh]` space plus changed fraction) computed on the `96×54` luma
    /// grid. Returned only when a meaningful localized UI region updated
    /// (`0.6%..=28%` changed), focusing the VLM on newly arrived cards/prompts.
    pub fn changed_bounds(&self, other: &Self, [sw, sh]: [u32; 2]) -> Option<([u32; 4], f32)> {
        if !self.same_window(other) || sw < 16 || sh < 16 {
            return None;
        }
        let a = self.luma_grid();
        let b = other.luma_grid();
        let mut min_x = super::motion::GRID_W;
        let mut min_y = super::motion::GRID_H;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        let mut changed = 0usize;
        for gy in 0..super::motion::GRID_H {
            let row = gy * super::motion::GRID_W;
            for gx in 0..super::motion::GRID_W {
                if a.cells[row + gx].abs_diff(b.cells[row + gx]) > 18 {
                    changed += 1;
                    min_x = min_x.min(gx);
                    min_y = min_y.min(gy);
                    max_x = max_x.max(gx);
                    max_y = max_y.max(gy);
                }
            }
        }
        let ratio = changed as f32 / (super::motion::GRID_W * super::motion::GRID_H) as f32;
        if !(0.006..=0.28).contains(&ratio) || max_x < min_x || max_y < min_y {
            return None;
        }
        let x1 = (min_x as u32 * sw) / super::motion::GRID_W as u32;
        let y1 = (min_y as u32 * sh) / super::motion::GRID_H as u32;
        let x2 = (((max_x + 1) as u32 * sw) / super::motion::GRID_W as u32).min(sw - 1);
        let y2 = (((max_y + 1) as u32 * sh) / super::motion::GRID_H as u32).min(sh - 1);
        Some(([x1, y1, x2, y2], ratio))
    }
    /// Decide whether a freshly captured frame is still compatible with a step
    /// planned on `self`. Always enforces exact window identity (`same_window`).
    /// - Static windows absorb tiny cursor/clock jitter (`<= 2048 B` or `<= 2%`).
    /// - Live animated windows (`live_surface = true`, e.g. 60 fps games/video)
    ///   admit bounded motion (`< 45%` changed) while still blocking scene/modal swaps.
    pub fn surface_admissible(&self, fresh: &Self, live_surface: bool) -> bool {
        if !self.same_window(fresh) || self.image.color() != fresh.image.color() {
            return false;
        }
        if !self.changed(fresh) {
            return true;
        }
        if live_surface {
            return self.change_ratio(fresh) < 0.45;
        }
        !diff_bytes_exceeds(self.image.as_bytes(), fresh.image.as_bytes(), 2048)
            || self.change_ratio(fresh) <= 0.02
    }
    /// Detect cold-painted / uninitialized uniform solid viewports (e.g., a
    /// freshly spawned Chromium/Electron/DCC GPU surface rendering flat black
    /// or gray before its first swapchain present). Skips the top 56 px
    /// titlebar and 12 px borders so standard window chrome does not mask a
    /// blank client area.
    pub(super) fn is_uniform_blank(&self) -> bool {
        let [w, h] = self.size;
        if w < 120 || h < 120 {
            return false;
        }
        let x0 = 12u32.min(w / 4);
        let x1 = w.saturating_sub(12).max(x0 + 1);
        let y0 = 56u32.min(h / 3);
        let y1 = h.saturating_sub(12).max(y0 + 1);
        let cx = (x0 + x1) / 2;
        let cy = (y0 + y1) / 2;
        let ref_px = self.image.get_pixel(cx, cy).0;
        let mut same = 0u32;
        let mut total = 0u32;
        const GX: u32 = 16;
        const GY: u32 = 10;
        for gy in 0..GY {
            let y = y0 + (gy * (y1 - y0)) / GY;
            for gx in 0..GX {
                let x = x0 + (gx * (x1 - x0)) / GX;
                let p = self.image.get_pixel(x, y).0;
                let diff = i32::from(p[0]).abs_diff(i32::from(ref_px[0]))
                    + i32::from(p[1]).abs_diff(i32::from(ref_px[1]))
                    + i32::from(p[2]).abs_diff(i32::from(ref_px[2]));
                if diff <= 12 {
                    same += 1;
                }
                total += 1;
            }
        }
        total > 0 && (same as f32 / total as f32) >= 0.96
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
    /// Capture a sparse RGB template from this frame at `point` (mapped from
    /// `space`) so 60 Hz visual trackers (`track_follow`, `track_hold`) can
    /// immediately re-locate an object that moved during VLM inference.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn capture_sparse_patch(
        &self,
        point: [u16; 2],
        space: [u32; 2],
        radius: i32,
        step: i32,
    ) -> super::reflex::SparseTemplate {
        let sw = space[0].max(2);
        let sh = space[1].max(2);
        let tw = self.size[0].max(2);
        let th = self.size[1].max(2);
        let cx = (((u64::from(u32::from(point[0]).min(sw - 1)) * u64::from(tw)
            + u64::from(sw / 2))
            / u64::from(sw))
        .min(u64::from(tw - 1))) as i32;
        let cy = (((u64::from(u32::from(point[1]).min(sh - 1)) * u64::from(th)
            + u64::from(sh / 2))
            / u64::from(sh))
        .min(u64::from(th - 1))) as i32;
        let mut points = Vec::new();
        let mut dy = -radius;
        while dy <= radius {
            let py = (cy + dy).clamp(0, th as i32 - 1) as u32;
            let mut dx = -radius;
            while dx <= radius {
                let px = (cx + dx).clamp(0, tw as i32 - 1) as u32;
                let p = self.image.get_pixel(px, py);
                points.push((dx, dy, [p[0], p[1], p[2]]));
                dx += step;
            }
            dy += step;
        }
        super::reflex::SparseTemplate { points }
    }

    /// Sample the dominant saturated outer-rim accent RGB `[R, G, B]` of a UI
    /// capsule directly from this exact VLM decision frame (`t = 0`), preventing
    /// mid-inference L4/L5 row swaps from corrupting target-to-color bindings.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn capture_capsule_accent(&self, point: [u16; 2], space: [u32; 2]) -> Option<[u8; 3]> {
        let sw = space[0].max(2);
        let sh = space[1].max(2);
        let tw = self.size[0].max(2) as i32;
        let th = self.size[1].max(2) as i32;
        let cx = (((u64::from(u32::from(point[0]).min(sw - 1)) * u64::from(tw as u32)
            + u64::from(sw / 2))
            / u64::from(sw))
        .min(u64::from(tw as u32 - 1))) as i32;
        let cy = (((u64::from(u32::from(point[1]).min(sh - 1)) * u64::from(th as u32)
            + u64::from(sh / 2))
            / u64::from(sh))
        .min(u64::from(th as u32 - 1))) as i32;
        let mut rs = Vec::new();
        let mut gs = Vec::new();
        let mut bs = Vec::new();
        let mut sample = |dx: i32, dy: i32| {
            let px = (cx + dx).clamp(0, tw - 1) as u32;
            let py = (cy + dy).clamp(0, th - 1) as u32;
            let p = self.image.get_pixel(px, py);
            let (r, g, b) = (p[0], p[1], p[2]);
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            if max_c >= 120 && max_c.saturating_sub(min_c) >= 20 {
                rs.push(r);
                gs.push(g);
                bs.push(b);
            }
        };
        for dy in [-36, -30, -24, -18, 18, 24, 30, 36] {
            for dx in [-72, -54, -36, -18, 0, 18, 36, 54, 72] {
                sample(dx, dy);
            }
        }
        for dy in [-12, 0, 12] {
            for dx in [-102, -88, -76, 76, 88, 102] {
                sample(dx, dy);
            }
        }
        if rs.len() < 6 {
            return None;
        }
        rs.sort_unstable();
        gs.sort_unstable();
        bs.sort_unstable();
        let mid = rs.len() / 2;
        Some([rs[mid], gs[mid], bs[mid]])
    }

    /// Build a compact downscaled BGRA replay snapshot (`~450–550 px` wide)
    /// directly from this already-decoded frame so VLM-latency visual replay
    /// starts on the exact pixels the model observed (`frame 0`).
    #[cfg(windows)]
    pub fn to_think_replay_frame(
        &self,
        captured_at: std::time::Instant,
    ) -> super::reflex::ThinkReplayFrame {
        let rgba = self.image.to_rgba8();
        let (w, h) = rgba.dimensions();
        super::reflex::ThinkReplayFrame::from_rgba_downsampled(captured_at, w, h, rgba.as_raw())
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

fn paint_pointer_marker(rgb: &mut image::RgbImage, orig_size: [u32; 2], marker: &PointerMarker) {
    let (rw, rh) = rgb.dimensions();
    if rw < 4 || rh < 4 || orig_size[0] == 0 || orig_size[1] == 0 {
        return;
    }
    let scale = |x: u32, y: u32| -> (i32, i32) {
        let sx = ((u64::from(x) * u64::from(rw)) / u64::from(orig_size[0])).min(u64::from(rw - 1))
            as i32;
        let sy = ((u64::from(y) * u64::from(rh)) / u64::from(orig_size[1])).min(u64::from(rh - 1))
            as i32;
        (sx, sy)
    };
    let mut put = |x: i32, y: i32, color: [u8; 3]| {
        if x >= 0 && y >= 0 && (x as u32) < rw && (y as u32) < rh {
            rgb.put_pixel(x as u32, y as u32, image::Rgb(color));
        }
    };
    let mut draw_seg = |(sx, sy): (i32, i32), (ex, ey): (i32, i32), color: [u8; 3]| {
        let steps = ((ex - sx).abs().max((ey - sy).abs()) / 3).clamp(1, 200);
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            let px = (sx as f32 + (ex - sx) as f32 * t).round() as i32;
            let py = (sy as f32 + (ey - sy) as f32 * t).round() as i32;
            for oy in -1..=1 {
                for ox in -1..=1 {
                    put(px + ox, py + oy, color);
                }
            }
        }
    };
    let (mx, my) = scale(marker.x, marker.y);
    if marker.path.len() >= 2 {
        let scaled: Vec<(i32, i32)> = marker.path.iter().map(|&[x, y]| scale(x, y)).collect();
        for seg in scaled.windows(2) {
            draw_seg(seg[0], seg[1], [255, 145, 0]);
        }
        if let Some(&(sx, sy)) = scaled.first() {
            for oy in -4..=4 {
                for ox in -4..=4 {
                    let d2 = ox * ox + oy * oy;
                    if (9..=18).contains(&d2) {
                        put(sx + ox, sy + oy, [255, 255, 255]);
                    } else if d2 < 9 {
                        put(sx + ox, sy + oy, [255, 120, 0]);
                    }
                }
            }
        }
    } else if let Some([fx, fy]) = marker.from {
        let (sx, sy) = scale(fx, fy);
        draw_seg((sx, sy), (mx, my), [255, 145, 0]);
        for oy in -4..=4 {
            for ox in -4..=4 {
                let d2 = ox * ox + oy * oy;
                if (9..=18).contains(&d2) {
                    put(sx + ox, sy + oy, [255, 255, 255]);
                } else if d2 < 9 {
                    put(sx + ox, sy + oy, [255, 120, 0]);
                }
            }
        }
    }
    // High-contrast white halo + red crosshair reticle at landing site.
    for d in -14..=14 {
        for off in -2..=2 {
            put(mx + d, my + off, [255, 255, 255]);
            put(mx + off, my + d, [255, 255, 255]);
        }
    }
    for d in -12..=12 {
        for off in -1..=1 {
            put(mx + d, my + off, [235, 32, 32]);
            put(mx + off, my + d, [235, 32, 32]);
        }
    }
    for oy in -3..=3 {
        for ox in -3..=3 {
            if ox * ox + oy * oy <= 9 {
                put(mx + ox, my + oy, [255, 255, 255]);
            }
        }
    }
    for oy in -1..=1 {
        for ox in -1..=1 {
            put(mx + ox, my + oy, [220, 0, 0]);
        }
    }
}

fn frame_change_ratio(a: &DynamicImage, b: &DynamicImage, size: [u32; 2]) -> f32 {
    const GRID_X: usize = 192;
    const GRID_Y: usize = 108;
    const SAMPLES: usize = GRID_X * GRID_Y;
    let width = size[0] as usize;
    let height = size[1] as usize;
    if width == 0 || height == 0 {
        return 1.0;
    }
    let ratio_from_raw = |raw_a: &[u8], raw_b: &[u8], bpp: usize| -> f32 {
        if raw_a.len() != raw_b.len() || raw_a.len() < width * height * bpp {
            return 1.0;
        }
        let row_stride = width * bpp;
        let mut x_offsets = [0usize; GRID_X];
        for (x, slot) in x_offsets.iter_mut().enumerate() {
            *slot = (x * width / GRID_X) * bpp;
        }
        let mut changed = 0usize;
        for y in 0..GRID_Y {
            let row = (y * height / GRID_Y) * row_stride;
            for &x_off in &x_offsets {
                let idx = row + x_off;
                let dr = raw_a[idx].abs_diff(raw_b[idx]);
                let dg = raw_a[idx + 1].abs_diff(raw_b[idx + 1]);
                let db = raw_a[idx + 2].abs_diff(raw_b[idx + 2]);
                if dr.max(dg).max(db) > 14 {
                    changed += 1;
                }
            }
        }
        changed as f32 / SAMPLES as f32
    };
    match (a, b) {
        (DynamicImage::ImageRgb8(ba), DynamicImage::ImageRgb8(bb)) => {
            ratio_from_raw(ba.as_raw(), bb.as_raw(), 3)
        }
        (DynamicImage::ImageRgba8(ba), DynamicImage::ImageRgba8(bb)) => {
            ratio_from_raw(ba.as_raw(), bb.as_raw(), 4)
        }
        _ => {
            let mut changed = 0usize;
            for y in 0..GRID_Y as u32 {
                let py = y * size[1] / GRID_Y as u32;
                for x in 0..GRID_X as u32 {
                    let px = x * size[0] / GRID_X as u32;
                    let pa = a.get_pixel(px, py);
                    let pb = b.get_pixel(px, py);
                    let dr = pa[0].abs_diff(pb[0]);
                    let dg = pa[1].abs_diff(pb[1]);
                    let db = pa[2].abs_diff(pb[2]);
                    if dr.max(dg).max(db) > 14 {
                        changed += 1;
                    }
                }
            }
            changed as f32 / SAMPLES as f32
        }
    }
}

#[cfg(test)]
fn encode_jpeg(
    image: &DynamicImage,
    size: [u32; 2],
    profile: JpegProfile,
) -> Result<(String, [u32; 2])> {
    encode_jpeg_with_marker(image, size, profile, None)
}

fn encode_jpeg_with_marker(
    image: &DynamicImage,
    size: [u32; 2],
    profile: JpegProfile,
    marker: Option<&PointerMarker>,
) -> Result<(String, [u32; 2])> {
    encode_jpeg_with_overlays(image, size, profile, marker, &[])
}

fn encode_jpeg_with_overlays(
    image: &DynamicImage,
    size: [u32; 2],
    profile: JpegProfile,
    marker: Option<&PointerMarker>,
    actors: &[super::motion::TrackedActor],
) -> Result<(String, [u32; 2])> {
    let (b64, dims, _) = encode_jpeg_with_filmstrip(image, size, profile, marker, actors, &[])?;
    Ok((b64, dims))
}

fn encode_jpeg_with_filmstrip(
    image: &DynamicImage,
    size: [u32; 2],
    profile: JpegProfile,
    marker: Option<&PointerMarker>,
    actors: &[super::motion::TrackedActor],
    filmstrip: &[(Arc<DynamicImage>, u64)],
) -> Result<(String, [u32; 2], u32)> {
    let (max_edge, qualities, base_budget) = profile.limits();
    let resized_owned;
    let source: &DynamicImage = if size[0].max(size[1]) > max_edge {
        resized_owned = image.resize(max_edge, max_edge, FilterType::Triangle);
        &resized_owned
    } else {
        image
    };
    let mut rgb_owned;
    let main_rgb: &image::RgbImage = if marker.is_some() || !actors.is_empty() {
        rgb_owned = source.to_rgb8();
        if !actors.is_empty() {
            super::motion::paint_motion_overlay(&mut rgb_owned, actors);
        }
        if let Some(m) = marker {
            paint_pointer_marker(&mut rgb_owned, size, m);
        }
        &rgb_owned
    } else {
        match source {
            DynamicImage::ImageRgb8(buf) => buf,
            other => {
                rgb_owned = other.to_rgb8();
                &rgb_owned
            }
        }
    };
    let main_dims = [main_rgb.width(), main_rgb.height()];
    let composite_owned;
    let (encode_target, budget): (&image::RgbImage, usize) = if filmstrip.is_empty() {
        (main_rgb, base_budget)
    } else {
        composite_owned = append_filmstrip_below(main_rgb, filmstrip);
        let extra = if filmstrip.len() > 6 {
            115_000
        } else if filmstrip.len() > 3 {
            85_000
        } else {
            55_000
        };
        (&composite_owned, (base_budget + extra).min(310_000))
    };
    let composite_h = encode_target.height();
    let mut smallest = None;
    for &quality in qualities {
        let mut bytes = Vec::with_capacity(budget.min(262_144));
        JpegEncoder::new_with_quality(&mut bytes, quality).encode_image(encode_target)?;
        if bytes.len() <= budget {
            return Ok((STANDARD.encode(bytes), main_dims, composite_h));
        }
        if bytes.len() <= 1_048_576 {
            smallest = Some(bytes);
        }
    }
    if let Some(bytes) = smallest {
        return Ok((STANDARD.encode(bytes), main_dims, composite_h));
    }
    anyhow::bail!("{}", tr!("computer.frame_encode_too_large"))
}

/// Composite 1-10 chronological intermediate keyframes (1x1..3, 2x3, 2x4, or 2x5 grid)
/// strictly BELOW `main_rgb`, preserving `main_rgb`'s exact `(0..main_w, 0..main_h)`
/// coordinate space and stamping each tile with its absolute session timestamp `t=X.Xs`.
fn append_filmstrip_below(
    main_rgb: &image::RgbImage,
    filmstrip: &[(Arc<DynamicImage>, u64)],
) -> image::RgbImage {
    let mw = main_rgb.width();
    let mh = main_rgb.height();
    let count = filmstrip.len().min(FilmstripRing::MAX_ENTRIES) as u32;
    let cols = if count <= 3 {
        count.max(1)
    } else if count <= 6 {
        3
    } else if count <= 8 {
        4
    } else {
        5
    };
    let rows = count.div_ceil(cols).max(1);
    let divider_h = 6u32;
    let pad = 6u32;
    let slot_w = (mw.saturating_sub(pad * (cols + 1)) / cols).max(32);
    let aspect_h = ((u64::from(slot_w) * u64::from(mh)) / u64::from(mw.max(1))) as u32;
    let max_tile_h = if cols >= 5 {
        136
    } else if rows > 1 {
        164
    } else {
        196
    };
    let tile_h = aspect_h.clamp(72, max_tile_h);
    let strip_h = rows * tile_h + pad * (rows + 1);
    let total_h = mh + divider_h + strip_h;

    let mut out = image::RgbImage::from_pixel(mw, total_h, image::Rgb([18, 22, 30]));
    // Copy main frame 1:1 into y = 0..mh.
    for y in 0..mh {
        for x in 0..mw {
            out.put_pixel(x, y, *main_rgb.get_pixel(x, y));
        }
    }
    // High-contrast amber divider separating live interactive frame from filmstrip.
    for y in mh..(mh + 3).min(total_h) {
        for x in 0..mw {
            out.put_pixel(x, y, image::Rgb([245, 166, 35]));
        }
    }
    for (idx, (img, session_ms)) in filmstrip.iter().take(count as usize).enumerate() {
        let col = (idx as u32) % cols;
        let row = (idx as u32) / cols;
        let thumb = img.resize(slot_w, tile_h, FilterType::Triangle).to_rgb8();
        let (tw, th) = thumb.dimensions();
        let x0 = pad + col * (slot_w + pad) + (slot_w.saturating_sub(tw) / 2);
        let y0 = mh + divider_h + pad + row * (tile_h + pad) + (tile_h.saturating_sub(th) / 2);
        for y in 0..th {
            for x in 0..tw {
                if x0 + x < mw && y0 + y < total_h {
                    out.put_pixel(x0 + x, y0 + y, *thumb.get_pixel(x, y));
                }
            }
        }
        let tag = format!("t={:.1}s", (*session_ms as f64 / 1000.0).min(999.9));
        draw_tiny_badge(&mut out, x0 + 3, y0 + 3, &tag);
    }
    out
}

fn draw_tiny_badge(canvas: &mut image::RgbImage, bx: u32, by: u32, text: &str) {
    let cw = canvas.width();
    let ch = canvas.height();
    let chars: Vec<char> = text.chars().collect();
    let scale = 2u32;
    let glyph_w = 5 * scale;
    let glyph_h = 7 * scale;
    let step = glyph_w + scale;
    let box_w = chars.len() as u32 * step + 6;
    let box_h = glyph_h + 6;
    for y in by..(by + box_h).min(ch) {
        for x in bx..(bx + box_w).min(cw) {
            canvas.put_pixel(x, y, image::Rgb([15, 18, 24]));
        }
    }
    for (ci, ch_val) in chars.into_iter().enumerate() {
        let rows = tiny_glyph(ch_val);
        let gx = bx + 3 + ci as u32 * step;
        let gy = by + 3;
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..5u32 {
                if (bits & (1 << (4 - rx))) != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = gx + rx * scale + sx;
                            let py = gy + ry as u32 * scale + sy;
                            if px < cw && py < ch {
                                canvas.put_pixel(px, py, image::Rgb([255, 224, 102]));
                            }
                        }
                    }
                }
            }
        }
    }
}

fn tiny_glyph(c: char) -> [u8; 7] {
    match c {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x0E, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        't' => [0x04, 0x04, 0x1F, 0x04, 0x04, 0x04, 0x03],
        's' => [0x00, 0x00, 0x0F, 0x10, 0x0E, 0x01, 0x1E],
        _ => [0; 7],
    }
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
        let (b64, _roi_dims) = encode_jpeg(&img, [960, 720], JpegProfile::FastRoi).unwrap();
        let (weak, _weak_dims) = encode_jpeg(&img, [960, 720], JpegProfile::WeakNetwork).unwrap();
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

    #[test]
    fn surface_admissible_separates_live_canvas_motion_from_scene_swaps() {
        let base_img = image::RgbaImage::from_pixel(320, 180, image::Rgba([20, 30, 50, 255]));
        let base = Frame {
            id: "f1".into(),
            title: "Canvas Viewport".into(),
            size: [320, 180],
            rect: [0, 0, 320, 180],
            image: Arc::new(DynamicImage::ImageRgba8(base_img.clone())),
        };
        // ~12% animated falling snow / moving game entity.
        let mut anim_img = base_img.clone();
        for y in 0..36 {
            for x in 0..192 {
                anim_img.put_pixel(x, y, image::Rgba([240, 240, 250, 255]));
            }
        }
        let anim = Frame {
            id: "f2".into(),
            title: "Canvas Viewport".into(),
            size: [320, 180],
            rect: [0, 0, 320, 180],
            image: Arc::new(DynamicImage::ImageRgba8(anim_img)),
        };
        let ratio = base.change_ratio(&anim);
        assert!((0.08..=0.20).contains(&ratio), "ratio={ratio}");
        assert!(!base.surface_admissible(&anim, false));
        assert!(base.surface_admissible(&anim, true));

        // Complete scene/dialog swap (> 70% changed) is rejected even in live mode.
        let swap = Frame {
            id: "f3".into(),
            title: "Canvas Viewport".into(),
            size: [320, 180],
            rect: [0, 0, 320, 180],
            image: Arc::new(DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
                320,
                180,
                image::Rgba([220, 220, 220, 255]),
            ))),
        };
        assert!(!base.surface_admissible(&swap, true));

        // Pointer marker paints only on temporary upload JPEG without mutating Frame::image.
        let before_bytes = base.image.as_bytes().to_vec();
        let (marked_b64, marked_dims) = encode_jpeg_with_marker(
            &base.image,
            base.size,
            JpegProfile::Standard,
            Some(&PointerMarker {
                x: 160,
                y: 90,
                from: Some([80, 90]),
                path: vec![[80, 90], [120, 75], [160, 90]],
            }),
        )
        .unwrap();
        assert!(!marked_b64.is_empty());
        assert_eq!(marked_dims, [320, 180]);
        assert_eq!(base.image.as_bytes(), before_bytes.as_slice());
    }

    #[test]
    fn filmstrip_appends_below_main_frame_without_shifting_coord_dims() {
        let make = |r: u8, g: u8, b: u8| Frame {
            id: format!("f-{r}-{g}-{b}"),
            title: "Briefing".into(),
            size: [640, 360],
            rect: [0, 0, 640, 360],
            image: Arc::new(DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
                640,
                360,
                image::Rgba([r, g, b, 255]),
            ))),
        };
        let f0 = make(20, 30, 50);
        let f1 = make(180, 40, 40);
        let f2 = make(40, 180, 60);
        let cur = make(50, 70, 210);

        let mut ring = FilmstripRing::default();
        assert!(!ring.observe(f0.clone(), &f0)); // unchanged frame ignored
        assert!(ring.observe(f1.clone(), &f0));
        assert!(!ring.observe(f1.clone(), &f0)); // duplicate keyframe deduped
        assert!(ring.observe(f2.clone(), &f0));

        let taken = ring.take_for_upload(&cur);
        assert_eq!(taken.len(), 2);
        let strip: Vec<(Arc<DynamicImage>, u64)> = taken
            .into_iter()
            .map(|(f, session_ms, _age_ms)| (Arc::clone(&f.image), session_ms.max(12_400)))
            .collect();
        let (b64, coord_dims, comp_h) = encode_jpeg_with_filmstrip(
            &cur.image,
            cur.size,
            JpegProfile::Standard,
            None,
            &[],
            &strip,
        )
        .unwrap();
        // Coordinate space remains strictly the main top frame (640x360), never inflated.
        assert_eq!(coord_dims, [640, 360]);
        let decoded =
            image::load_from_memory_with_format(&STANDARD.decode(b64).unwrap(), ImageFormat::Jpeg)
                .unwrap();
        assert_eq!(decoded.width(), 640);
        assert_eq!(decoded.height(), comp_h);
        assert!(decoded.height() > 360);

        // Even temporal decimation keeps MAX_ENTRIES (6) frames (first..last)
        // while leaving main-frame coordinate space untouched.
        let mut big_ring = FilmstripRing::new(Instant::now());
        let mut prev = f0.clone();
        for idx in 1..=14u8 {
            let next = make(idx.wrapping_mul(17), idx.wrapping_mul(31), 255 - idx * 15);
            assert!(big_ring.observe(next.clone(), &prev));
            prev = next;
        }
        let sampled = big_ring.take_for_upload(&cur);
        assert_eq!(sampled.len(), FilmstripRing::MAX_ENTRIES);
        assert_eq!(sampled[0].0.id, "f-17-31-240");
        assert_eq!(sampled[FilmstripRing::MAX_ENTRIES - 1].0.id, "f-238-178-45");
        let strip10: Vec<(Arc<DynamicImage>, u64)> = sampled
            .into_iter()
            .enumerate()
            .map(|(k, (f, _, _))| (Arc::clone(&f.image), (k as u64 + 1) * 1500))
            .collect();
        let (b64_10, dims_10, comp_h_10) = encode_jpeg_with_filmstrip(
            &cur.image,
            cur.size,
            JpegProfile::Standard,
            None,
            &[],
            &strip10,
        )
        .unwrap();
        assert_eq!(dims_10, [640, 360]);
        let dec10 = image::load_from_memory_with_format(
            &STANDARD.decode(b64_10).unwrap(),
            ImageFormat::Jpeg,
        )
        .unwrap();
        assert_eq!(dec10.width(), 640);
        assert_eq!(dec10.height(), comp_h_10);
        assert!(dec10.height() > 360);
    }
}
