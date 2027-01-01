//! Generic, sub-millisecond optical motion and velocity estimator for live CUA surfaces.
//!
//! Operates purely on downsampled 96×54 grayscale luma grids derived from consecutive
//! in-process WGC frames—zero app-specific heuristics or hardcoded visuals. Filters out
//! ambient single-pixel shimmer/snow via 3×3 neighborhood support, clusters coherent moving
//! regions, estimates signed velocity `(vx, vy)` via 9×9 SAD block matching, and projects
//! short-horizon lead positions (`+1.2s`, `+2.2s`) so the visual planner can act ahead of
//! moving targets while compensating for inference latency.

use image::DynamicImage;
use std::collections::VecDeque;

pub(crate) const GRID_W: usize = 96;
pub(crate) const GRID_H: usize = 54;
const GRID_LEN: usize = GRID_W * GRID_H;

pub(crate) const SERVO_W: usize = 256;
pub(crate) const SERVO_H: usize = 172;
const SERVO_LEN: usize = SERVO_W * SERVO_H;

/// Higher-resolution `256×172` grayscale luma grid (`< 0.5 ms` strided sample)
/// used for sub-millisecond Local-Patch Visual Servoing right before input
/// dispatch on live scrolling/moving canvases.
#[derive(Clone, Debug)]
pub(crate) struct VisualServoGrid {
    pub cells: Vec<u8>,
}

impl VisualServoGrid {
    pub fn from_image(image: &DynamicImage, size: [u32; 2]) -> Self {
        let mut cells = vec![0u8; SERVO_LEN];
        let w = size[0] as usize;
        let h = size[1] as usize;
        if w == 0 || h == 0 {
            return Self { cells };
        }
        let mut x_idx = [0usize; SERVO_W];
        for (gx, slot) in x_idx.iter_mut().enumerate() {
            *slot = ((gx * w + w / (2 * SERVO_W)) / SERVO_W).min(w - 1);
        }
        let sample_raw = |raw: &[u8], bpp: usize, out: &mut [u8]| {
            if raw.len() < w * h * bpp {
                return;
            }
            let stride = w * bpp;
            for gy in 0..SERVO_H {
                let py = ((gy * h + h / (2 * SERVO_H)) / SERVO_H).min(h - 1);
                let row_off = py * stride;
                let out_row = gy * SERVO_W;
                for (gx, &px) in x_idx.iter().enumerate() {
                    let i = row_off + px * bpp;
                    out[out_row + gx] = luma(raw[i], raw[i + 1], raw[i + 2]);
                }
            }
        };
        match image {
            DynamicImage::ImageRgba8(buf) => sample_raw(buf.as_raw(), 4, &mut cells),
            DynamicImage::ImageRgb8(buf) => sample_raw(buf.as_raw(), 3, &mut cells),
            other => {
                use image::GenericImageView;
                for gy in 0..SERVO_H {
                    let py = (((gy * h) / SERVO_H).min(h - 1)) as u32;
                    for (gx, &px) in x_idx.iter().enumerate() {
                        let p = other.get_pixel(px as u32, py);
                        cells[gy * SERVO_W + gx] = luma(p[0], p[1], p[2]);
                    }
                }
            }
        }
        Self { cells }
    }
}

/// Verified rigid-translation re-lock shift computed between the frame the VLM
/// planned on (`t_0`) and the fresh WGC frame right before physical dispatch (`t_1`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VisualServoShift {
    /// Horizontal shift in the planner's coordinate space (`space[0]`).
    pub dx: i32,
    /// Vertical shift in the planner's coordinate space (`space[1]`).
    pub dy: i32,
    /// Relative SAD error reduction (`0.0..=1.0`).
    pub improvement: f32,
    /// Mean absolute luma difference at the best shift.
    pub best_sad: f32,
}

