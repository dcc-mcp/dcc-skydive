//! Zero-OS pure CPU vision primitives: `BgraView`, `RoiBaseline`, `SparseTemplate`,
//! `MomentumTracker`, `ThinkReplayFrame`, and `SmoothRail1D`.

use super::*;

/// Pixel color / luma condition evaluated over a rectangular ROI inside raw BGRA frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VisualCondition {
    Green,
    Red,
    Yellow,
    Cyan,
    Blue,
    Purple,
    White,
    Bright,
    Dark,
    Change,
}

impl VisualCondition {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "green" => Ok(Self::Green),
            "red" => Ok(Self::Red),
            "yellow" | "gold" | "amber" | "orange" => Ok(Self::Yellow),
            "cyan" | "mint" | "teal" | "aqua" => Ok(Self::Cyan),
            "blue" => Ok(Self::Blue),
            "purple" | "violet" | "magenta" => Ok(Self::Purple),
            "white" => Ok(Self::White),
            "bright" | "light" => Ok(Self::Bright),
            "dark" | "dim" => Ok(Self::Dark),
            "change" | "changed" | "any" => Ok(Self::Change),
            other => bail!("unsupported visual condition `{other}`"),
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Green => "green",
            Self::Red => "red",
            Self::Yellow => "yellow",
            Self::Cyan => "cyan",
            Self::Blue => "blue",
            Self::Purple => "purple",
            Self::White => "white",
            Self::Bright => "bright",
            Self::Dark => "dark",
            Self::Change => "change",
        }
    }

    /// True if color-class conditions may fire immediately on frame 0 if the
    /// cue already transitioned during VLM inference.
    pub(crate) fn is_absolute_color(self) -> bool {
        matches!(
            self,
            Self::Green
                | Self::Red
                | Self::Yellow
                | Self::Cyan
                | Self::Blue
                | Self::Purple
                | Self::White
        )
    }
}

/// Critically-damped 1D α-β kinematic rail filter with monotonic anti-reversal
/// deadband so held/followed horizontal targets glide with zero pixel jitter.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SmoothRail1D {
    pub x: f32,
    pub vx: f32,
    pub last_emitted: i32,
    initialized: bool,
}

impl SmoothRail1D {
    pub(crate) fn new(init_x: i32) -> Self {
        Self {
            x: init_x as f32,
            vx: 0.0,
            last_emitted: init_x,
            initialized: true,
        }
    }

    pub(crate) fn reset(&mut self, nx: i32) {
        self.x = nx as f32;
        self.last_emitted = nx;
        self.initialized = true;
    }

    /// Fuse measurement `meas_x` after `dt_secs` and return `Some(next_int_x)`
    /// ONLY when the cursor should advance smoothly without backwards micro-tremor.
    pub(crate) fn step(
        &mut self,
        meas_x: f32,
        dt_secs: f32,
        min_x: i32,
        max_x: i32,
    ) -> Option<i32> {
        let dt = dt_secs.clamp(0.006, 0.06);
        if !self.initialized {
            self.x = meas_x;
            self.last_emitted = (meas_x.round() as i32).clamp(min_x, max_x);
            self.initialized = true;
            return Some(self.last_emitted);
        }
        let pred = self.x + self.vx * dt;
        let resid = meas_x - pred;
        if resid.abs() > 135.0 {
            // Genuine screen-edge wrap-around jump: snap immediately without lag!
            self.x = meas_x;
            let snapped = (self.x.round() as i32).clamp(min_x, max_x);
            self.last_emitted = snapped;
            return Some(snapped);
        }
        // Critically-damped α-β update (`alpha = 0.20`, `beta = 0.032`).
        self.x = pred + 0.20 * resid;
        self.vx = (self.vx + (0.032 / dt) * resid).clamp(-1400.0, 1400.0);
        let cand = (self.x.round() as i32).clamp(min_x, max_x);
        let delta = cand - self.last_emitted;
        if delta == 0 {
            return None;
        }
        // Suppress 1-8 px backwards micro-reversals against steady rail velocity!
        if self.vx.abs() > 24.0 && (delta as f32) * self.vx < 0.0 && delta.abs() <= 8 {
            return None;
        }
        // Suppress +/-3 px cold-start / stationary chatter until direction is established.
        if self.vx.abs() <= 24.0 && delta.abs() < 4 {
            return None;
        }
        self.last_emitted = cand;
        Some(cand)
    }
}

/// Lightweight view over a raw row-major BGRA frame buffer (`4` bytes/pixel).
#[derive(Clone, Copy)]
pub(crate) struct BgraView<'a> {
    pub data: &'a [u8],
    pub width: u32,
    pub height: u32,
}

impl<'a> BgraView<'a> {
    #[inline]
    pub(crate) fn new(data: &'a [u8], width: u32, height: u32) -> Option<Self> {
        let need = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        (width >= 8 && height >= 8 && data.len() >= need).then_some(Self {
            data: &data[..need],
            width,
            height,
        })
    }

