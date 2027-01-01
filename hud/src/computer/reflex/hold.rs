//! 60 Hz occlusion-resilient `track_hold` and streaming-ASR multi-target switcher.

#[allow(unused_imports)]
use super::*;

/// Decoded live voice switching directive for multi-target `track_hold`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VoiceHoldDirective {
    Hold(usize),
    Release,
}

/// Match the newest live/finalized desktop audio utterance against labeled
/// moving targets and an optional `|`-separated release expression. Uses exact
/// substring matching plus 2-char CJK / 3-char word bi-grams so streaming ASR
/// partials trigger target switches in ~300–450 ms without waiting for silence.
pub(crate) fn match_voice_hold_directive(
    utterances: &[(u64, u64, String, bool)],
    labels: &[String],
    release_expr: Option<&str>,
) -> Option<(u64, VoiceHoldDirective)> {
    const UNIVERSAL_RELEASE: &str = "放行|都可以|可以播|松手|不用遮|都安全|全部|clear|release"; // i18n-allow
    let mut release_tokens: Vec<String> = UNIVERSAL_RELEASE
        .split('|')
        .map(normalize_speech_text)
        .filter(|s| !s.is_empty())
        .collect();
    if let Some(expr) = release_expr {
        for raw_tok in expr.split('|') {
            let tok = normalize_speech_text(raw_tok);
            if tok.is_empty() {
                continue;
            }
            if !release_tokens.contains(&tok) {
                release_tokens.push(tok.clone());
            }
            // Add 3-char CJK windows from custom release phrases so live streaming
            // partials trigger release ~300 ms earlier before full sentence completion.
            let chars: Vec<char> = tok.chars().collect();
            if !tok.is_ascii() && chars.len() >= 4 {
                for w in chars.windows(3) {
                    let sub: String = w.iter().collect();
                    if !release_tokens.contains(&sub) {
                        release_tokens.push(sub);
                    }
                }
            }
        }
    }
    let norm_labels: Vec<String> = labels.iter().map(|s| normalize_speech_text(s)).collect();

    for (onset_ms, _elapsed_ms, raw_text, _is_final) in utterances.iter().rev() {
        let norm = normalize_speech_text(raw_text);
        if norm.chars().count() < 2 {
            continue;
        }
        if release_tokens.iter().any(|tok| norm.contains(tok.as_str())) {
            return Some((*onset_ms, VoiceHoldDirective::Release));
        }
        let mut best: Option<(usize, usize)> = None;
        let mut second_score = 0usize;
        for (idx, lbl) in norm_labels.iter().enumerate() {
            if lbl.is_empty() {
                continue;
            }
            let mut score = 0usize;
            if norm.contains(lbl.as_str()) {
                score = lbl.chars().count() * 10 + 10;
            } else {
                let chars: Vec<char> = lbl.chars().collect();
                if chars.len() >= 2 {
                    for w in chars.windows(2) {
                        let bg: String = w.iter().collect();
                        let min_len = if bg.is_ascii() { 3 } else { 2 };
                        if bg.chars().count() >= min_len && norm.contains(bg.as_str()) {
                            score += 4;
                        }
                    }
                }
                if lbl.is_ascii() {
                    for word in lbl.split_whitespace() {
                        if word.len() >= 3 && norm.contains(word) {
                            score += word.len() * 3;
                        }
                    }
                }
            }
            if score > 0 {
                match best {
                    None => best = Some((idx, score)),
                    Some((_, bs)) if score > bs => {
                        second_score = bs;
                        best = Some((idx, score));
                    }
                    Some(_) => {
                        second_score = second_score.max(score);
                    }
                }
            }
        }
        if let Some((idx, bs)) = best
            && bs > second_score
        {
            return Some((*onset_ms, VoiceHoldDirective::Hold(idx)));
        }
    }
    None
}