/// Sub-millisecond Local-Patch Visual Servoing (`48×32` patch SAD search on a
/// `256×172` luma grid). Cancels out camera scrolling or viewport panning that
/// occurred while the VLM was inferring, without affecting static UIs or
/// scene transitions.
pub(crate) fn estimate_local_patch_shift(
    plan: &VisualServoGrid,
    fresh: &VisualServoGrid,
    anchors: &[[u16; 2]],
    [sw, sh]: [u32; 2],
) -> Option<VisualServoShift> {
    if anchors.is_empty() || sw < 16 || sh < 16 {
        return None;
    }
    let sw_f = sw as f32;
    let sh_f = sh as f32;
    let search_anchor = |[ax, ay]: [u16; 2]| -> Option<(f32, f32, f32, f32)> {
        const HALF_W: i32 = 24;
        const HALF_H: i32 = 16;
        const SEARCH_X: i32 = 84;
        const SEARCH_Y: i32 = 12;

        let cx = ((f32::from(ax) * SERVO_W as f32) / sw_f).round() as i32;
        let cy = ((f32::from(ay) * SERVO_H as f32) / sh_f).round() as i32;
        let x0 = (cx - HALF_W).max(0);
        let x1 = (cx + HALF_W).min(SERVO_W as i32);
        let y0 = (cy - HALF_H).max(0);
        let y1 = (cy + HALF_H).min(SERVO_H as i32);
        if x1 - x0 < 16 || y1 - y0 < 12 {
            return None;
        }
        let patch_sad = |dx: i32, dy: i32| -> Option<f32> {
            let mut sum = 0u32;
            let mut cnt = 0u32;
            let mut y = y0;
            while y < y1 {
                let ny = y + dy;
                if ny < 0 || ny >= SERVO_H as i32 {
                    return None;
                }
                let r0 = y as usize * SERVO_W;
                let r1 = ny as usize * SERVO_W;
                let mut x = x0;
                while x < x1 {
                    let nx = x + dx;
                    if nx < 0 || nx >= SERVO_W as i32 {
                        return None;
                    }
                    sum += u32::from(
                        plan.cells[r0 + x as usize].abs_diff(fresh.cells[r1 + nx as usize]),
                    );
                    cnt += 1;
                    x += 2;
                }
                y += 2;
            }
            (cnt >= 48).then_some(sum as f32 / cnt as f32)
        };

        let zero_sad = patch_sad(0, 0)?;
        if zero_sad < 10.0 {
            return None;
        }
        let mut best_sad = zero_sad;
        let mut best_dx = 0i32;
        let mut best_dy = 0i32;
        for dy in -SEARCH_Y..=SEARCH_Y {
            for dx in -SEARCH_X..=SEARCH_X {
                if dx == 0 && dy == 0 {
                    continue;
                }
                if let Some(sad) = patch_sad(dx, dy)
                    && sad < best_sad
                {
                    best_sad = sad;
                    best_dx = dx;
                    best_dy = dy;
                }
            }
        }
        if best_dx == 0 && best_dy == 0 {
            return None;
        }
        let imp = 1.0 - (best_sad / zero_sad.max(1e-4));
        if imp < 0.44 || best_sad > 28.0 {
            return None;
        }
        let dx_space = best_dx as f32 * sw_f / SERVO_W as f32;
        let dy_space = best_dy as f32 * sh_f / SERVO_H as f32;
        Some((dx_space, dy_space, imp, best_sad))
    };

    let matches: Vec<(f32, f32, f32, f32)> = anchors
        .iter()
        .take(2)
        .filter_map(|&pt| search_anchor(pt))
        .collect();
    if matches.is_empty() {
        return None;
    }
    let (dx_f, dy_f, imp, best_sad) = if matches.len() >= 2 {
        let (dx1, dy1, imp1, sad1) = matches[0];
        let (dx2, dy2, imp2, sad2) = matches[1];
        if (dx1 - dx2).abs() <= 28.0 && (dy1 - dy2).abs() <= 14.0 {
            (
                (dx1 + dx2) * 0.5,
                (dy1 + dy2) * 0.5,
                (imp1 + imp2) * 0.5,
                (sad1 + sad2) * 0.5,
            )
        } else {
            // Discordant endpoints (e.g. repetitive mountain/iceberg peaks) must NOT
            // corrupt a planned stroke with an outlier single-patch jump.
            return None;
        }
    } else {
        let (dx1, dy1, imp1, sad1) = matches[0];
        if anchors.len() >= 2 && (imp1 < 0.60 || sad1 > 16.0) {
            return None;
        }
        (dx1, dy1, imp1, sad1)
    };

    let dx = dx_f.round() as i32;
    let mut dy = dy_f.round() as i32;
    // Suppress tiny 1-grid-cell vertical jitter during pure horizontal pans.
    if dx.abs() >= 16 && dy.abs() <= 6 {
        dy = 0;
    }
    if dx.abs() < 8 && dy.abs() < 6 {
        return None;
    }
    // Reject extreme outlier shifts (> 11% of frame width or > 8% of height) so
    // repetitive background textures never displace a stroke by 130+ px.
    let max_dx = (sw as i32 * 11 / 100).max(96);
    let max_dy = (sh as i32 * 8 / 100).max(24);
    if dx.abs() > max_dx || dy.abs() > max_dy || best_sad > 18.0 {
        return None;
    }
    Some(VisualServoShift {
        dx,
        dy,
        improvement: imp,
        best_sad,
    })
}