    #[inline]
    pub(crate) fn rgb(&self, x: i32, y: i32) -> [u8; 3] {
        let cx = x.clamp(0, self.width as i32 - 1) as usize;
        let cy = y.clamp(0, self.height as i32 - 1) as usize;
        let off = (cy * self.width as usize + cx) * 4;
        [self.data[off + 2], self.data[off + 1], self.data[off]]
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn luma(&self, x: i32, y: i32) -> u16 {
        let [r, g, b] = self.rgb(x, y);
        (u16::from(r) * 77 + u16::from(g) * 150 + u16::from(b) * 29) >> 8
    }

    /// Mean RGB inside a `(2*rad+1) x (2*rad+1)` patch centered at `(cx, cy)`.
    pub(crate) fn mean_rgb_patch(&self, cx: i32, cy: i32, rad: i32) -> [u8; 3] {
        let mut sr = 0u32;
        let mut sg = 0u32;
        let mut sb = 0u32;
        let mut n = 0u32;
        for dy in -rad..=rad {
            for dx in -rad..=rad {
                let [r, g, b] = self.rgb(cx + dx, cy + dy);
                sr += u32::from(r);
                sg += u32::from(g);
                sb += u32::from(b);
                n += 1;
            }
        }
        if n == 0 {
            return [0, 0, 0];
        }
        [(sr / n) as u8, (sg / n) as u8, (sb / n) as u8]
    }

    /// Fast global normalized luma diff (`0.0..=1.0`) sampled on a 24×16 grid.
    pub(crate) fn global_diff(&self, other: &Self) -> f32 {
        if self.width != other.width || self.height != other.height {
            return 1.0;
        }
        let mut changed = 0u32;
        let mut total = 0u32;
        for gy in 1..15 {
            let y = ((gy as u64 * u64::from(self.height)) / 16) as i32;
            for gx in 1..23 {
                let x = ((gx as u64 * u64::from(self.width)) / 24) as i32;
                let a = self.rgb(x, y);
                let b = other.rgb(x, y);
                let d = (i32::from(a[0]) - i32::from(b[0])).abs()
                    + (i32::from(a[1]) - i32::from(b[1])).abs()
                    + (i32::from(a[2]) - i32::from(b[2])).abs();
                if d >= 42 {
                    changed += 1;
                }
                total += 1;
            }
        }
        if total == 0 {
            0.0
        } else {
            changed as f32 / total as f32
        }
    }

    /// Playfield-only normalized diff (`gy in 4..14`, i.e. `25%..87.5%` height),
    /// excluding a `radius`-px box around `(ex_x, ex_y)` so a hovered object's
    /// own highlight/bob animation never blocks board-settle detection.
    pub(crate) fn playfield_diff_excluding(
        &self,
        other: &Self,
        ex_x: i32,
        ex_y: i32,
        radius: i32,
    ) -> f32 {
        if self.width != other.width || self.height != other.height {
            return 1.0;
        }
        let mut changed = 0u32;
        let mut total = 0u32;
        for gy in 4..14 {
            let y = ((gy as u64 * u64::from(self.height)) / 16) as i32;
            for gx in 1..23 {
                let x = ((gx as u64 * u64::from(self.width)) / 24) as i32;
                if (x - ex_x).abs() <= radius && (y - ex_y).abs() <= radius {
                    continue;
                }
                let a = self.rgb(x, y);
                let b = other.rgb(x, y);
                let d = (i32::from(a[0]) - i32::from(b[0])).abs()
                    + (i32::from(a[1]) - i32::from(b[1])).abs()
                    + (i32::from(a[2]) - i32::from(b[2])).abs();
                if d >= 42 {
                    changed += 1;
                }
                total += 1;
            }
        }
        changed as f32 / total.max(1) as f32
    }
}

/// Captured ROI baseline for relative (`bright`/`dark`/`change`) condition checks.
#[derive(Clone)]
pub(crate) struct RoiBaseline {
    pub rect: [i32; 4],
    pub stride: i32,
    pub samples: Vec<[u8; 3]>,
    pub mean_luma: f32,
}

impl RoiBaseline {
    pub(crate) fn capture(frame: &BgraView<'_>, rect: [i32; 4]) -> Self {
        let [x1, y1, x2, y2] = clamp_rect(rect, frame.width, frame.height);
        let w = (x2 - x1).max(1);
        let h = (y2 - y1).max(1);
        // Keep stride <= 3 so thin 2px vector crosshairs/rings inside large
        // viewport ROIs (e.g. 380x280 inset cameras) are never skipped.
        let stride = (((w * h) as f32 / 8100.0).sqrt().ceil() as i32).clamp(1, 3);
        let mut samples = Vec::new();
        let mut luma_sum = 0u64;
        let mut y = y1;
        while y <= y2 {
            let mut x = x1;
            while x <= x2 {
                let rgb = frame.rgb(x, y);
                luma_sum +=
                    (u64::from(rgb[0]) * 77 + u64::from(rgb[1]) * 150 + u64::from(rgb[2]) * 29)
                        >> 8;
                samples.push(rgb);
                x += stride;
            }
            y += stride;
        }
        let mean_luma = if samples.is_empty() {
            0.0
        } else {
            luma_sum as f32 / samples.len() as f32
        };
        Self {
            rect: [x1, y1, x2, y2],
            stride,
            samples,
            mean_luma,
        }
    }