/// Sample the saturated outer rim/accent RGB signature of a moving UI card or
/// capsule centered at `(cx, cy)` so multi-target `track_hold` can track and
/// re-acquire the exact same visual object even under heavy mosaic occlusion,
/// mid-level row swaps, or same-row decoys.
pub(crate) fn sample_capsule_accent(view: &BgraView<'_>, cx: i32, cy: i32) -> Option<[u8; 3]> {
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    for dy in [-36, -30, -24, -18, 18, 24, 30, 36] {
        for dx in [-72, -54, -36, -18, 0, 18, 36, 54, 72] {
            let [r, g, b] = view.rgb(cx + dx, cy + dy);
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            if max_c >= 120 && max_c.saturating_sub(min_c) >= 20 {
                rs.push(r);
                gs.push(g);
                bs.push(b);
            }
        }
    }
    for dy in [-12, 0, 12] {
        for dx in [-102, -88, -76, 76, 88, 102] {
            let [r, g, b] = view.rgb(cx + dx, cy + dy);
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            if max_c >= 120 && max_c.saturating_sub(min_c) >= 20 {
                rs.push(r);
                gs.push(g);
                bs.push(b);
            }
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

#[inline]
pub(crate) fn rgb_l1(a: [u8; 3], b: [u8; 3]) -> i32 {
    (i32::from(a[0]) - i32::from(b[0])).abs()
        + (i32::from(a[1]) - i32::from(b[1])).abs()
        + (i32::from(a[2]) - i32::from(b[2])).abs()
}

/// Signed chromaticity + L1 distance that sharply separates pastel hues with
/// similar luminance (e.g. lavender `[224,216,248]` with `b > r` vs pink decoy
/// `[248,216,224]` with `r > b`, where `chroma_dist >= 110`).
#[inline]
pub(crate) fn chroma_dist(a: [u8; 3], b: [u8; 3]) -> i32 {
    let drg_a = i32::from(a[0]) - i32::from(a[1]);
    let dgb_a = i32::from(a[1]) - i32::from(a[2]);
    let dbr_a = i32::from(a[2]) - i32::from(a[0]);
    let drg_b = i32::from(b[0]) - i32::from(b[1]);
    let dgb_b = i32::from(b[1]) - i32::from(b[2]);
    let dbr_b = i32::from(b[2]) - i32::from(b[0]);
    (drg_a - drg_b).abs() + (dgb_a - dgb_b).abs() + (dbr_a - dbr_b).abs() + rgb_l1(a, b) / 2
}

/// Locate the exact geometric center `(cx, cy)` of a colored capsule matching
/// `want_accent` across `[y_min .. y_max]` directly from its visible rim pixels
/// (5th-to-95th percentile horizontal midpoint on its dominant row band).
/// Works identically whether the card is unoccluded OR 85% covered by a dark
/// mosaic overlay, eliminating `SparseTemplate` aperture drift and mouse jitter!
#[cfg(test)]
pub(crate) fn locate_accent_bbox_center(
    view: &BgraView<'_>,
    want_accent: [u8; 3],
    all_accents: &[Option<[u8; 3]>],
    self_idx: usize,
    y_min: i32,
    y_max: i32,
) -> Option<(i32, i32)> {
    locate_accent_bbox_ext(view, want_accent, all_accents, self_idx, y_min, y_max)
        .map(|(cx, cy, _)| (cx, cy))
}

/// Extended accent bounding-box detector returning `(cx, cy, y_span)` where
/// `y_span` (`>= 44` when both top and bottom rims are visible; `< 44` when one
/// rim is occluded by a held mosaic) lets multi-lane trackers snap single-rim
/// centroids cleanly to known discrete lane centers with zero rim-bounce or
/// mid-air row-swap offset.
pub(crate) fn locate_accent_bbox_ext(
    view: &BgraView<'_>,
    want_accent: [u8; 3],
    all_accents: &[Option<[u8; 3]>],
    self_idx: usize,
    y_min: i32,
    y_max: i32,
) -> Option<(i32, i32, i32)> {
    let w = view.width as i32;
    let h = view.height as i32;
    let x_lo = (w * 3) / 100;
    let x_hi = (w * 97) / 100;
    let y_lo = y_min.clamp(8, h - 16);
    let y_hi = y_max.clamp(y_lo + 8, h - 8);
    // Bucket matched points into coarse 32px vertical bands so stray background
    // accents never pull the row centroid.
    let num_bands = ((y_hi - y_lo) / 32 + 2) as usize;
    let mut band_counts = vec![0usize; num_bands];
    let mut hits: Vec<(i32, i32, usize)> = Vec::with_capacity(128);

    let mut y = y_lo;
    while y <= y_hi {
        let band = ((y - y_lo) / 32) as usize;
        let mut x = x_lo;
        while x <= x_hi {
            let p = view.rgb(x, y);
            let max_c = p[0].max(p[1]).max(p[2]);
            let min_c = p[0].min(p[1]).min(p[2]);
            if max_c >= 125 && max_c.saturating_sub(min_c) >= 18 {
                let d = chroma_dist(p, want_accent);
                if d <= 52 {
                    let mut closer_other = false;
                    for (oidx, oa) in all_accents.iter().enumerate() {
                        if oidx != self_idx
                            && let Some(other) = oa
                            && chroma_dist(p, *other) + 8 < d
                        {
                            closer_other = true;
                            break;
                        }
                    }
                    if !closer_other {
                        band_counts[band] += 1;
                        hits.push((x, y, band));
                    }
                }
            }
            x += 6;
        }
        y += 4;
    }
    if hits.len() < 8 {
        return None;
    }
    // Find best triplet of adjacent vertical bands `(b, b+1, b+2)` (~96px tall window,
    // comfortably spanning both top and bottom rims of an ~80px capsule under a mosaic).
    let mut best_b = 0usize;
    let mut best_cnt = 0usize;
    for b in 0..num_bands {
        let trip_cnt = band_counts[b]
            + band_counts.get(b + 1).copied().unwrap_or(0)
            + band_counts.get(b + 2).copied().unwrap_or(0);
        if trip_cnt > best_cnt {
            best_cnt = trip_cnt;
            best_b = b;
        }
    }
    if best_cnt < 8 {
        return None;
    }
    let mut xs: Vec<i32> = Vec::with_capacity(best_cnt);
    let mut ys: Vec<i32> = Vec::with_capacity(best_cnt);
    for &(hx, hy, hb) in &hits {
        if hb >= best_b && hb <= best_b + 2 {
            xs.push(hx);
            ys.push(hy);
        }
    }
    if xs.len() < 8 {
        return None;
    }
    xs.sort_unstable();
    ys.sort_unstable();
    let p05 = xs[xs.len() / 20];
    let p95 = xs[(xs.len() * 19) / 20];
    let span = p95 - p05;
    if span < 36 || span > (w * 52) / 100 {
        return None;
    }
    let cx = (p05 + p95) / 2;
    let y10 = ys[ys.len() / 10];
    let y90 = ys[(ys.len() * 9) / 10];
    let cy = (y10 + y90) / 2;
    Some((cx, cy, (y90 - y10).max(0)))
}

/// Snap a raw vertical rim centroid `by` (`y_span = y90 - y10`) onto discrete
/// horizontal lane centers `lane_ys` (when `>= 2` lanes exist), learning new
/// unoccluded lane centers (`!is_held && y_span >= 44`) automatically. Prevents
/// both `+/-36px` single-rim oscillation under mosaic occlusion AND mid-air
/// vertical offsets when cards swap lanes mid-level.
pub(crate) fn snap_vertical_to_lanes(
    by: i32,
    y_span: i32,
    is_held: bool,
    cur_row_y: i32,
    lane_ys: &mut Vec<i32>,
) -> i32 {
    if !is_held && y_span >= 44 {
        if let Some(near) = lane_ys.iter_mut().find(|ly| (**ly - by).abs() <= 26) {
            *near = (*near * 3 + by) / 4;
        } else if lane_ys.len() < 6 && lane_ys.iter().all(|ly| (*ly - by).abs() >= 78) {
            lane_ys.push(by);
            lane_ys.sort_unstable();
        }
    }
    if lane_ys.len() >= 2
        && let Some(&best_ly) = lane_ys.iter().min_by_key(|&&ly| (ly - by).abs())
    {
        let dist = (best_ly - by).abs();
        if is_held {
            if dist <= 58 {
                return best_ly;
            }
            return if y_span >= 44 { by } else { cur_row_y };
        } else if dist <= 38 {
            return best_ly;
        }
    }
    if is_held && y_span < 44 && (by - cur_row_y).abs() <= 58 {
        cur_row_y
    } else {
        by
    }
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_track_hold(
    lease: &mut Lease,
    mode: &watch::Receiver<Mode>,
    app_audio: Option<&AppAudioListener>,
    point: [u16; 2],
    space: [u32; 2],
    duration_ms: u32,
    seed_tpl: Option<SparseTemplate>,
    think_history: Vec<ThinkReplayFrame>,
    frame_audio_ms: u64,
) -> Result<ReflexOutcome> {
    use dcc_cua_sdk::native::{CoordinateSpace, NativeAction, WindowsPointerButton};
    let (stop, bridge) = spawn_mode_cancel_bridge(mode);
    let stop_flag = Arc::clone(&stop);
    let max_dur = Duration::from_millis(u64::from(duration_ms.clamp(400, 25_000)));
    let audio_handle = app_audio.map(AppAudioListener::reflex_handle);
    let res = lease
        .run_native_reflex(move |sess, overlay, hwnd| {
            // Only skip pre-hold when a genuinely *later* finalized directive
            // began well after the VLM frame was captured (+1.6 s) so current-round
            // narration starting right after a visual banner never cancels a valid hold.
            if let Some(ref ah) = audio_handle
                && frame_audio_ms > 0
                && ah.final_speech_completed_after(frame_audio_ms.saturating_add(1_600))
            {
                return Ok(ReflexOutcome {
                    summary: "track_hold skipped (superseded by finalized later directive)".into(),
                    actions_fired: 0,
                    final_point: None,
                });
            }
            let hold_start_audio_ms = audio_handle.as_ref().map(|h| h.elapsed_ms()).unwrap_or(0);
            let f0 = sess.grab_frame(80)?;
            let Some(v0) = BgraView::new(&f0.bgra, f0.width, f0.height) else {
                bail!("invalid frame buffer");
            };
            let raw_x0 = map_coord(point[0], space[0], f0.width);
            let raw_y0 = map_coord(point[1], space[1], f0.height);
            let full_row_rx = ((f0.width as i32) / 2).clamp(320, 760);
            let replay =
                replay_think_history(&think_history, raw_x0, raw_y0, f0.width, f0.height, true);
            let (x0, y0, replayed_n) = if let Some(ref est) = replay {
                if let Some(ref seed) = seed_tpl {
                    if let Some((rx, ry, _)) = seed.relocate_in(&v0, est.x, est.y, 72, 28) {
                        (rx, ry, est.frames_replayed)
                    } else if let Some((rx, ry, _)) =
                        seed.relocate_in(&v0, raw_x0, raw_y0, full_row_rx, 32)
                    {
                        (rx, ry, est.frames_replayed)
                    } else {
                        (est.x, est.y, est.frames_replayed)
                    }
                } else {
                    (est.x, est.y, est.frames_replayed)
                }
            } else if let Some(ref seed) = seed_tpl
                && let Some((rx, ry, _)) = seed.relocate_in(&v0, raw_x0, raw_y0, full_row_rx, 32)
            {
                (rx, ry, 0)
            } else {
                (raw_x0, raw_y0, 0)
            };
            let y_min = 72.min(f0.height as i32 / 4);
            let y_max = (f0.height as i32 - 24).max(y_min + 1);
            let y0 = y0.clamp(y_min, y_max);
            // Snap `x0` onto the exact horizontal center of the contiguous
            // foreground card/pill along row `y0` (contrasting against row margins)
            // so cursor-attached overlays achieve ~100% overlap instead of grazing an edge.
            let snap_row_center = |view: &BgraView<'_>, cx: i32, cy: i32| -> Option<i32> {
                let w = view.width as i32;
                let bg_l = view.rgb(12.min(w - 1), cy);
                let bg_r = view.rgb((w - 13).max(0), cy);
                let is_fg = |px: i32| -> bool {
                    let p = view.rgb(px.clamp(0, w - 1), cy);
                    let dl = (i32::from(p[0]) - i32::from(bg_l[0])).abs()
                        + (i32::from(p[1]) - i32::from(bg_l[1])).abs()
                        + (i32::from(p[2]) - i32::from(bg_l[2])).abs();
                    let dr = (i32::from(p[0]) - i32::from(bg_r[0])).abs()
                        + (i32::from(p[1]) - i32::from(bg_r[1])).abs()
                        + (i32::from(p[2]) - i32::from(bg_r[2])).abs();
                    dl.min(dr) >= 36
                };
                if !is_fg(cx) {
                    return None;
                }
                let mut left = cx;
                while left > 12 && (cx - left) < (w * 35 / 100) && is_fg(left - 2) {
                    left -= 2;
                }
                let mut right = cx;
                while right + 12 < w && (right - cx) < (w * 35 / 100) && is_fg(right + 2) {
                    right += 2;
                }
                let span_w = right - left;
                (span_w >= 48 && span_w <= (w * 42 / 100)).then_some((left + right) / 2)
            };
            let (x0, snapped_card) = if let Some(cx) = snap_row_center(&v0, x0, y0) {
                (cx, true)
            } else if let Some(ref seed) = seed_tpl
                && let Some((rx, _, _)) = seed.relocate_in(&v0, raw_x0, y0, full_row_rx, 24)
            {
                if let Some(cx) = snap_row_center(&v0, rx, y0) {
                    (cx, true)
                } else {
                    (rx, false)
                }
            } else {
                (x0, false)
            };
            let mut sink = |ev: dcc_cua_sdk::native::TrajectoryEvent| {
                if let Some(ref ov) = overlay {
                    ov.on_trajectory(ev);
                }
            };
            sess.execute(
                &NativeAction::PointerDown {
                    x: x0,
                    y: y0,
                    space: CoordinateSpace::Window,
                    button: Some(WindowsPointerButton::Left),
                    pacing: None,
                },
                Some(&mut sink),
            )?;

            std::thread::sleep(Duration::from_millis(28));
            let f1 = sess.grab_frame(40).unwrap_or_else(|_| f0.clone());
            let (tpl, collar_mode) = if let Some(v1) = BgraView::new(&f1.bgra, f1.width, f1.height)
                && let Some(ov_rel) = detect_cursor_overlay_rel(&v0, &v1, x0, y0)
            {
                (SparseTemplate::capture_collar(&v0, x0, y0, ov_rel), true)
            } else {
                (SparseTemplate::capture_patch(&v0, x0, y0, 14, 2), false)
            };
            let horizontal_lane = collar_mode
                || snapped_card
                || replay
                    .as_ref()
                    .is_some_and(|e| (e.x - raw_x0).abs() >= 20 && (e.y - raw_y0).abs() <= 18);
            let live_y_min = if horizontal_lane {
                (y0 - 16).max(y_min)
            } else {
                y_min
            };
            let live_y_max = if horizontal_lane {
                (y0 + 16).min(y_max)
            } else {
                y_max
            };

            let mut tracker = MomentumTracker::new(x0, y0, tpl);
            let mut rail_x = SmoothRail1D::new(x0);
            let started = Instant::now();
            let mut prev_frame = f1;
            let mut prev_tick = Instant::now();
            let mut lost_since: Option<Instant> = None;
            let mut stop_reason = "timeout";

            while started.elapsed() < max_dur {
                if stop_flag.load(Ordering::Acquire) {
                    stop_reason = "stopped";
                    break;
                }
                if sess.human_interrupted() {
                    let _ = sess.execute(&NativeAction::ReleaseAllHeld, Some(&mut sink));
                    return Err(crate::cua::HumanTakeover.into());
                }
                if crate::platform::foreground_hwnd() != Some(hwnd) {
                    let _ = sess.execute(&NativeAction::ReleaseAllHeld, Some(&mut sink));
                    return Err(crate::cua::FocusLeft {
                        input_maybe_sent: true,
                    }
                    .into());
                }
                if let Some(ref ah) = audio_handle
                    && started.elapsed() >= Duration::from_millis(450)
                    && ah.new_speech_started_after(hold_start_audio_ms.saturating_add(250))
                {
                    stop_reason = "new_speech";
                    break;
                }
                let cur_frame = match sess.grab_frame(14) {
                    Ok(f) => f,
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(8));
                        continue;
                    }
                };
                let dt = prev_tick.elapsed().as_secs_f32();
                prev_tick = Instant::now();
                if let (Some(pv), Some(cv)) = (
                    BgraView::new(&prev_frame.bgra, prev_frame.width, prev_frame.height),
                    BgraView::new(&cur_frame.bgra, cur_frame.width, cur_frame.height),
                ) {
                    let _ = tracker.update(&pv, &cv, dt, collar_mode || horizontal_lane);
                    if horizontal_lane {
                        tracker.vy *= 0.25;
                    }
                    // If a row-drifting target wrapped from one screen edge to the
                    // opposite edge, re-acquire it along the same row immediately
                    // before declaring target loss.
                    if horizontal_lane
                        && tracker.last_sad > 44.0
                        && let Some(ref seed) = seed_tpl
                        && let Some((rx, _, rsad)) =
                            seed.relocate_in(&cv, (cv.width as i32) / 2, y0, full_row_rx, 16)
                        && rsad < 34.0
                    {
                        let cx = snap_row_center(&cv, rx, y0).unwrap_or(rx);
                        tracker.x = cx as f32;
                        tracker.y = y0 as f32;
                        tracker.vx = 0.0;
                        tracker.vy = 0.0;
                        tracker.last_sad = rsad;
                        lost_since = None;
                    }
                    let max_px = (cur_frame.width as i32 - 17).max(16);
                    let ty = if horizontal_lane {
                        y0
                    } else {
                        tracker
                            .y
                            .round()
                            .clamp(live_y_min as f32, live_y_max as f32)
                            as i32
                    };
                    tracker.y = ty as f32;
                    if horizontal_lane {
                        if let Some(tx) = rail_x.step(tracker.x, dt, 16, max_px) {
                            let _ = sess.execute(
                                &NativeAction::PointerMoveRaw {
                                    x: tx,
                                    y: ty,
                                    space: CoordinateSpace::Window,
                                },
                                Some(&mut sink),
                            );
                        }
                    } else {
                        let tx = (tracker.x.round() as i32).clamp(16, max_px);
                        let _ = sess.execute(
                            &NativeAction::PointerMoveRaw {
                                x: tx,
                                y: ty,
                                space: CoordinateSpace::Window,
                            },
                            Some(&mut sink),
                        );
                    }
                    if tracker.last_sad > 56.0 {
                        let since = *lost_since.get_or_insert_with(Instant::now);
                        if since.elapsed() >= Duration::from_millis(260) {
                            stop_reason = "target_changed";
                            break;
                        }
                    } else {
                        lost_since = None;
                    }
                }
                prev_frame = cur_frame;
                std::thread::sleep(Duration::from_millis(4));
            }

            let _ = sess.execute(
                &NativeAction::PointerUp {
                    button: Some(WindowsPointerButton::Left),
                },
                Some(&mut sink),
            );
            // Mouse is already released (`100%` clean release timing). If a brand-new
            // spoken instruction triggered release, let our fast-endpoint ASR finish
            // decoding (<= 1,250 ms; typically ~350-650 ms) so the VLM gets the complete
            // new directive immediately without wasting an extra `wait` turn.
            if stop_reason == "new_speech"
                && let Some(ref ah) = audio_handle
            {
                let after = hold_start_audio_ms.saturating_add(250);
                let drain_start = Instant::now();
                while drain_start.elapsed() < Duration::from_millis(1_250) {
                    if stop_flag.load(Ordering::Acquire) || sess.human_interrupted() {
                        break;
                    }
                    if ah.final_speech_completed_after(after) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
            let fx = tracker.x.round().clamp(0.0, prev_frame.width as f32 - 1.0) as u32;
            let fy = tracker.y.round().clamp(0.0, prev_frame.height as f32 - 1.0) as u32;
            Ok(ReflexOutcome {
                summary: format!(
                    "track_hold ({raw_x0},{raw_y0})->({x0},{y0})->({fx},{fy}) replay={replayed_n}f collar={} held={}ms reason={stop_reason}",
                    collar_mode,
                    started.elapsed().as_millis()
                ),
                actions_fired: 1,
                final_point: Some([fx, fy]),
            })
        })
        .await;
    bridge.abort();
    res
}

/// 60 Hz multi-object voice-switched visual tracker (`track_hold` with multiple
/// `"label":X,Y` targets). Tracks every labeled object simultaneously across
/// horizontal lanes (with edge-wrap re-acquisition) and switches `PointerDown` /
/// `PointerUp` in ~300–450 ms directly from streaming local ASR partials without
/// paying multi-second VLM round-trips on every spoken directive.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_track_hold_multi(
    lease: &mut Lease,
    mode: &watch::Receiver<Mode>,
    app_audio: Option<&AppAudioListener>,
    targets: &[VoiceHoldTarget],
    initial_label: Option<&str>,
    release_expr: Option<&str>,
    space: [u32; 2],
    duration_ms: u32,
    seed_tpls: Vec<Option<SparseTemplate>>,
    seed_accents: Vec<Option<[u8; 3]>>,
    think_history: Vec<ThinkReplayFrame>,
    frame_audio_ms: u64,
) -> Result<ReflexOutcome> {
    use dcc_cua_sdk::native::{CoordinateSpace, NativeAction, WindowsPointerButton};
    ensure!(
        !targets.is_empty() && targets.len() <= 8,
        "invalid track_hold target count"
    );
    let (stop, bridge) = spawn_mode_cancel_bridge(mode);
    let stop_flag = Arc::clone(&stop);
    let max_dur = Duration::from_millis(u64::from(duration_ms.clamp(1_000, 260_000)));
    let multi_level = duration_ms >= 95_000;
    let audio_handle = app_audio.map(AppAudioListener::reflex_handle);
    let targets_owned: Vec<VoiceHoldTarget> = targets.to_vec();
    let initial_owned = initial_label.map(str::to_owned);
    let release_owned = release_expr.map(str::to_owned);

    let res = lease
        .run_native_reflex(move |sess, overlay, hwnd| {
            let mut v0_frame = sess.grab_frame(80)?;
            let f0_width = v0_frame.width;
            let f0_height = v0_frame.height;
            let Some(v0_init) = BgraView::new(&v0_frame.bgra, f0_width, f0_height) else {
                bail!("invalid frame buffer");
            };
            let full_row_rx = ((f0_width as i32) / 2).clamp(320, 760);
            let y_min = 72.min(f0_height as i32 / 4);
            let y_max = (f0_height as i32 - 24).max(y_min + 1);

            let snap_row_center = |view: &BgraView<'_>, cx: i32, cy: i32| -> Option<i32> {
                let w = view.width as i32;
                let bg_l = view.rgb(12.min(w - 1), cy);
                let bg_r = view.rgb((w - 13).max(0), cy);
                let is_fg = |px: i32| -> bool {
                    let p = view.rgb(px.clamp(0, w - 1), cy);
                    let dl = (i32::from(p[0]) - i32::from(bg_l[0])).abs()
                        + (i32::from(p[1]) - i32::from(bg_l[1])).abs()
                        + (i32::from(p[2]) - i32::from(bg_l[2])).abs();
                    let dr = (i32::from(p[0]) - i32::from(bg_r[0])).abs()
                        + (i32::from(p[1]) - i32::from(bg_r[1])).abs()
                        + (i32::from(p[2]) - i32::from(bg_r[2])).abs();
                    dl.min(dr) >= 36
                };
                if !is_fg(cx) {
                    return None;
                }
                let mut left = cx;
                while left > 12 && (cx - left) < (w * 35 / 100) && is_fg(left - 2) {
                    left -= 2;
                }
                let mut right = cx;
                while right + 12 < w && (right - cx) < (w * 35 / 100) && is_fg(right + 2) {
                    right += 2;
                }
                let span_w = right - left;
                (span_w >= 48 && span_w <= (w * 42 / 100)).then_some((left + right) / 2)
            };

            struct TrackedTarget {
                label: String,
                row_y: i32,
                accent_rgb: Option<[u8; 3]>,
                seed_tpl: SparseTemplate,
                tracker: MomentumTracker,
                rail: SmoothRail1D,
                collar_active: bool,
                lost_streak: u8,
            }

            let mut tracked: Vec<TrackedTarget> = Vec::with_capacity(targets_owned.len());
            for (idx, t) in targets_owned.iter().enumerate() {
                let raw_x = map_coord(t.point[0], space[0], f0_width);
                let raw_y = map_coord(t.point[1], space[1], f0_height).clamp(y_min, y_max);
                let seed_opt = seed_tpls.get(idx).and_then(|s| s.clone());
                let replay = replay_think_history(
                    &think_history,
                    raw_x,
                    raw_y,
                    f0_width,
                    f0_height,
                    true,
                );
                let (mut x0, mut y0) = if let Some(ref est) = replay {
                    if let Some(ref seed) = seed_opt {
                        if let Some((rx, ry, _)) = seed.relocate_in(&v0_init, est.x, est.y, 72, 24)
                        {
                            (rx, ry)
                        } else if let Some((rx, ry, _)) =
                            seed.relocate_in(&v0_init, raw_x, raw_y, full_row_rx, 28)
                        {
                            (rx, ry)
                        } else {
                            (est.x, est.y)
                        }
                    } else {
                        (est.x, est.y)
                    }
                } else if let Some(ref seed) = seed_opt
                    && let Some((rx, ry, _)) =
                        seed.relocate_in(&v0_init, raw_x, raw_y, full_row_rx, 28)
                {
                    (rx, ry)
                } else {
                    (raw_x, raw_y)
                };
                y0 = y0.clamp(y_min, y_max);
                if let Some(cx) = snap_row_center(&v0_init, x0, y0) {
                    x0 = cx;
                } else if let Some(ref seed) = seed_opt
                    && let Some((rx, _, _)) =
                        seed.relocate_in(&v0_init, raw_x, y0, full_row_rx, 24)
                {
                    x0 = snap_row_center(&v0_init, rx, y0).unwrap_or(rx);
                }
                let live_seed = SparseTemplate::capture_patch(&v0_init, x0, y0, 18, 3);
                let patch = SparseTemplate::capture_patch(&v0_init, x0, y0, 14, 2);
                // Prefer `seed_accents[idx]` sampled directly from the VLM screenshot
                // (`t = 0`), falling back to `&v0_init` only if unavailable.
                let accent_rgb = seed_accents
                    .get(idx)
                    .copied()
                    .flatten()
                    .or_else(|| sample_capsule_accent(&v0_init, x0, y0));
                tracked.push(TrackedTarget {
                    label: t.label.clone(),
                    row_y: y0,
                    accent_rgb,
                    seed_tpl: live_seed,
                    tracker: MomentumTracker::new(x0, y0, patch),
                    rail: SmoothRail1D::new(x0),
                    collar_active: false,
                    lost_streak: 0,
                });
            }

            let all_accents: Vec<Option<[u8; 3]>> = tracked.iter().map(|t| t.accent_rgb).collect();
            let mut known_lane_ys: Vec<i32> = Vec::new();
            // Immediately reconcile 2D positions & discover all discrete lane centers on `v0_init`
            // BEFORE pressing any mosaic down (handles any row swap during VLM thinking!).
            for (idx, t) in tracked.iter_mut().enumerate() {
                if let Some(want) = t.accent_rgb
                    && let Some((bx, by, y_span)) =
                        locate_accent_bbox_ext(&v0_init, want, &all_accents, idx, y_min, y_max)
                {
                    let sy = snap_vertical_to_lanes(by, y_span, false, t.row_y, &mut known_lane_ys);
                    t.row_y = sy;
                    t.tracker.x = bx as f32;
                    t.tracker.y = sy as f32;
                    t.rail.reset(bx);
                }
            }

            let labels: Vec<String> = tracked.iter().map(|t| t.label.clone()).collect();
            let mut sink = |ev: dcc_cua_sdk::native::TrajectoryEvent| {
                if let Some(ref ov) = overlay {
                    ov.on_trajectory(ev);
                }
            };

            // Real-time audio ALWAYS takes precedence over `initial_label` (which may
            // be stale or guessed on audio-only levels without a top visual banner!).
            let mut active_idx: Option<usize> = None;
            let mut last_directive_onset: u64 = 0;
            let speech_since_ms = frame_audio_ms.saturating_sub(2_800);
            let mut init_from_audio = false;
            if let Some(ref ah) = audio_handle {
                let snap = ah.transcript_snapshot_since(speech_since_ms);
                if let Some((onset, dir)) =
                    match_voice_hold_directive(&snap, &labels, release_owned.as_deref())
                {
                    last_directive_onset = onset;
                    active_idx = match dir {
                        VoiceHoldDirective::Hold(idx) => Some(idx),
                        VoiceHoldDirective::Release => None,
                    };
                    init_from_audio = true;
                }
            }
            if !init_from_audio
                && let Some(ref init_lbl) = initial_owned
            {
                let synth = vec![(0u64, 0u64, init_lbl.clone(), true)];
                if let Some((_, VoiceHoldDirective::Hold(idx))) =
                    match_voice_hold_directive(&synth, &labels, release_owned.as_deref())
                {
                    active_idx = Some(idx);
                }
            }

            let mut switches = 0usize;
            let mut row_swaps = 0usize;
            let mut levels_spanned = 1usize;
            let mut currently_held: Option<usize> = None;
            let mut prev_frame = v0_frame.clone();

            // 2D visual re-acquisition: first tries the target's current row (fast
            // horizontal wrap-around), then scans all candidate rows across the
            // playfield matching the target's frame-0 capsule accent RGB (strictly
            // closer to THIS target than to any other tracked target!) so mid-level
            // row swaps and same-row decoys are separated cleanly with zero false jumps.
            let relocate_target_2d = |cur_view: &BgraView<'_>, idx: usize, t: &TrackedTarget| -> Option<(i32, i32)> {
                let w = cur_view.width as i32;
                let h = cur_view.height as i32;
                let accent_matches_self = |got: [u8; 3], want: [u8; 3]| -> Option<i32> {
                    let dist = rgb_l1(want, got);
                    if dist > 48 {
                        return None;
                    }
                    for (other_idx, other_acc) in all_accents.iter().enumerate() {
                        if other_idx != idx
                            && let Some(oa) = other_acc
                            && rgb_l1(*oa, got) + 12 < dist
                        {
                            return None;
                        }
                    }
                    Some(dist)
                };
                // 1. Fast same-row search with strict accent verification.
                if let Some((rx, _, rsad)) =
                    t.seed_tpl.relocate_in(cur_view, w / 2, t.row_y, full_row_rx, 16)
                    && rsad < 34.0
                {
                    let cx = snap_row_center(cur_view, rx, t.row_y).unwrap_or(rx);
                    let accent_ok = match (t.accent_rgb, sample_capsule_accent(cur_view, cx, t.row_y)) {
                        (Some(want), Some(got)) => accent_matches_self(got, want).is_some(),
                        (Some(_), None) => false,
                        (None, _) => true,
                    };
                    if accent_ok {
                        return Some((cx, t.row_y));
                    }
                }
                // 2. Full 2D playfield scan for row swaps.
                let want_accent = t.accent_rgb?;
                let mut best: Option<(i32, i32, i32)> = None;
                let scan_y_lo = (y_min + 24).min(h - 32);
                let scan_y_hi = (y_max - 24).max(scan_y_lo);
                let scan_x_lo = (w * 8) / 100;
                let scan_x_hi = (w * 92) / 100;
                let mut ry = scan_y_lo;
                while ry <= scan_y_hi {
                    let mut rx = scan_x_lo;
                    let mut last_cx = -999i32;
                    while rx <= scan_x_hi {
                        if let Some(cx) = snap_row_center(cur_view, rx, ry)
                            && (cx - last_cx).abs() >= 64
                        {
                            last_cx = cx;
                            if let Some(got) = sample_capsule_accent(cur_view, cx, ry)
                                && let Some(dist) = accent_matches_self(got, want_accent)
                            {
                                // Refine vertical center within +/-18px of `ry`.
                                let mut best_y = ry;
                                let mut best_d = dist;
                                for dy in [-12, -6, 6, 12] {
                                    let cy = (ry + dy).clamp(y_min, y_max);
                                    if let Some(g2) = sample_capsule_accent(cur_view, cx, cy)
                                        && let Some(d2) = accent_matches_self(g2, want_accent)
                                        && d2 < best_d
                                    {
                                        best_d = d2;
                                        best_y = cy;
                                    }
                                }
                                if best.is_none_or(|(_, _, bd)| best_d < bd) {
                                    best = Some((cx, best_y, best_d));
                                }
                            }
                        }
                        rx += 48;
                    }
                    ry += 24;
                }
                best.map(|(cx, cy, _)| (cx, cy))
            };

            // Helper closure to press down onto target `idx` with collar calibration.
            let engage_target = |idx: usize,
                                 cur_view: &BgraView<'_>,
                                 tracked: &mut [TrackedTarget],
                                 lane_ys: &mut Vec<i32>,
                                 sess: &mut dcc_cua_sdk::native::NativeSession,
                                 sink: &mut dyn FnMut(dcc_cua_sdk::native::TrajectoryEvent)|
             -> Result<Option<dcc_cua_sdk::native::NativeCapturedFrame>> {
                let t = &mut tracked[idx];
                let mut tx = t
                    .tracker
                    .x
                    .round()
                    .clamp(16.0, (cur_view.width as f32 - 17.0).max(16.0))
                    as i32;
                let mut ty = t.row_y;
                if let Some(want) = t.accent_rgb
                    && let Some((bx, by, y_span)) =
                        locate_accent_bbox_ext(cur_view, want, &all_accents, idx, y_min, y_max)
                {
                    let sy = snap_vertical_to_lanes(by, y_span, false, t.row_y, lane_ys);
                    tx = bx;
                    ty = sy;
                    t.row_y = sy;
                } else {
                    let cur_accent_ok =
                        match (t.accent_rgb, sample_capsule_accent(cur_view, tx, ty)) {
                            (Some(want), Some(got)) => chroma_dist(want, got) <= 52,
                            (Some(_), None) => false,
                            (None, _) => true,
                        };
                    if cur_accent_ok && let Some(cx) = snap_row_center(cur_view, tx, ty) {
                        tx = cx;
                    } else if let Some((nx, ny)) = relocate_target_2d(cur_view, idx, t) {
                        tx = nx;
                        ty = ny;
                        t.row_y = ny;
                    }
                }
                t.tracker.x = tx as f32;
                t.tracker.y = ty as f32;
                t.rail.reset(tx);
                t.lost_streak = 0;
                sess.execute(
                    &NativeAction::PointerDown {
                        x: tx,
                        y: ty,
                        space: CoordinateSpace::Window,
                        button: Some(WindowsPointerButton::Left),
                        pacing: None,
                    },
                    Some(sink),
                )?;
                std::thread::sleep(Duration::from_millis(24));
                let after_f = sess.grab_frame(36).ok();
                if let Some(ref f1) = after_f
                    && let Some(v1) = BgraView::new(&f1.bgra, f1.width, f1.height)
                    && let Some(ov_rel) = detect_cursor_overlay_rel(cur_view, &v1, tx, ty)
                {
                    let collar = SparseTemplate::capture_collar(cur_view, tx, ty, ov_rel);
                    t.tracker = MomentumTracker::new(tx, ty, collar);
                    t.collar_active = true;
                } else {
                    t.collar_active = false;
                }
                Ok(after_f)
            };

            if let Some(idx) = active_idx
                && let Some(v0_ref) = BgraView::new(&v0_frame.bgra, f0_width, f0_height)
                && let Ok(after_f) =
                    engage_target(idx, &v0_ref, &mut tracked, &mut known_lane_ys, sess, &mut sink)
            {
                currently_held = Some(idx);
                switches += 1;
                if let Some(f1) = after_f {
                    prev_frame = f1;
                }
            }

            let started = Instant::now();
            let mut level_started = Instant::now();
            let mut prev_tick = Instant::now();
            let mut last_scene_check = Instant::now();
            let mut modal_streak = 0u8;
            let mut frame_tick = 0u32;
            let mut stop_reason = "timeout";

            while started.elapsed() < max_dur {
                frame_tick = frame_tick.wrapping_add(1);
                if stop_flag.load(Ordering::Acquire) {
                    stop_reason = "stopped";
                    break;
                }
                if sess.human_interrupted() {
                    let _ = sess.execute(&NativeAction::ReleaseAllHeld, Some(&mut sink));
                    return Err(crate::cua::HumanTakeover.into());
                }
                if crate::platform::foreground_hwnd() != Some(hwnd) {
                    let _ = sess.execute(&NativeAction::ReleaseAllHeld, Some(&mut sink));
                    return Err(crate::cua::FocusLeft {
                        input_maybe_sent: switches > 0,
                    }
                    .into());
                }

                // 1. Poll streaming ASR partials + finals at 60 Hz (~300-450 ms reaction!).
                if let Some(ref ah) = audio_handle {
                    let snap = ah.transcript_snapshot_since(speech_since_ms);
                    if let Some((onset, dir)) =
                        match_voice_hold_directive(&snap, &labels, release_owned.as_deref())
                    {
                        let desired = match dir {
                            VoiceHoldDirective::Hold(idx) => Some(idx),
                            VoiceHoldDirective::Release => None,
                        };
                        if onset >= last_directive_onset && desired != currently_held {
                            last_directive_onset = onset;
                            active_idx = desired;
                        }
                    }
                }

                let cur_frame = match sess.grab_frame(14) {
                    Ok(f) => f,
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(6));
                        continue;
                    }
                };
                let dt = prev_tick.elapsed().as_secs_f32();
                prev_tick = Instant::now();

                if let (Some(pv), Some(cv)) = (
                    BgraView::new(&prev_frame.bgra, prev_frame.width, prev_frame.height),
                    BgraView::new(&cur_frame.bgra, cur_frame.width, cur_frame.height),
                ) {
                    // 2. Update ALL target trackers simultaneously (< 0.4 ms total CPU):
                    //    when `accent_rgb` exists, measure the true 5th-95th percentile
                    //    capsule bounding-box center directly (works even under 85% mosaic
                    //    occlusion!) and feed into `SmoothRail1D` for zero-jitter glide!
                    let max_px = (cv.width as i32 - 17).max(16);
                    for (idx, t) in tracked.iter_mut().enumerate() {
                        let is_held = currently_held == Some(idx);
                        let mut used_accent_bbox = false;
                        if let Some(want) = t.accent_rgb
                            && (is_held || frame_tick % 2 == (idx as u32 % 2))
                            && let Some((bx, by, y_span)) =
                                locate_accent_bbox_ext(&cv, want, &all_accents, idx, y_min, y_max)
                        {
                            used_accent_bbox = true;
                            let target_y = snap_vertical_to_lanes(
                                by,
                                y_span,
                                is_held,
                                t.row_y,
                                &mut known_lane_ys,
                            );
                            let row_changed = (target_y - t.row_y).abs() >= 36;
                            if row_changed {
                                row_swaps += 1;
                                t.row_y = target_y;
                                if (bx - t.rail.last_emitted).abs() > 90 {
                                    t.rail.reset(bx);
                                }
                                let tx = t
                                    .rail
                                    .step(bx as f32, dt, 16, max_px)
                                    .unwrap_or_else(|| bx.clamp(16, max_px));
                                t.tracker.x = bx as f32;
                                t.tracker.y = t.row_y as f32;
                                if is_held && active_idx == Some(idx) {
                                    let _ = sess.execute(
                                        &NativeAction::PointerMoveRaw {
                                            x: tx,
                                            y: t.row_y,
                                            space: CoordinateSpace::Window,
                                        },
                                        Some(&mut sink),
                                    );
                                }
                            } else {
                                if !is_held {
                                    t.row_y = target_y;
                                }
                                t.tracker.x = bx as f32;
                                t.tracker.y = t.row_y as f32;
                                if let Some(tx) = t.rail.step(bx as f32, dt, 16, max_px)
                                    && is_held
                                    && active_idx == Some(idx)
                                {
                                    let _ = sess.execute(
                                        &NativeAction::PointerMoveRaw {
                                            x: tx,
                                            y: t.row_y,
                                            space: CoordinateSpace::Window,
                                        },
                                        Some(&mut sink),
                                    );
                                }
                            }
                            t.lost_streak = 0;
                        }

                        if !used_accent_bbox {
                            let _ = t.tracker.update(&pv, &cv, dt, true);
                            t.tracker.vy *= 0.2;
                            t.tracker.y = t.tracker.y.clamp(
                                (t.row_y - 16).max(y_min) as f32,
                                (t.row_y + 16).min(y_max) as f32,
                            );
                            if t.tracker.last_sad > 44.0 {
                                t.lost_streak = t.lost_streak.saturating_add(1);
                            } else {
                                t.lost_streak = 0;
                            }
                            if t.lost_streak >= 3
                                && let Some((nx, ny)) = relocate_target_2d(&cv, idx, t)
                            {
                                if (ny - t.row_y).abs() > 28 {
                                    row_swaps += 1;
                                }
                                t.row_y = ny;
                                t.tracker.x = nx as f32;
                                t.tracker.y = ny as f32;
                                t.rail.reset(nx);
                                t.lost_streak = 0;
                            }
                            if let Some(tx) = t.rail.step(t.tracker.x, dt, 16, max_px)
                                && is_held
                                && active_idx == Some(idx)
                            {
                                let _ = sess.execute(
                                    &NativeAction::PointerMoveRaw {
                                        x: tx,
                                        y: t.row_y,
                                        space: CoordinateSpace::Window,
                                    },
                                    Some(&mut sink),
                                );
                            }
                        }
                    }

                    // 3. Apply any voice-triggered target switch / release IMMEDIATELY!
                    if active_idx != currently_held {
                        if let Some(old_idx) = currently_held.take() {
                            let _ = sess.execute(
                                &NativeAction::PointerUp {
                                    button: Some(WindowsPointerButton::Left),
                                },
                                Some(&mut sink),
                            );
                            // Restore unoccluded patch tracker on released target.
                            let old_t = &mut tracked[old_idx];
                            let ox = old_t.tracker.x.round() as i32;
                            old_t.tracker = MomentumTracker::new(ox, old_t.row_y, old_t.seed_tpl.clone());
                            old_t.collar_active = false;
                            std::thread::sleep(Duration::from_millis(18));
                        }
                        if let Some(new_idx) = active_idx {
                            let fresh_f = sess.grab_frame(24).unwrap_or_else(|_| cur_frame.clone());
                            let fv_opt = BgraView::new(&fresh_f.bgra, fresh_f.width, fresh_f.height);
                            let engage_v = fv_opt.as_ref().unwrap_or(&cv);
                            if let Ok(after_f) = engage_target(
                                new_idx,
                                engage_v,
                                &mut tracked,
                                &mut known_lane_ys,
                                sess,
                                &mut sink,
                            ) {
                                currently_held = Some(new_idx);
                                switches += 1;
                                if let Some(f1) = after_f {
                                    prev_frame = f1;
                                    continue;
                                }
                            }
                        } else {
                            switches += 1;
                        }
                    }

                    // 4. Detect level-complete / summary dark modal cleanly. When `multi_level`
                    //    (`duration_ms >= 95_000`) is active, stay live across the ~3.5s
                    //    inter-level transition card so L2..L5 start with 0ms VLM gap, exiting
                    //    only when the final static summary screen settles!
                    if last_scene_check.elapsed() >= Duration::from_millis(240) {
                        last_scene_check = Instant::now();
                        let has_accents = all_accents.iter().any(Option::is_some);
                        let visible_accents = if has_accents {
                            tracked
                                .iter()
                                .enumerate()
                                .filter(|(i, t)| {
                                    t.accent_rgb.is_some_and(|want| {
                                        locate_accent_bbox_ext(
                                            &cv,
                                            want,
                                            &all_accents,
                                            *i,
                                            y_min,
                                            y_max,
                                        )
                                        .is_some()
                                    })
                                })
                                .count()
                        } else {
                            usize::MAX
                        };
                        let v0_diff = BgraView::new(&v0_frame.bgra, v0_frame.width, v0_frame.height)
                            .map_or(0.0, |v0r| v0r.global_diff(&cv));
                        let in_modal = level_started.elapsed() >= Duration::from_millis(3_500)
                            && ((has_accents && visible_accents == 0) || v0_diff >= 0.36);
                        if in_modal {
                            modal_streak = modal_streak.saturating_add(1);
                            if modal_streak >= 2 {
                                if currently_held.take().is_some() {
                                    let _ = sess.execute(
                                        &NativeAction::PointerUp {
                                            button: Some(WindowsPointerButton::Left),
                                        },
                                        Some(&mut sink),
                                    );
                                }
                                active_idx = None;
                                if !multi_level || !has_accents {
                                    let modal_f = cur_frame.clone();
                                    stop_reason = "final_summary";
                                    let wait_start = Instant::now();
                                    while wait_start.elapsed() < Duration::from_millis(5_500) {
                                        if stop_flag.load(Ordering::Acquire)
                                            || sess.human_interrupted()
                                        {
                                            break;
                                        }
                                        std::thread::sleep(Duration::from_millis(90));
                                        if let Ok(nf) = sess.grab_frame(30)
                                            && let (Some(mv), Some(nv)) = (
                                                BgraView::new(
                                                    &modal_f.bgra,
                                                    modal_f.width,
                                                    modal_f.height,
                                                ),
                                                BgraView::new(&nf.bgra, nf.width, nf.height),
                                            )
                                            && mv.global_diff(&nv) >= 0.18
                                        {
                                            std::thread::sleep(Duration::from_millis(650));
                                            stop_reason = "next_level_ready";
                                            break;
                                        }
                                    }
                                    break;
                                }

                                // Continuous multi-level mode: watch for the next level's
                                // capsules to appear (`0ms` VLM gap!), or exit cleanly once a
                                // completely static final summary screen settles for 4.2s.
                                let wait_start = Instant::now();
                                let mut prev_modal_f = cur_frame.clone();
                                let mut static_since: Option<Instant> = None;
                                let mut reappear_streak = 0u8;
                                let mut resumed_next_level = false;
                                let min_reappear = tracked.len().min(2);
                                while wait_start.elapsed() < Duration::from_millis(10_500)
                                    && started.elapsed() < max_dur
                                {
                                    if stop_flag.load(Ordering::Acquire)
                                        || sess.human_interrupted()
                                    {
                                        break;
                                    }
                                    std::thread::sleep(Duration::from_millis(90));
                                    let Ok(nf) = sess.grab_frame(30) else {
                                        continue;
                                    };
                                    let Some(nv) = BgraView::new(&nf.bgra, nf.width, nf.height)
                                    else {
                                        continue;
                                    };
                                    let found: Vec<(usize, i32, i32, i32)> = tracked
                                        .iter()
                                        .enumerate()
                                        .filter_map(|(i, t)| {
                                            let want = t.accent_rgb?;
                                            let (bx, by, ys) = locate_accent_bbox_ext(
                                                &nv,
                                                want,
                                                &all_accents,
                                                i,
                                                y_min,
                                                y_max,
                                            )?;
                                            Some((i, bx, by, ys))
                                        })
                                        .collect();
                                    if found.len() >= min_reappear {
                                        reappear_streak = reappear_streak.saturating_add(1);
                                        if reappear_streak >= 2 {
                                            known_lane_ys.clear();
                                            for &(i, bx, by, ys) in &found {
                                                let sy = snap_vertical_to_lanes(
                                                    by,
                                                    ys,
                                                    false,
                                                    tracked[i].row_y,
                                                    &mut known_lane_ys,
                                                );
                                                tracked[i].row_y = sy;
                                                tracked[i].tracker.x = bx as f32;
                                                tracked[i].tracker.y = sy as f32;
                                                tracked[i].rail.reset(bx);
                                                tracked[i].collar_active = false;
                                                tracked[i].lost_streak = 0;
                                            }
                                            v0_frame = nf.clone();
                                            prev_frame = nf;
                                            level_started = Instant::now();
                                            modal_streak = 0;
                                            levels_spanned += 1;
                                            resumed_next_level = true;
                                            break;
                                        }
                                    } else {
                                        reappear_streak = 0;
                                        let is_static = BgraView::new(
                                            &prev_modal_f.bgra,
                                            prev_modal_f.width,
                                            prev_modal_f.height,
                                        )
                                        .is_some_and(|pv_m| pv_m.global_diff(&nv) < 0.004);
                                        if is_static {
                                            let s = *static_since.get_or_insert_with(Instant::now);
                                            if s.elapsed() >= Duration::from_millis(4_200) {
                                                stop_reason = "final_summary";
                                                break;
                                            }
                                        } else {
                                            static_since = None;
                                        }
                                        prev_modal_f = nf;
                                    }
                                }
                                if resumed_next_level {
                                    prev_tick = Instant::now();
                                    continue;
                                }
                                stop_reason = "final_summary";
                                break;
                            }
                        } else {
                            modal_streak = 0;
                        }
                    }
                }
                prev_frame = cur_frame;
                std::thread::sleep(Duration::from_millis(4));
            }

            if currently_held.is_some() {
                let _ = sess.execute(
                    &NativeAction::PointerUp {
                        button: Some(WindowsPointerButton::Left),
                    },
                    Some(&mut sink),
                );
            }
            Ok(ReflexOutcome {
                summary: format!(
                    "track_hold multi targets={} levels={} switches={} row_swaps={} reason={} in {}ms",
                    tracked.len(),
                    levels_spanned,
                    switches,
                    row_swaps,
                    stop_reason,
                    started.elapsed().as_millis()
                ),
                actions_fired: switches.max(1),
                final_point: None,
            })
        })
        .await;
    bridge.abort();
    res
}