/// Downsampled 96×54 grayscale luma snapshot of a captured window frame.
#[derive(Clone, Debug)]
pub(crate) struct LumaGrid {
    pub cells: [u8; GRID_LEN],
}

impl LumaGrid {
    pub fn from_image(image: &DynamicImage, size: [u32; 2]) -> Self {
        let mut cells = [0u8; GRID_LEN];
        let w = size[0] as usize;
        let h = size[1] as usize;
        if w == 0 || h == 0 {
            return Self { cells };
        }
        let mut x_idx = [0usize; GRID_W];
        for (gx, slot) in x_idx.iter_mut().enumerate() {
            *slot = (gx * w + w / (2 * GRID_W)) / GRID_W;
            if *slot >= w {
                *slot = w - 1;
            }
        }
        let sample_raw = |raw: &[u8], bpp: usize, out: &mut [u8; GRID_LEN]| {
            if raw.len() < w * h * bpp {
                return;
            }
            let stride = w * bpp;
            for gy in 0..GRID_H {
                let py = ((gy * h + h / (2 * GRID_H)) / GRID_H).min(h - 1);
                let row_off = py * stride;
                let out_row = gy * GRID_W;
                for (gx, &px) in x_idx.iter().enumerate() {
                    let i = row_off + px * bpp;
                    out[out_row + gx] = luma(raw[i], raw[i + 1], raw[i + 2]);
                }
            }
        };
        match image {
            DynamicImage::ImageRgba8(buf) => sample_raw(buf.as_raw(), 4, &mut cells),
            DynamicImage::ImageRgb8(buf) => sample_raw(buf.as_raw(), 3, &mut cells),
            other => {
                use image::GenericImageView;
                for gy in 0..GRID_H {
                    let py = (((gy * h) / GRID_H).min(h - 1)) as u32;
                    for (gx, &px) in x_idx.iter().enumerate() {
                        let p = other.get_pixel(px as u32, py);
                        cells[gy * GRID_W + gx] = luma(p[0], p[1], p[2]);
                    }
                }
            }
        }
        Self { cells }
    }
}

#[inline]
fn luma(r: u8, g: u8, b: u8) -> u8 {
    ((u32::from(r) * 3 + u32::from(g) * 6 + u32::from(b)) / 10) as u8
}

/// One coherently moving visual region tracked across consecutive WGC frames.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TrackedActor {
    /// Current normalized center (`0..999`).
    pub center: [u16; 2],
    /// Normalized bounding box `[x1, y1, x2, y2]` (`0..999`).
    pub bbox: [u16; 4],
    /// Signed velocity in normalized `0..999` units per second.
    pub vel_per_sec: [i16; 2],
    /// Scalar speed magnitude in normalized units per second.
    pub speed: u16,
    /// Projected normalized position `+1.2 s` ahead.
    pub pred_near: [u16; 2],
    /// Projected normalized position `+2.2 s` ahead.
    pub pred_far: [u16; 2],
    /// Relative SAD improvement score (`0.0..=1.0`).
    pub confidence: f32,
}