    pub(crate) fn matches(&self, frame: &BgraView<'_>, cond: VisualCondition) -> bool {
        let [x1, y1, x2, y2] = self.rect;
        let mut hits = 0u32;
        let mut vivid_hits = 0u32;
        let mut total = 0u32;
        let mut luma_sum = 0u64;
        let mut diff_sum = 0u64;
        let mut idx = 0usize;
        let mut y = y1;
        while y <= y2 {
            let mut x = x1;
            while x <= x2 {
                let [r, g, b] = frame.rgb(x, y);
                let luma = (u32::from(r) * 77 + u32::from(g) * 150 + u32::from(b) * 29) >> 8;
                luma_sum += u64::from(luma);
                if let Some(&[br, bg, bb]) = self.samples.get(idx) {
                    diff_sum += u64::from(
                        (i32::from(r) - i32::from(br)).unsigned_abs()
                            + (i32::from(g) - i32::from(bg)).unsigned_abs()
                            + (i32::from(b) - i32::from(bb)).unsigned_abs(),
                    );
                }
                let (matched, vivid) = match cond {
                    VisualCondition::Green => {
                        let m = g >= 170
                            && i32::from(g) - i32::from(r) >= 26
                            && i32::from(g) - i32::from(b) >= 18;
                        let v = g >= 185
                            && i32::from(g) - i32::from(r) >= 48
                            && i32::from(g) - i32::from(b) >= 36;
                        (m, v)
                    }
                    VisualCondition::Red => {
                        let m = r >= 150
                            && i32::from(r) - i32::from(g) >= 45
                            && i32::from(r) - i32::from(b) >= 45;
                        let v = r >= 190
                            && i32::from(r) - i32::from(g) >= 65
                            && i32::from(r) - i32::from(b) >= 65;
                        (m, v)
                    }
                    VisualCondition::Yellow => {
                        let m = r >= 175
                            && g >= 140
                            && b <= 165
                            && i32::from(r) - i32::from(b) >= 65
                            && i32::from(g) - i32::from(b) >= 35;
                        let v = r >= 200
                            && g >= 165
                            && b <= 135
                            && i32::from(r) - i32::from(b) >= 90
                            && i32::from(g) - i32::from(b) >= 50;
                        (m, v)
                    }
                    VisualCondition::Cyan => {
                        let m = g >= 165
                            && b >= 155
                            && (i32::from(g) + i32::from(b) - 2 * i32::from(r)) >= 48;
                        let v = g >= 185
                            && b >= 180
                            && (i32::from(g) + i32::from(b) - 2 * i32::from(r)) >= 90;
                        (m, v)
                    }
                    VisualCondition::Blue => {
                        let m = b >= 150
                            && i32::from(b) - i32::from(r) >= 38
                            && i32::from(b) - i32::from(g) >= 18;
                        let v = b >= 190
                            && i32::from(b) - i32::from(r) >= 65
                            && i32::from(b) - i32::from(g) >= 36;
                        (m, v)
                    }
                    VisualCondition::Purple => {
                        let m = r >= 120
                            && b >= 155
                            && (i32::from(r) + i32::from(b) - 2 * i32::from(g)) >= 55;
                        let v = r >= 155
                            && b >= 185
                            && (i32::from(r) + i32::from(b) - 2 * i32::from(g)) >= 95;
                        (m, v)
                    }
                    VisualCondition::White => {
                        let m = r >= 225 && g >= 225 && b >= 220;
                        (m, r >= 242 && g >= 242 && b >= 240)
                    }
                    VisualCondition::Bright | VisualCondition::Dark | VisualCondition::Change => {
                        (false, false)
                    }
                };
                if matched {
                    hits += 1;
                }
                if vivid {
                    vivid_hits += 1;
                }
                total += 1;
                idx += 1;
                x += self.stride;
            }
            y += self.stride;
        }
        if total == 0 {
            return false;
        }
        match cond {
            VisualCondition::Bright => {
                let cur_luma = luma_sum as f32 / total as f32;
                cur_luma - self.mean_luma >= 24.0
            }
            VisualCondition::Dark => {
                let cur_luma = luma_sum as f32 / total as f32;
                self.mean_luma - cur_luma >= 24.0
            }
            VisualCondition::Change => {
                let mean_l1 = diff_sum as f32 / (total as f32 * 3.0);
                mean_l1 >= 18.0
            }
            _ => {
                let ratio = hits as f32 / total as f32;
                (ratio >= 0.012 && hits >= 5) || hits >= 22 || vivid_hits >= 4
            }
        }
    }
}

#[inline]
fn clamp_rect(rect: [i32; 4], w: u32, h: u32) -> [i32; 4] {
    let max_x = (w as i32 - 1).max(0);
    let max_y = (h as i32 - 1).max(0);
    let x1 = rect[0].clamp(0, max_x);
    let y1 = rect[1].clamp(0, max_y);
    let x2 = rect[2].clamp(x1, max_x);
    let y2 = rect[3].clamp(y1, max_y);
    [x1, y1, x2, y2]
}

/// Sparse `(dx, dy, [r, g, b])` patch/collar template for sub-millisecond 2D visual tracking.
#[derive(Clone)]
pub(crate) struct SparseTemplate {
    pub points: Vec<(i32, i32, [u8; 3])>,
}

impl SparseTemplate {
    /// Capture a dense `25×25` (stride 2 → 169 samples) patch around `(cx, cy)`.
    pub(crate) fn capture_patch(
        frame: &BgraView<'_>,
        cx: i32,
        cy: i32,
        radius: i32,
        step: i32,
    ) -> Self {
        let mut points = Vec::new();
        let mut dy = -radius;
        while dy <= radius {
            let mut dx = -radius;
            while dx <= radius {
                points.push((dx, dy, frame.rgb(cx + dx, cy + dy)));
                dx += step;
            }
            dy += step;
        }
        Self { points }
    }

    /// Capture an unoccluded collar template OUTSIDE an automatically-detected
    /// cursor-attached overlay bounding box `[ox1, oy1, ox2, oy2]` (relative to
    /// `(cx, cy)`), selecting high-contrast foreground collar pixels that stick
    /// out beyond the overlay (e.g. a card header & colored side borders).
    pub(crate) fn capture_collar(
        frame: &BgraView<'_>,
        cx: i32,
        cy: i32,
        overlay_rel: [i32; 4],
    ) -> Self {
        let [ox1, oy1, ox2, oy2] = overlay_rel;
        let pad_x = 24;
        let pad_y = 32;
        let mut points = Vec::new();
        // Top collar band (immediately above the occluding overlay).
        let mut dy = oy1 - pad_y;
        while dy <= oy1 - 4 {
            let mut dx = ox1 + 6;
            while dx <= ox2 - 6 {
                points.push((dx, dy, frame.rgb(cx + dx, cy + dy)));
                dx += 6;
            }
            dy += 5;
        }
        // Bottom collar band.
        let mut dy = oy2 + 4;
        while dy <= oy2 + 22 {
            let mut dx = ox1 + 10;
            while dx <= ox2 - 10 {
                points.push((dx, dy, frame.rgb(cx + dx, cy + dy)));
                dx += 8;
            }
            dy += 6;
        }
        // Left & right side wings.
        let mut dy = oy1 - 12;
        while dy <= oy2 + 10 {
            for dx in [ox1 - 16, ox1 - 8, ox2 + 8, ox2 + 16] {
                points.push((dx, dy, frame.rgb(cx + dx, cy + dy)));
            }
            dy += 7;
        }
        // Prefer foreground-contrasting collar pixels (differing from row side
        // margins) when enough exist, so wall-bounce transitions never confuse
        // empty dark background with the moving foreground card.
        let bg_l = frame.rgb(12.min(frame.width as i32 - 1), cy);
        let bg_r = frame.rgb((frame.width as i32 - 13).max(0), cy);
        let fg_points: Vec<(i32, i32, [u8; 3])> = points
            .iter()
            .copied()
            .filter(|&(_, _, [r, g, b])| {
                let dl = (i32::from(r) - i32::from(bg_l[0])).abs()
                    + (i32::from(g) - i32::from(bg_l[1])).abs()
                    + (i32::from(b) - i32::from(bg_l[2])).abs();
                let dr = (i32::from(r) - i32::from(bg_r[0])).abs()
                    + (i32::from(g) - i32::from(bg_r[1])).abs()
                    + (i32::from(b) - i32::from(bg_r[2])).abs();
                dl.min(dr) >= 34
            })
            .collect();
        if fg_points.len() >= 14 {
            return Self { points: fg_points };
        }
        // Keep up to 160 well-spaced samples; fallback to standard patch if empty.
        if points.is_empty() {
            return Self::capture_patch(frame, cx, cy, 16, 2);
        }
        let _ = pad_x;
        Self { points }
    }