/// Frame-pair motion summary fed to both the visual planner prompt and temporary
/// upload JPEG motion-arrow overlay.
#[derive(Clone, Debug, Default)]
pub(crate) struct MotionTelemetry {
    pub dt_ms: u64,
    #[allow(dead_code)]
    pub raw_change_ratio: f32,
    pub coherent_change_ratio: f32,
    pub is_scene_cut: bool,
    pub is_live_motion: bool,
    pub actors: Vec<TrackedActor>,
}

impl MotionTelemetry {
    /// Compact, general-purpose motion telemetry line appended to live prompts
    /// in normalized `0..999` space.
    #[allow(dead_code)]
    pub fn prompt_line(&self) -> Option<String> {
        self.prompt_line_for_space([1000, 1000])
    }

    /// Compact, general-purpose motion telemetry line scaled directly into the
    /// exact uploaded image pixel space `[sw, sh]` so coordinates match the image 1:1.
    pub fn prompt_line_for_space(&self, [sw, sh]: [u32; 2]) -> Option<String> {
        if self.is_scene_cut || (!self.is_live_motion && self.actors.is_empty()) {
            return None;
        }
        if self.actors.is_empty() {
            return Some(format!(
                "MOTION_LIVE(dt={}ms, coherent={:.1}%): continuous animation detected; act proactively ahead instead of waiting.",
                self.dt_ms,
                self.coherent_change_ratio * 100.0
            ));
        }
        let sx = |v: u16| ((u32::from(v) * sw + 500) / 1000).min(sw.saturating_sub(1));
        let sy = |v: u16| ((u32::from(v) * sh + 500) / 1000).min(sh.saturating_sub(1));
        let svx = |v: i16| (i32::from(v) * sw as i32) / 1000;
        let svy = |v: i16| (i32::from(v) * sh as i32) / 1000;
        let parts: Vec<String> = self
            .actors
            .iter()
            .enumerate()
            .map(|(idx, a)| {
                format!(
                    "actor#{}=({},{}) vel=({:+},{:+})px/s -> +1.2s=({},{}) +2.2s=({},{})",
                    idx + 1,
                    sx(a.center[0]),
                    sy(a.center[1]),
                    svx(a.vel_per_sec[0]),
                    svy(a.vel_per_sec[1]),
                    sx(a.pred_near[0]),
                    sy(a.pred_near[1]),
                    sx(a.pred_far[0]),
                    sy(a.pred_far[1]),
                )
            })
            .collect();
        Some(format!(
            "MOTION_LIVE(dt={}ms, img={}x{}px): {} [Cyan arrow on image marks live motion + 1.2s/2.2s lead; compensate for latency and act AHEAD of the arrow!]",
            self.dt_ms,
            sw,
            sh,
            parts.join(" | ")
        ))
    }
}