    /// Mean per-channel absolute difference (`0.0..=255.0`) at candidate `(cx, cy)`.
    #[inline]
    pub(crate) fn sad(&self, frame: &BgraView<'_>, cx: i32, cy: i32) -> f32 {
        if self.points.is_empty() {
            return 255.0;
        }
        let mut acc = 0u32;
        for &(dx, dy, [tr, tg, tb]) in &self.points {
            let [r, g, b] = frame.rgb(cx + dx, cy + dy);
            acc += (i32::from(r) - i32::from(tr)).unsigned_abs()
                + (i32::from(g) - i32::from(tg)).unsigned_abs()
                + (i32::from(b) - i32::from(tb)).unsigned_abs();
        }
        acc as f32 / (self.points.len() as f32 * 3.0)
    }

    /// Re-locate this template inside a fresh live frame `frame` around `(cx, cy)`
    /// within `±rx × ±ry` (coarse stride 4, then 1-pixel refinement). Returns
    /// `Some((best_x, best_y, best_sad))` when the template is non-uniform and
    /// finds a clear match (`best_sad < 42.0`).
    pub(crate) fn relocate_in(
        &self,
        frame: &BgraView<'_>,
        cx: i32,
        cy: i32,
        rx: i32,
        ry: i32,
    ) -> Option<(i32, i32, f32)> {
        if self.points.len() < 9 {
            return None;
        }
        let orig_sad = self.sad(frame, cx, cy);
        if orig_sad < 10.0 {
            return Some((cx, cy, orig_sad));
        }
        // Reject flat background patches that haven't actually moved away from `(cx, cy)`.
        let (mut min_l, mut max_l) = (255u16, 0u16);
        for &(_, _, [r, g, b]) in &self.points {
            let l = (u16::from(r) * 77 + u16::from(g) * 150 + u16::from(b) * 29) >> 8;
            min_l = min_l.min(l);
            max_l = max_l.max(l);
        }
        if max_l.saturating_sub(min_l) < 12 && orig_sad < 18.0 {
            return None;
        }
        let mut best_x = cx;
        let mut best_y = cy;
        let mut best_cost = orig_sad;
        let mut best_sad = orig_sad;
        let min_x = 16;
        let max_x = (frame.width as i32 - 17).max(min_x);
        let min_y = 64.min(frame.height as i32 / 4);
        let max_y = (frame.height as i32 - 17).max(min_y);
        let step = 4i32;
        let mut dy = -ry;
        while dy <= ry {
            let ky = (cy + dy).clamp(min_y, max_y);
            let mut dx = -rx;
            while dx <= rx {
                let kx = (cx + dx).clamp(min_x, max_x);
                let s = self.sad(frame, kx, ky);
                let dist_pen = ((kx - cx) as f32).hypot((ky - cy) as f32) * 0.025;
                let cost = s + dist_pen;
                if cost < best_cost {
                    best_cost = cost;
                    best_sad = s;
                    best_x = kx;
                    best_y = ky;
                }
                dx += step;
            }
            dy += step;
        }
        let (rx0, ry0) = (best_x, best_y);
        for dy in -step..=step {
            let ky = (ry0 + dy).clamp(min_y, max_y);
            for dx in -step..=step {
                let kx = (rx0 + dx).clamp(min_x, max_x);
                let s = self.sad(frame, kx, ky);
                let dist_pen = ((kx - cx) as f32).hypot((ky - cy) as f32) * 0.025;
                let cost = s + dist_pen;
                if cost < best_cost {
                    best_cost = cost;
                    best_sad = s;
                    best_x = kx;
                    best_y = ky;
                }
            }
        }
        (best_sad < 42.0 && best_sad + 10.0 < orig_sad).then_some((best_x, best_y, best_sad))
    }

    /// Gently blend template toward current observation (`alpha` e.g. `0.06`).
    pub(crate) fn blend(&mut self, frame: &BgraView<'_>, cx: i32, cy: i32, alpha: f32) {
        let keep = 1.0 - alpha;
        for (dx, dy, rgb) in &mut self.points {
            let [r, g, b] = frame.rgb(cx + *dx, cy + *dy);
            rgb[0] = (f32::from(rgb[0]) * keep + f32::from(r) * alpha).round() as u8;
            rgb[1] = (f32::from(rgb[1]) * keep + f32::from(g) * alpha).round() as u8;
            rgb[2] = (f32::from(rgb[2]) * keep + f32::from(b) * alpha).round() as u8;
        }
    }
}

/// Detect whether pressing down at `(cx, cy)` spawned a cursor-attached opaque
/// overlay/brush by taking the tight bounding box of pixels changed between
/// `before` and `after` within `±170 × ±100` around `(cx, cy)`.
pub(crate) fn detect_cursor_overlay_rel(
    before: &BgraView<'_>,
    after: &BgraView<'_>,
    cx: i32,
    cy: i32,
) -> Option<[i32; 4]> {
    if before.width != after.width || before.height != after.height {
        return None;
    }
    let mut min_dx = i32::MAX;
    let mut min_dy = i32::MAX;
    let mut max_dx = i32::MIN;
    let mut max_dy = i32::MIN;
    let mut count = 0u32;
    let mut dy = -96;
    while dy <= 96 {
        let mut dx = -168;
        while dx <= 168 {
            let a = before.rgb(cx + dx, cy + dy);
            let b = after.rgb(cx + dx, cy + dy);
            let d = (i32::from(a[0]) - i32::from(b[0])).abs()
                + (i32::from(a[1]) - i32::from(b[1])).abs()
                + (i32::from(a[2]) - i32::from(b[2])).abs();
            if d >= 64 {
                min_dx = min_dx.min(dx);
                min_dy = min_dy.min(dy);
                max_dx = max_dx.max(dx);
                max_dy = max_dy.max(dy);
                count += 1;
            }
            dx += 4;
        }
        dy += 4;
    }
    if count >= 40 && (max_dx - min_dx) >= 48 && (max_dy - min_dy) >= 28 {
        Some([min_dx, min_dy, max_dx, max_dy])
    } else {
        None
    }
}

/// Momentum-preserving 2D visual object tracker step (pure function, easy to unit test).
pub(crate) struct MomentumTracker {
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub total_travel: f32,
    pub init_tpl: SparseTemplate,
    pub ema_tpl: SparseTemplate,
    pub last_sad: f32,
}

impl MomentumTracker {
    pub(crate) fn new(x: i32, y: i32, init_tpl: SparseTemplate) -> Self {
        Self {
            x: x as f32,
            y: y as f32,
            vx: 0.0,
            vy: 0.0,
            total_travel: 0.0,
            ema_tpl: init_tpl.clone(),
            init_tpl,
            last_sad: 0.0,
        }
    }