/// Estimate coherent scene motion and signed actor velocities between two
/// consecutive luma grids captured `dt_ms` apart.
pub(crate) fn estimate(prev: &LumaGrid, curr: &LumaGrid, dt_ms: u64) -> MotionTelemetry {
    let dt_clamped = dt_ms.clamp(40, 2500);
    let mut raw_mask = [0u8; GRID_LEN];
    let mut raw_changed = 0usize;
    for (slot, (&a, &b)) in raw_mask
        .iter_mut()
        .zip(prev.cells.iter().zip(curr.cells.iter()))
    {
        if a.abs_diff(b) >= 16 {
            *slot = 1;
            raw_changed += 1;
        }
    }
    let raw_change_ratio = raw_changed as f32 / GRID_LEN as f32;
    if raw_change_ratio >= 0.28 {
        return MotionTelemetry {
            dt_ms: dt_clamped,
            raw_change_ratio,
            coherent_change_ratio: raw_change_ratio,
            is_scene_cut: true,
            is_live_motion: false,
            actors: Vec::new(),
        };
    }

    // 3x3 morphological support filter eliminates isolated snow/particle shimmer.
    let mut clean_mask = [0u8; GRID_LEN];
    let mut coherent_changed = 0usize;
    for y in 1..(GRID_H - 1) {
        let row = y * GRID_W;
        for x in 1..(GRID_W - 1) {
            let idx = row + x;
            if raw_mask[idx] == 0 {
                continue;
            }
            let neighbors = raw_mask[idx - GRID_W - 1]
                + raw_mask[idx - GRID_W]
                + raw_mask[idx - GRID_W + 1]
                + raw_mask[idx - 1]
                + raw_mask[idx + 1]
                + raw_mask[idx + GRID_W - 1]
                + raw_mask[idx + GRID_W]
                + raw_mask[idx + GRID_W + 1];
            if neighbors >= 2 {
                clean_mask[idx] = 1;
                coherent_changed += 1;
            }
        }
    }
    let coherent_change_ratio = coherent_changed as f32 / GRID_LEN as f32;

    // Connected-component clustering (4-connected BFS).
    let mut visited = [false; GRID_LEN];
    let mut blobs: Vec<(usize, usize, usize, usize, usize)> = Vec::new();
    let mut queue = VecDeque::with_capacity(64);
    for y in 1..(GRID_H - 1) {
        for x in 1..(GRID_W - 1) {
            let start = y * GRID_W + x;
            if clean_mask[start] == 0 || visited[start] {
                continue;
            }
            visited[start] = true;
            queue.clear();
            queue.push_back((x, y));
            let (mut min_x, mut max_x, mut min_y, mut max_y) = (x, x, y, y);
            let mut area = 0usize;
            while let Some((cx, cy)) = queue.pop_front() {
                area += 1;
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);
                for (nx, ny) in [
                    (cx.wrapping_sub(1), cy),
                    (cx + 1, cy),
                    (cx, cy.wrapping_sub(1)),
                    (cx, cy + 1),
                ] {
                    if nx < GRID_W && ny < GRID_H {
                        let ni = ny * GRID_W + nx;
                        if clean_mask[ni] != 0 && !visited[ni] {
                            visited[ni] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }
            if (4..=950).contains(&area) {
                blobs.push((area, min_x, min_y, max_x, max_y));
            }
        }
    }
    blobs.sort_by_key(|b| std::cmp::Reverse(b.0));

    let dt_secs = dt_clamped as f32 / 1000.0;
    let mut actors = Vec::new();
    for &(_area, min_x, min_y, max_x, max_y) in blobs.iter().take(4) {
        let cx = (min_x + max_x) / 2;
        let cy = (min_y + max_y) / 2;
        if let Some((dx, dy, conf)) = estimate_block_shift(prev, curr, cx, cy) {
            let cur_gx = (cx as i32 + dx).clamp(0, (GRID_W - 1) as i32) as usize;
            let cur_gy = (cy as i32 + dy).clamp(0, (GRID_H - 1) as i32) as usize;
            let norm_x = grid_to_norm(cur_gx, GRID_W);
            let norm_y = grid_to_norm(cur_gy, GRID_H);
            let d_norm_x = dx as f32 * (1000.0 / GRID_W as f32);
            let d_norm_y = dy as f32 * (1000.0 / GRID_H as f32);
            let vx = (d_norm_x / dt_secs).clamp(-550.0, 550.0);
            let vy = (d_norm_y / dt_secs).clamp(-550.0, 550.0);
            let speed = vx.hypot(vy).round() as u16;
            if speed >= 15 {
                let pred = |lead_s: f32| -> [u16; 2] {
                    [
                        (f32::from(norm_x) + vx * lead_s).round().clamp(0.0, 999.0) as u16,
                        (f32::from(norm_y) + vy * lead_s).round().clamp(0.0, 999.0) as u16,
                    ]
                };
                actors.push(TrackedActor {
                    center: [norm_x, norm_y],
                    bbox: [
                        grid_to_norm(min_x, GRID_W),
                        grid_to_norm(min_y, GRID_H),
                        grid_to_norm(max_x, GRID_W),
                        grid_to_norm(max_y, GRID_H),
                    ],
                    vel_per_sec: [vx.round() as i16, vy.round() as i16],
                    speed,
                    pred_near: pred(1.2),
                    pred_far: pred(2.2),
                    confidence: conf,
                });
                if actors.len() >= 2 {
                    break;
                }
            }
        }
    }

    // Require genuine broad coherent motion (>= 0.6% of frame) so tiny menu
    // shimmers or a passing cursor (< 0.1%) never prematurely flip static landing
    // screens into live-canvas mode.
    let is_live_motion = coherent_change_ratio >= 0.006;
    MotionTelemetry {
        dt_ms: dt_clamped,
        raw_change_ratio,
        coherent_change_ratio,
        is_scene_cut: false,
        is_live_motion,
        actors,
    }
}

/// Fast 7×7 SAD block search from `prev` centered at `(cx, cy)` into `curr`
/// across `dx ∈ [-12..=12]`, `dy ∈ [-8..=8]`. Returns signed `(dx, dy)` and
/// relative confidence when a genuinely shifting pattern matches cleanly.
fn estimate_block_shift(
    prev: &LumaGrid,
    curr: &LumaGrid,
    cx: usize,
    cy: usize,
) -> Option<(i32, i32, f32)> {
    const HALF: i32 = 3;
    const SEARCH_X: i32 = 12;
    const SEARCH_Y: i32 = 8;

    let patch_sad = |ox: i32, oy: i32| -> Option<u32> {
        let mut sum = 0u32;
        let mut samples = 0u32;
        for py in -HALF..=HALF {
            let y0 = cy as i32 + py;
            let y1 = y0 + oy;
            if y0 < 0 || y0 >= GRID_H as i32 || y1 < 0 || y1 >= GRID_H as i32 {
                continue;
            }
            let r0 = y0 as usize * GRID_W;
            let r1 = y1 as usize * GRID_W;
            for px in -HALF..=HALF {
                let x0 = cx as i32 + px;
                let x1 = x0 + ox;
                if x0 < 0 || x0 >= GRID_W as i32 || x1 < 0 || x1 >= GRID_W as i32 {
                    continue;
                }
                sum +=
                    u32::from(prev.cells[r0 + x0 as usize].abs_diff(curr.cells[r1 + x1 as usize]));
                samples += 1;
            }
        }
        (samples >= 20).then(|| sum * 49 / samples)
    };

    let zero_sad = patch_sad(0, 0)?;
    if zero_sad < 160 {
        return None;
    }
    let mut best_sad = zero_sad;
    let mut best_dx = 0i32;
    let mut best_dy = 0i32;
    for dy in -SEARCH_Y..=SEARCH_Y {
        for dx in -SEARCH_X..=SEARCH_X {
            if dx == 0 && dy == 0 {
                continue;
            }
            if let Some(sad) = patch_sad(dx, dy)
                && sad < best_sad
            {
                best_sad = sad;
                best_dx = dx;
                best_dy = dy;
            }
        }
    }
    if best_dx == 0 && best_dy == 0 {
        return None;
    }
    let improvement = 1.0 - (best_sad as f32 / zero_sad.max(1) as f32);
    if improvement < 0.22 {
        return None;
    }
    Some((best_dx, best_dy, improvement.clamp(0.0, 1.0)))
}

#[inline]
fn grid_to_norm(cell: usize, max_cells: usize) -> u16 {
    (((cell * 1000) + (500 / max_cells)) / max_cells).min(999) as u16
}

/// Paint clean cyan motion arrows (`actor -> pred_near -> pred_far`) strictly
/// onto the temporary RGB upload buffer so the visual planner perceives exact
/// speed, direction, and future lead coordinates in a single uploaded frame.
pub(crate) fn paint_motion_overlay(rgb: &mut image::RgbImage, actors: &[TrackedActor]) {
    let (rw, rh) = rgb.dimensions();
    if rw < 16 || rh < 16 || actors.is_empty() {
        return;
    }
    let to_px = |[nx, ny]: [u16; 2]| -> (i32, i32) {
        let px = ((u64::from(nx.min(999)) * u64::from(rw)) / 1000).min(u64::from(rw - 1)) as i32;
        let py = ((u64::from(ny.min(999)) * u64::from(rh)) / 1000).min(u64::from(rh - 1)) as i32;
        (px, py)
    };
    let mut put = |x: i32, y: i32, c: [u8; 3]| {
        if x >= 0 && y >= 0 && (x as u32) < rw && (y as u32) < rh {
            rgb.put_pixel(x as u32, y as u32, image::Rgb(c));
        }
    };

    for actor in actors.iter().take(2) {
        let (cx, cy) = to_px(actor.center);
        let (nx, ny) = to_px(actor.pred_near);
        let (fx, fy) = to_px(actor.pred_far);

        // Cyan dashed lead segment from pred_near -> pred_far.
        let steps_far = ((fx - nx).abs().max((fy - ny).abs()) / 3).clamp(1, 160);
        for s in 0..=steps_far {
            if (s / 2) % 2 == 1 {
                continue;
            }
            let t = s as f32 / steps_far as f32;
            let px = (nx as f32 + (fx - nx) as f32 * t).round() as i32;
            let py = (ny as f32 + (fy - ny) as f32 * t).round() as i32;
            put(px, py, [0, 210, 255]);
            put(px, py + 1, [0, 210, 255]);
        }

        // Solid bright cyan velocity vector from center -> pred_near.
        let steps_near = ((nx - cx).abs().max((ny - cy).abs()) / 2).clamp(1, 200);
        for s in 0..=steps_near {
            let t = s as f32 / steps_near as f32;
            let px = (cx as f32 + (nx - cx) as f32 * t).round() as i32;
            let py = (cy as f32 + (ny - cy) as f32 * t).round() as i32;
            for oy in -1..=1 {
                for ox in -1..=1 {
                    put(px + ox, py + oy, [0, 245, 255]);
                }
            }
        }

        // Current actor ring (cyan + dark contrast rim).
        for oy in -8..=8 {
            for ox in -8..=8 {
                let d2 = ox * ox + oy * oy;
                if (42..=64).contains(&d2) {
                    put(cx + ox, cy + oy, [0, 245, 255]);
                } else if (28..42).contains(&d2) {
                    put(cx + ox, cy + oy, [12, 34, 48]);
                }
            }
        }

        // Diamond marker at +1.2s lead point.
        for oy in -5i32..=5 {
            for ox in -5i32..=5 {
                let m = ox.abs() + oy.abs();
                if m <= 5 {
                    let c = if m >= 4 {
                        [255, 255, 255]
                    } else {
                        [0, 245, 255]
                    };
                    put(nx + ox, ny + oy, c);
                }
            }
        }

        // Small dot at +2.2s far lead point.
        for oy in -3..=3 {
            for ox in -3..=3 {
                if ox * ox + oy * oy <= 9 {
                    put(fx + ox, fy + oy, [0, 200, 255]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid_with_box(cx: usize, cy: usize, half: usize, val: u8) -> LumaGrid {
        let mut cells = [24u8; GRID_LEN];
        for y in cy.saturating_sub(half)..=(cy + half).min(GRID_H - 1) {
            for x in cx.saturating_sub(half)..=(cx + half).min(GRID_W - 1) {
                cells[y * GRID_W + x] = val;
            }
        }
        LumaGrid { cells }
    }

    #[test]
    fn static_frames_produce_zero_motion() {
        let a = grid_with_box(20, 25, 3, 220);
        let b = a.clone();
        let m = estimate(&a, &b, 120);
        assert!(!m.is_live_motion);
        assert!(!m.is_scene_cut);
        assert!(m.actors.is_empty());
        assert!(m.prompt_line().is_none());
    }

    #[test]
    fn isolated_single_pixel_snow_is_filtered_out() {
        let a = LumaGrid {
            cells: [30u8; GRID_LEN],
        };
        let mut b = a.clone();
        for &(x, y) in &[(5, 5), (20, 12), (45, 30), (70, 18), (85, 42)] {
            b.cells[y * GRID_W + x] = 240;
        }
        let m = estimate(&a, &b, 150);
        assert!(!m.is_live_motion);
        assert!(m.actors.is_empty());
    }

    #[test]
    fn moving_object_yields_signed_rightward_velocity_and_future_lead() {
        let a = grid_with_box(20, 30, 3, 235);
        let b = grid_with_box(26, 30, 3, 235);
        let m = estimate(&a, &b, 250);
        assert!(m.is_live_motion);
        assert!(!m.is_scene_cut);
        let actor = m.actors.first().expect("moving actor detected");
        assert!(
            actor.vel_per_sec[0] > 120,
            "expected positive rightward velocity, got {:?}",
            actor.vel_per_sec
        );
        assert!(actor.vel_per_sec[1].abs() <= 20);
        assert!(actor.pred_near[0] > actor.center[0]);
        assert!(actor.pred_far[0] > actor.pred_near[0]);
        let summary = m.prompt_line().unwrap();
        assert!(summary.contains("MOTION_LIVE"));
    }

    #[test]
    fn global_scene_cut_is_classified_as_cut_not_actor_motion() {
        let a = LumaGrid {
            cells: [20u8; GRID_LEN],
        };
        let b = LumaGrid {
            cells: [200u8; GRID_LEN],
        };
        let m = estimate(&a, &b, 100);
        assert!(m.is_scene_cut);
        assert!(!m.is_live_motion);
        assert!(m.actors.is_empty());
    }

    #[test]
    fn border_edge_moving_blobs_never_divide_by_zero() {
        for &(cx, cy) in &[
            (1, 1),
            (GRID_W - 2, 1),
            (1, GRID_H - 2),
            (GRID_W - 2, GRID_H - 2),
        ] {
            let a = grid_with_box(cx, cy, 2, 230);
            let bx = if cx < GRID_W / 2 { cx + 2 } else { cx - 2 };
            let by = if cy < GRID_H / 2 { cy + 2 } else { cy - 2 };
            let b = grid_with_box(bx, by, 2, 230);
            let m = estimate(&a, &b, 120);
            assert!(!m.is_scene_cut);
        }
    }

    #[test]
    fn local_patch_visual_servoing_tracks_horizontal_pan_and_ignores_static_ui() {
        let make_scene = |shift_x: i32| -> VisualServoGrid {
            let mut cells = vec![30u8; SERVO_LEN];
            for y in 95..155 {
                for x in 0..SERVO_W {
                    let wx = x as i32 - shift_x;
                    // Textured cliff-edge blocks separated by a gap.
                    let on_bank = (30..100).contains(&wx) || (140..230).contains(&wx);
                    let edge = wx == 99 || wx == 140 || y == 95 || y == 96;
                    cells[y * SERVO_W + x] = if edge {
                        245
                    } else if on_bank {
                        160 + ((wx.unsigned_abs() * 7 + y as u32 * 3) % 45) as u8
                    } else {
                        22
                    };
                }
            }
            VisualServoGrid { cells }
        };
        let plan = make_scene(0);
        // Static scene -> no shift.
        assert!(estimate_local_patch_shift(&plan, &plan, &[[560, 500]], [1024, 690]).is_none());

        // Scrolled -20 servo cells = -80 px in 1024-space.
        let scrolled = make_scene(-20);
        let shift =
            estimate_local_patch_shift(&plan, &scrolled, &[[400, 480], [560, 480]], [1024, 690])
                .expect("should detect clean horizontal pan");
        assert!(
            (shift.dx - (-80)).abs() <= 4,
            "expected dx ~ -80, got {:?}",
            shift
        );
        assert_eq!(shift.dy, 0);
        assert!(shift.improvement >= 0.44);

        // Unrelated scene cut -> rejected.
        let cut = VisualServoGrid {
            cells: vec![210u8; SERVO_LEN],
        };
        assert!(estimate_local_patch_shift(&plan, &cut, &[[560, 480]], [1024, 690]).is_none());
    }
}