    /// Update tracker on `cur` given `prev` and `dt_secs`, returning the step
    /// displacement in pixels.
    pub(crate) fn update(
        &mut self,
        prev: &BgraView<'_>,
        cur: &BgraView<'_>,
        dt_secs: f32,
        collar_mode: bool,
    ) -> f32 {
        let dt = dt_secs.clamp(0.006, 0.08);
        let speed = self.vx.hypot(self.vy);
        let vel_scale = if collar_mode { 0.35 } else { 1.0 };
        let pred_x = (self.x + self.vx * dt * vel_scale).clamp(16.0, cur.width as f32 - 17.0);
        let pred_y = (self.y + self.vy * dt * vel_scale).clamp(16.0, cur.height as f32 - 17.0);

        // Check whether the old position vacated (object launched from rest).
        let old_diff = self
            .init_tpl
            .sad(cur, self.x.round() as i32, self.y.round() as i32);
        let vacated = !collar_mode && speed < 85.0 && old_diff > 18.0;

        let (rx, ry, step) = if collar_mode {
            (48i32, 16i32, 2i32)
        } else if speed >= 85.0 {
            // Wide horizontal window `(68 px)` handles 300ms L5 swaps (>2600 px/s)
            // while keeping `ry = 34 px` tighter than opposing parabolic arc
            // separation (~80 px) so crossing identical objects keep identity.
            (68i32, 34i32, 3i32)
        } else if vacated {
            // Wide vertical + horizontal search catches objects dropping down
            // from an elevated reveal pose onto a table row before swapping.
            (84i32, 135i32, 4i32)
        } else {
            (44i32, 30i32, 2i32)
        };

        let pcx = pred_x.round() as i32;
        let pcy = pred_y.round() as i32;
        let mut best_x = pcx;
        let mut best_y = pcy;
        let mut best_cost = f32::MAX;
        let mut best_raw_sad = 255.0f32;

        let dist_weight = if !collar_mode && speed >= 160.0 {
            0.24
        } else {
            0.13
        };
        let eval = |kx: i32, ky: i32| -> (f32, f32) {
            let s0 = self.init_tpl.sad(cur, kx, ky);
            let s1 = self.ema_tpl.sad(cur, kx, ky);
            let raw_sad = 0.65 * s0 + 0.35 * s1;
            let dist = ((kx as f32 - pred_x).hypot(ky as f32 - pred_y)) * dist_weight;
            // Prevent identical crossing objects moving in opposite directions
            // along parabolic arcs from swapping identities mid-flight.
            let reversal_penalty = if !collar_mode && speed >= 220.0 {
                let step_dx = kx as f32 - self.x;
                let step_dy = ky as f32 - self.y;
                let step_norm = step_dx.hypot(step_dy);
                if step_norm >= 6.0
                    && (step_dx * self.vx + step_dy * self.vy) < -0.15 * speed * step_norm
                {
                    11.0
                } else {
                    0.0
                }
            } else {
                0.0
            };
            // When the old cell vacated (e.g. cup just started swapping), favor
            // regions that actually changed vs `prev` so stationary neighbors
            // never steal the lock.
            let motion_bonus = if vacated {
                let p_rgb = prev.rgb(kx, ky);
                let c_rgb = cur.rgb(kx, ky);
                let m = ((i32::from(p_rgb[0]) - i32::from(c_rgb[0])).abs()
                    + (i32::from(p_rgb[1]) - i32::from(c_rgb[1])).abs()
                    + (i32::from(p_rgb[2]) - i32::from(c_rgb[2])).abs())
                    as f32
                    / 3.0;
                if m > 10.0 { 7.5 } else { 0.0 }
            } else {
                0.0
            };
            (raw_sad + dist + reversal_penalty - motion_bonus, raw_sad)
        };

        let mut dy = -ry;
        while dy <= ry {
            let ky = (pcy + dy).clamp(12, cur.height as i32 - 13);
            let mut dx = -rx;
            while dx <= rx {
                let kx = (pcx + dx).clamp(12, cur.width as i32 - 13);
                let (cost, raw_sad) = eval(kx, ky);
                if cost < best_cost {
                    best_cost = cost;
                    best_raw_sad = raw_sad;
                    best_x = kx;
                    best_y = ky;
                }
                dx += step;
            }
            dy += step;
        }

        // 1-pixel refinement around coarse optimum.
        let (rx0, ry0) = (best_x, best_y);
        for dy in -step..=step {
            let ky = (ry0 + dy).clamp(12, cur.height as i32 - 13);
            for dx in -step..=step {
                let kx = (rx0 + dx).clamp(12, cur.width as i32 - 13);
                let (cost, raw_sad) = eval(kx, ky);
                if cost < best_cost {
                    best_cost = cost;
                    best_raw_sad = raw_sad;
                    best_x = kx;
                    best_y = ky;
                }
            }
        }

        // If local optical tracking lost the object onto blank background
        // (`best_raw_sad > 38`), perform an immediate wide `init_tpl` re-acquisition
        // before committing a background coordinate.
        if !collar_mode
            && best_raw_sad > 38.0
            && let Some((rx_rec, ry_rec, rec_sad)) =
                self.init_tpl.relocate_in(cur, pcx, pcy, 112, 68)
            && rec_sad + 7.0 < best_raw_sad
        {
            best_x = rx_rec;
            best_y = ry_rec;
            best_raw_sad = rec_sad;
        }

        let nx = best_x as f32;
        let ny = best_y as f32;
        let step_dist = (nx - self.x).hypot(ny - self.y);
        let inst_vx = ((nx - self.x) / dt).clamp(-6500.0, 6500.0);
        let inst_vy = ((ny - self.y) / dt).clamp(-6500.0, 6500.0);
        self.vx = 0.55 * inst_vx + 0.45 * self.vx;
        self.vy = 0.55 * inst_vy + 0.45 * self.vy;
        if step_dist < 1.5 {
            self.vx *= 0.35;
            self.vy *= 0.35;
        }
        self.x = nx;
        self.y = ny;
        self.total_travel += step_dist;
        self.last_sad = best_raw_sad;
        if best_raw_sad < 20.0 && !collar_mode {
            self.ema_tpl.blend(cur, best_x, best_y, 0.05);
        }
        step_dist
    }
}

/// Compact downscaled BGRA frame captured at ~30 Hz during VLM inference so
/// 60 Hz visual trackers (`track_follow`, `track_hold`) can replay every frame
/// of motion that elapsed while the model was thinking (`[T_sent .. T_now]`).
pub(crate) struct ThinkReplayFrame {
    pub captured_at: Instant,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl ThinkReplayFrame {
    #[inline]
    fn scale_divisor(width: u32) -> u32 {
        if width >= 1200 {
            3
        } else if width >= 700 {
            2
        } else {
            1
        }
    }

    pub(crate) fn from_bgra_downsampled(
        captured_at: Instant,
        width: u32,
        height: u32,
        src: &[u8],
    ) -> Self {
        let div = Self::scale_divisor(width);
        let dw = (width / div).max(1);
        let dh = (height / div).max(1);
        let mut bgra = vec![0u8; (dw * dh * 4) as usize];
        let stride = width as usize * 4;
        for dy in 0..dh {
            let sy = (dy * div).min(height.saturating_sub(1)) as usize;
            let srow = sy * stride;
            let drow = (dy * dw) as usize * 4;
            for dx in 0..dw {
                let sx = (dx * div).min(width.saturating_sub(1)) as usize;
                let si = srow + sx * 4;
                let di = drow + dx as usize * 4;
                if si + 4 <= src.len() {
                    bgra[di..di + 4].copy_from_slice(&src[si..si + 4]);
                }
            }
        }
        Self {
            captured_at,
            width: dw,
            height: dh,
            bgra,
        }
    }

    #[cfg(windows)]
    pub(crate) fn from_rgba_downsampled(
        captured_at: Instant,
        width: u32,
        height: u32,
        src: &[u8],
    ) -> Self {
        let div = Self::scale_divisor(width);
        let dw = (width / div).max(1);
        let dh = (height / div).max(1);
        let mut bgra = vec![0u8; (dw * dh * 4) as usize];
        let stride = width as usize * 4;
        for dy in 0..dh {
            let sy = (dy * div).min(height.saturating_sub(1)) as usize;
            let srow = sy * stride;
            let drow = (dy * dw) as usize * 4;
            for dx in 0..dw {
                let sx = (dx * div).min(width.saturating_sub(1)) as usize;
                let si = srow + sx * 4;
                let di = drow + dx as usize * 4;
                if si + 4 <= src.len() {
                    bgra[di] = src[si + 2];
                    bgra[di + 1] = src[si + 1];
                    bgra[di + 2] = src[si];
                    bgra[di + 3] = 255;
                }
            }
        }
        Self {
            captured_at,
            width: dw,
            height: dh,
            bgra,
        }
    }
}

pub(crate) struct ReplayEstimate {
    pub x: i32,
    pub y: i32,
    pub vx: f32,
    pub vy: f32,
    pub travel_full: f32,
    pub tail_still_ms: u64,
    pub frames_replayed: usize,
}

/// Replay `MomentumTracker` forward across frames recorded during VLM latency
/// (`[T_sent .. T_now]`), mapping `(x0_full, y0_full)` cleanly to the object's
/// live position and velocity at `T_now` in `< 3 ms` CPU.
/// When `horizontal_band` is true (e.g. `track_hold` on a row-drifting card),
/// vertical search is tightly bounded so replay never jumps across adjacent rows.
pub(crate) fn replay_think_history(
    history: &[ThinkReplayFrame],
    x0_full: i32,
    y0_full: i32,
    full_w: u32,
    full_h: u32,
    horizontal_band: bool,
) -> Option<ReplayEstimate> {
    if history.len() < 2 || full_w < 32 || full_h < 32 {
        return None;
    }
    let f0 = &history[0];
    let v0 = BgraView::new(&f0.bgra, f0.width, f0.height)?;
    let sx = f0.width as f32 / full_w as f32;
    let sy = f0.height as f32 / full_h as f32;
    if sx <= 0.05 || sy <= 0.05 {
        return None;
    }
    let hx0 = ((x0_full as f32) * sx)
        .round()
        .clamp(8.0, (f0.width as f32 - 9.0).max(8.0)) as i32;
    let hy0 = ((y0_full as f32) * sy)
        .round()
        .clamp(8.0, (f0.height as f32 - 9.0).max(8.0)) as i32;
    let radius = ((16.0 * sx).round() as i32).clamp(5, 12);
    let tpl = SparseTemplate::capture_patch(&v0, hx0, hy0, radius, 1);
    let mut tracker = MomentumTracker::new(hx0, hy0, tpl);

    let mut prev_idx = 0usize;
    let mut still_ms = 0u64;
    let mut replayed = 0usize;
    let hy_band = (10.0 * sy / sx.max(0.1)).clamp(6.0, 14.0);
    for idx in 1..history.len() {
        let prev = &history[prev_idx];
        let cur = &history[idx];
        if cur.width != f0.width || cur.height != f0.height {
            continue;
        }
        let Some(pv) = BgraView::new(&prev.bgra, prev.width, prev.height) else {
            continue;
        };
        let Some(cv) = BgraView::new(&cur.bgra, cur.width, cur.height) else {
            continue;
        };
        let dt_ms = cur
            .captured_at
            .saturating_duration_since(prev.captured_at)
            .as_millis() as u64;
        let dt = (dt_ms as f32 / 1000.0).clamp(0.012, 0.08);
        let step_scaled = tracker.update(&pv, &cv, dt, horizontal_band);
        if horizontal_band {
            tracker.y = tracker.y.clamp(hy0 as f32 - hy_band, hy0 as f32 + hy_band);
        }
        let step_full = step_scaled / sx.min(sy);
        if step_full < 3.0 {
            still_ms = still_ms.saturating_add(dt_ms);
        } else {
            still_ms = 0;
        }
        prev_idx = idx;
        replayed += 1;
    }
    if replayed == 0 {
        return None;
    }
    let rx = (tracker.x / sx)
        .round()
        .clamp(16.0, (full_w as f32 - 17.0).max(16.0)) as i32;
    let ry = (tracker.y / sy)
        .round()
        .clamp(16.0, (full_h as f32 - 17.0).max(16.0)) as i32;
    Some(ReplayEstimate {
        x: rx,
        y: ry,
        vx: tracker.vx / sx,
        vy: tracker.vy / sy,
        travel_full: tracker.total_travel / sx.min(sy),
        tail_still_ms: still_ms,
        frames_replayed: replayed,
    })
}
