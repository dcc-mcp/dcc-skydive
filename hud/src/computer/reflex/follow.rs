//! 60-120 Hz object reveal detector, table-row estimator, and `track_follow` controller.

#[allow(unused_imports)]
use super::*;

/// Detect a single localized foreground reveal/lift event against a settled
/// resting board `rest` (excluding top HUD chrome and bottom footer) by
/// clustering changed pixels into horizontal columns. Returns
/// `Some((x_centroid, cluster_hits, outside_hits))` when one compact column
/// accounts for >= 62% of total board motion.
pub(crate) fn detect_single_object_reveal(
    rest: &BgraView<'_>,
    cur: &BgraView<'_>,
) -> Option<(i32, usize, usize)> {
    if rest.width != cur.width || rest.height != cur.height || rest.width < 120 || rest.height < 120
    {
        return None;
    }
    let w = rest.width as i32;
    let h = rest.height as i32;
    let x_min = (w * 6) / 100;
    let x_max = (w * 94) / 100;
    let y_min = (h * 24) / 100;
    let y_max = (h * 84) / 100;
    let bin_w = 16i32;
    let n_bins = ((w + bin_w - 1) / bin_w).max(1) as usize;
    let mut bins = vec![0usize; n_bins];
    let mut total_hits = 0usize;

    let mut y = y_min;
    while y <= y_max {
        let mut x = x_min;
        while x <= x_max {
            let a = rest.rgb(x, y);
            let b = cur.rgb(x, y);
            // Ignore pure achromatic bright white HUD/countdown/level-banner text
            // overlays (e.g. "3, 2, 1" or "第 4 关" drawn across resting objects)
            // so `detect_single_object_reveal` only locks onto real physical object
            // lifts/flashes with chromatic surface/background change.
            let b_max = b[0].max(b[1]).max(b[2]);
            let b_min = b[0].min(b[1]).min(b[2]);
            let is_white_banner = b_min >= 182 && b_max.saturating_sub(b_min) < 32;
            let a_max = a[0].max(a[1]).max(a[2]);
            let a_min = a[0].min(a[1]).min(a[2]);
            let was_white_banner = a_min >= 182 && a_max.saturating_sub(a_min) < 32;
            let d = (i32::from(a[0]) - i32::from(b[0])).abs()
                + (i32::from(a[1]) - i32::from(b[1])).abs()
                + (i32::from(a[2]) - i32::from(b[2])).abs();
            if d >= 48 && !is_white_banner && !was_white_banner {
                let bi = ((x / bin_w) as usize).min(n_bins - 1);
                bins[bi] += 1;
                total_hits += 1;
            }
            x += 4;
        }
        y += 4;
    }
    if total_hits < 32 {
        return None;
    }
    let peak_bin = bins
        .iter()
        .enumerate()
        .max_by_key(|&(_, &c)| c)
        .map(|(i, _)| i)?;
    let half_span = ((w * 11) / (100 * bin_w)).max(3) as usize;
    let lo = peak_bin.saturating_sub(half_span);
    let hi = (peak_bin + half_span).min(n_bins - 1);
    let mut cluster_hits = 0usize;
    let mut weighted_x = 0u64;
    for (i, &c) in bins.iter().enumerate().take(hi + 1).skip(lo) {
        cluster_hits += c;
        weighted_x += (c as u64) * ((i as u64) * (bin_w as u64) + (bin_w as u64 / 2));
    }
    let outside_hits = total_hits.saturating_sub(cluster_hits);
    if cluster_hits >= 32 && cluster_hits * 100 >= total_hits * 62 {
        Some((
            (weighted_x / cluster_hits as u64) as i32,
            cluster_hits,
            outside_hits,
        ))
    } else {
        None
    }
}

/// Find the vertical geometric center of a resting foreground object at column
/// `cx` inside `rest` by contrasting against the ambient playfield background.
pub(crate) fn foreground_vertical_center(rest: &BgraView<'_>, cx: i32) -> i32 {
    let w = rest.width as i32;
    let h = rest.height as i32;
    let bg = rest.rgb(w / 2, (h * 26) / 100);
    let y_min = (h * 32) / 100;
    let y_max = (h * 70) / 100;
    let mut sum_y = 0i64;
    let mut count = 0i64;
    let mut y = y_min;
    while y <= y_max {
        for dx in [-12, -6, 0, 6, 12] {
            let p = rest.rgb((cx + dx).clamp(0, w - 1), y);
            let d = (i32::from(p[0]) - i32::from(bg[0])).abs()
                + (i32::from(p[1]) - i32::from(bg[1])).abs()
                + (i32::from(p[2]) - i32::from(bg[2])).abs();
            if d >= 42 {
                sum_y += i64::from(y);
                count += 1;
            }
        }
        y += 3;
    }
    if count >= 12 {
        (sum_y / count) as i32
    } else {
        (h * 56) / 100
    }
}

/// Estimate the true resting table row `y` across the playfield by taking the
/// upper-median vertical foreground centroid across horizontal columns, so even
/// if one object was temporarily lifted when `rest` was sampled, `table_y` locks
/// onto the resting row rather than floating in empty air above.
pub(crate) fn foreground_table_row_y(rest: &BgraView<'_>) -> Option<i32> {
    let w = rest.width as i32;
    let h = rest.height as i32;
    if w < 120 || h < 120 {
        return None;
    }
    let bg = rest.rgb(w / 2, (h * 26) / 100);
    let y_min = (h * 34) / 100;
    let y_max = (h * 72) / 100;
    let mut col_ys = Vec::with_capacity(11);
    for pct in [14, 20, 27, 34, 42, 50, 58, 66, 73, 80, 86] {
        let cx = (w * pct) / 100;
        let mut sum_y = 0i64;
        let mut count = 0i64;
        let mut y = y_min;
        while y <= y_max {
            for dx in [-10, 0, 10] {
                let p = rest.rgb((cx + dx).clamp(0, w - 1), y);
                let d = (i32::from(p[0]) - i32::from(bg[0])).abs()
                    + (i32::from(p[1]) - i32::from(bg[1])).abs()
                    + (i32::from(p[2]) - i32::from(bg[2])).abs();
                if d >= 44 {
                    sum_y += i64::from(y);
                    count += 1;
                }
            }
            y += 3;
        }
        if count >= 10 {
            col_ys.push((sum_y / count) as i32);
        }
    }
    if col_ys.len() < 2 {
        return None;
    }
    col_ys.sort_unstable();
    let idx = ((col_ys.len() - 1) * 65) / 100;
    Some(col_ys[idx])
}

#[cfg(windows)]
#[inline]
fn patch_foreground_contrast(view: &BgraView<'_>, cx: i32, cy: i32) -> i32 {
    let bg = view.rgb((view.width as i32) / 2, (view.height as i32 * 26) / 100);
    let mut acc = 0i32;
    let mut n = 0i32;
    for dy in [-10, 0, 10] {
        for dx in [-10, 0, 10] {
            let p = view.rgb(cx + dx, cy + dy);
            acc += (i32::from(p[0]) - i32::from(bg[0])).abs()
                + (i32::from(p[1]) - i32::from(bg[1])).abs()
                + (i32::from(p[2]) - i32::from(bg[2])).abs();
            n += 1;
        }
    }
    acc / n.max(1)
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_track_follow(
    lease: &mut Lease,
    mode: &watch::Receiver<Mode>,
    point: [u16; 2],
    space: [u32; 2],
    duration_ms: u32,
    click_on_settle: bool,
    auto_reveal: bool,
    multi: bool,
    seed_tpl: Option<SparseTemplate>,
    think_history: Vec<ThinkReplayFrame>,
) -> Result<ReflexOutcome> {
    use dcc_cua_sdk::native::{CoordinateSpace, NativeAction, WindowsPointerButton};
    let (stop, bridge) = spawn_mode_cancel_bridge(mode);
    let stop_flag = Arc::clone(&stop);
    let max_dur = Duration::from_millis(u64::from(duration_ms.clamp(500, 260_000)));
    let res = lease
        .run_native_reflex(move |sess, overlay, hwnd| {
            let mut sink = |ev: dcc_cua_sdk::native::TrajectoryEvent| {
                if let Some(ref ov) = overlay {
                    ov.on_trajectory(ev);
                }
            };
            let overall_started = Instant::now();

            if auto_reveal {
                let mut rounds_completed = 0usize;
                let mut total_clicks = 0usize;
                let mut last_pt: Option<[u32; 2]> = None;
                let mut stop_reason = "timeout";

                while overall_started.elapsed() < max_dur {
                    if stop_flag.load(Ordering::Acquire) {
                        stop_reason = "stopped";
                        break;
                    }
                    if sess.human_interrupted() {
                        return Err(crate::cua::HumanTakeover.into());
                    }
                    if crate::platform::foreground_hwnd() != Some(hwnd) {
                        return Err(crate::cua::FocusLeft {
                            input_maybe_sent: total_clicks > 0,
                        }
                        .into());
                    }

                    // 1. Wait briefly for resting playfield before reveal starts.
                    // On Round 0 (`click Start ; track_follow auto`), give the Start card
                    // fade-out 380 ms to clear so `rest_frame` never captures the intro modal.
                    if rounds_completed == 0 {
                        std::thread::sleep(Duration::from_millis(380));
                    }
                    let settle_start = Instant::now();
                    let mut rest_frame = sess.grab_frame(80)?;
                    let mut quiet_since: Option<Instant> = None;
                    let quiet_need = if rounds_completed == 0 { 220 } else { 140 };
                    while settle_start.elapsed() < Duration::from_millis(1_500)
                        && overall_started.elapsed() < max_dur
                    {
                        if stop_flag.load(Ordering::Acquire) || sess.human_interrupted() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(25));
                        if let Ok(cf) = sess.grab_frame(20)
                            && let (Some(pv), Some(cv)) = (
                                BgraView::new(&rest_frame.bgra, rest_frame.width, rest_frame.height),
                                BgraView::new(&cf.bgra, cf.width, cf.height),
                            )
                        {
                            let gd = pv.global_diff(&cv);
                            rest_frame = cf;
                            if gd < 0.014 {
                                let qs = *quiet_since.get_or_insert_with(Instant::now);
                                if qs.elapsed() >= Duration::from_millis(quiet_need) {
                                    break;
                                }
                            } else {
                                quiet_since = None;
                            }
                        }
                    }

                    // 2. Watch at 60 Hz for a single-object reveal (lift/flash), refreshing
                    // `rest_frame` automatically whenever an intro/level-title overlay fades
                    // out and a clean static playfield settles (`< 0.008` for 150 ms).
                    let wait_reveal_start = Instant::now();
                    let mut prev_poll = rest_frame.clone();
                    let mut poll_quiet_since: Option<Instant> = None;
                    let mut modal_static_since: Option<Instant> = None;
                    let mut reveal_x_acc = 0i64;
                    let mut reveal_samples = 0i64;
                    let mut reveal_seen_at: Option<Instant> = None;
                    let mut ready_frame: Option<dcc_cua_sdk::native::NativeCapturedFrame> = None;
                    let reveal_timeout = 12_500;

                    while wait_reveal_start.elapsed() < Duration::from_millis(reveal_timeout)
                        && overall_started.elapsed() < max_dur
                    {
                        if stop_flag.load(Ordering::Acquire) {
                            stop_reason = "stopped";
                            break;
                        }
                        if sess.human_interrupted() {
                            return Err(crate::cua::HumanTakeover.into());
                        }
                        if crate::platform::foreground_hwnd() != Some(hwnd) {
                            return Err(crate::cua::FocusLeft {
                                input_maybe_sent: total_clicks > 0,
                            }
                            .into());
                        }
                        let Ok(cf) = sess.grab_frame(16) else {
                            std::thread::sleep(Duration::from_millis(6));
                            continue;
                        };
                        if let (Some(rest_v), Some(prev_v), Some(cv)) = (
                            BgraView::new(&rest_frame.bgra, rest_frame.width, rest_frame.height),
                            BgraView::new(&prev_poll.bgra, prev_poll.width, prev_poll.height),
                            BgraView::new(&cf.bgra, cf.width, cf.height),
                        ) {
                            let diff_from_rest = rest_v.global_diff(&cv);
                            let step_gd = prev_v.global_diff(&cv);
                            // If a dark results modal covered the screen AND stayed static for
                            // >= 3.6s (distinguishing final 10/10 summary from ~1.4s "第 N 关"
                            // inter-level title cards!), stop cleanly.
                            if rounds_completed > 0
                                && reveal_seen_at.is_none()
                                && diff_from_rest >= 0.42
                            {
                                if step_gd < 0.006 {
                                    let ms = *modal_static_since.get_or_insert_with(Instant::now);
                                    if ms.elapsed() >= Duration::from_millis(3_600) {
                                        stop_reason = "scene_finished";
                                        break;
                                    }
                                } else {
                                    modal_static_since = None;
                                }
                                prev_poll = cf;
                                std::thread::sleep(Duration::from_millis(8));
                                continue;
                            }
                            modal_static_since = None;
                            if let Some((rx, _chits, ohits)) =
                                detect_single_object_reveal(&rest_v, &cv)
                            {
                                poll_quiet_since = None;
                                reveal_x_acc += i64::from(rx);
                                reveal_samples += 1;
                                let seen = *reveal_seen_at.get_or_insert_with(Instant::now);
                                // If external motion already started (swaps began early), lock immediately.
                                if seen.elapsed() >= Duration::from_millis(180) && ohits >= 55 {
                                    ready_frame = Some(cf);
                                    break;
                                }
                            } else if let Some(seen) = reveal_seen_at
                                && seen.elapsed() >= Duration::from_millis(320)
                            {
                                // Single-object reveal just landed back down OR multi-object swap began!
                                ready_frame = Some(cf);
                                break;
                            } else if reveal_seen_at.is_none() {
                                // Refresh rolling quiet baseline after intro/level banners vanish
                                // (while `diff_from_rest < 0.42`, i.e. back on the playfield!).
                                if step_gd < 0.008 {
                                    let qs = *poll_quiet_since.get_or_insert_with(Instant::now);
                                    if qs.elapsed() >= Duration::from_millis(150)
                                        && diff_from_rest >= 0.02
                                    {
                                        rest_frame = cf.clone();
                                        poll_quiet_since = None;
                                    }
                                } else {
                                    poll_quiet_since = None;
                                }
                            }
                        }
                        prev_poll = cf;
                        std::thread::sleep(Duration::from_millis(4));
                    }

                    if stop_reason != "timeout" {
                        break;
                    }
                    let Some(start_cf) = ready_frame else {
                        stop_reason = if rounds_completed > 0 {
                            "scene_finished"
                        } else {
                            "no_reveal"
                        };
                        break;
                    };
                    let Some(rest_v) =
                        BgraView::new(&rest_frame.bgra, rest_frame.width, rest_frame.height)
                    else {
                        bail!("invalid rest frame buffer");
                    };
                    let reveal_x = (reveal_x_acc / reveal_samples.max(1)) as i32;
                    let table_y = foreground_table_row_y(&rest_v)
                        .or_else(|| {
                            BgraView::new(&start_cf.bgra, start_cf.width, start_cf.height)
                                .and_then(|sv| foreground_table_row_y(&sv))
                        })
                        .unwrap_or_else(|| foreground_vertical_center(&rest_v, reveal_x));
                    let rest_contrast = patch_foreground_contrast(&rest_v, reveal_x, table_y);
                    let tpl = if let Some(start_v) =
                        BgraView::new(&start_cf.bgra, start_cf.width, start_cf.height)
                        && patch_foreground_contrast(&start_v, reveal_x, table_y)
                            > rest_contrast + 12
                    {
                        SparseTemplate::capture_patch(&start_v, reveal_x, table_y, 14, 2)
                    } else {
                        SparseTemplate::capture_patch(&rest_v, reveal_x, table_y, 14, 2)
                    };
                    let mut tracker = MomentumTracker::new(reveal_x, table_y, tpl);

                    let _ = sess.execute(
                        &NativeAction::PointerMoveRaw {
                            x: reveal_x,
                            y: table_y,
                            space: CoordinateSpace::Window,
                        },
                        Some(&mut sink),
                    );

                    // 3. Track at 60–120 Hz across all swaps until BOTH our tracked object
                    //    AND the entire board settle (prevents clicking mid-shuffle when
                    //    other cups swap while our target cup momentarily sits still, and
                    //    also clicks cleanly if all swaps happened among other cups!).
                    let round_track_start = Instant::now();
                    let mut prev_frame = start_cf;
                    let mut prev_tick = Instant::now();
                    let mut still_anchor: Option<(f32, f32, Instant)> = None;
                    let mut settled = false;
                    let mut horiz_travel = 0.0f32;
                    let mut board_motion_frames = 0u32;
                    while round_track_start.elapsed() < Duration::from_millis(18_000)
                        && overall_started.elapsed() < max_dur
                    {
                        if stop_flag.load(Ordering::Acquire) {
                            stop_reason = "stopped";
                            break;
                        }
                        if sess.human_interrupted() {
                            return Err(crate::cua::HumanTakeover.into());
                        }
                        if crate::platform::foreground_hwnd() != Some(hwnd) {
                            return Err(crate::cua::FocusLeft {
                                input_maybe_sent: true,
                            }
                            .into());
                        }
                        let cur_frame = match sess.grab_frame(10) {
                            Ok(f) => f,
                            Err(_) => {
                                std::thread::sleep(Duration::from_millis(3));
                                continue;
                            }
                        };
                        let dt = prev_tick.elapsed().as_secs_f32();
                        prev_tick = Instant::now();
                        if let (Some(pv), Some(cv)) = (
                            BgraView::new(&prev_frame.bgra, prev_frame.width, prev_frame.height),
                            BgraView::new(&cur_frame.bgra, cur_frame.width, cur_frame.height),
                        ) {
                            let old_x = tracker.x;
                            let _step_px = tracker.update(&pv, &cv, dt, false);
                            let y_band_lo = (table_y - 110).max(24) as f32;
                            let y_band_hi = (table_y + 72).min(cv.height as i32 - 24) as f32;
                            tracker.y = tracker.y.clamp(y_band_lo, y_band_hi);
                            horiz_travel += (tracker.x - old_x).abs();
                            let tx = tracker.x.round() as i32;
                            let ty = tracker.y.round() as i32;
                            let board_gd = pv.playfield_diff_excluding(&cv, tx, ty, 96);
                            if board_gd >= 0.008 {
                                board_motion_frames = board_motion_frames.saturating_add(1);
                            }
                            let _ = sess.execute(
                                &NativeAction::PointerMoveRaw {
                                    x: tx,
                                    y: ty,
                                    space: CoordinateSpace::Window,
                                },
                                Some(&mut sink),
                            );
                            let swaps_started = horiz_travel >= 90.0 || board_motion_frames >= 5;
                            if swaps_started && board_gd < 0.005 {
                                match still_anchor {
                                    Some((ax, ay, since))
                                        if (tracker.x - ax).abs() <= 14.0
                                            && (tracker.y - ay).abs() <= 14.0 =>
                                    {
                                        if since.elapsed() >= Duration::from_millis(430) {
                                            settled = true;
                                            break;
                                        }
                                    }
                                    _ => {
                                        still_anchor = Some((tracker.x, tracker.y, Instant::now()));
                                    }
                                }
                            } else {
                                still_anchor = None;
                            }
                            if !swaps_started
                                && round_track_start.elapsed() >= Duration::from_millis(8_500)
                            {
                                break;
                            }
                        }
                        prev_frame = cur_frame;
                        std::thread::sleep(Duration::from_millis(2));
                    }

                    let mut fx = tracker
                        .x
                        .round()
                        .clamp(0.0, prev_frame.width as f32 - 1.0) as i32;
                    let mut fy = tracker
                        .y
                        .round()
                        .clamp(0.0, prev_frame.height as f32 - 1.0) as i32;
                    if let Some(pv_end) =
                        BgraView::new(&prev_frame.bgra, prev_frame.width, prev_frame.height)
                        && let Some((sx, sy, ssad)) =
                            tracker.init_tpl.relocate_in(&pv_end, fx, table_y, 76, 36)
                        && ssad < 38.0
                    {
                        fx = sx;
                        fy = sy;
                    }
                    last_pt = Some([fx as u32, fy as u32]);
                    if click_on_settle
                        && settled
                        && !stop_flag.load(Ordering::Acquire)
                        && !sess.human_interrupted()
                    {
                        // Small safety buffer so selection UI is guaranteed open,
                        // then click via `NativeAction::Click` and verify the local
                        // target area reacted (1 retry if the first click landed
                        // during an end-of-swap lockout).
                        std::thread::sleep(Duration::from_millis(160));
                        let pre_click = sess.grab_frame(20).ok();
                        for attempt in 0..2 {
                            let click_res = sess.execute(
                                &NativeAction::Click {
                                    x: fx,
                                    y: fy,
                                    space: CoordinateSpace::Window,
                                    button: Some(WindowsPointerButton::Left),
                                    count: Some(1),
                                    modifiers: Vec::new(),
                                    pacing: None,
                                },
                                Some(&mut sink),
                            );
                            if click_res.is_ok() {
                                total_clicks += 1;
                            }
                            if attempt == 0 {
                                std::thread::sleep(Duration::from_millis(450));
                                let reacted = pre_click
                                    .as_ref()
                                    .zip(sess.grab_frame(20).ok().as_ref())
                                    .and_then(|(a, b)| {
                                        let va = BgraView::new(&a.bgra, a.width, a.height)?;
                                        let vb = BgraView::new(&b.bgra, b.width, b.height)?;
                                        let base = RoiBaseline::capture(
                                            &va,
                                            [fx - 70, fy - 130, fx + 70, fy + 50],
                                        );
                                        Some(base.matches(&vb, VisualCondition::Change))
                                    })
                                    .unwrap_or(false);
                                if reacted
                                    || stop_flag.load(Ordering::Acquire)
                                    || sess.human_interrupted()
                                {
                                    break;
                                }
                            }
                        }
                    }
                    rounds_completed += 1;
                    if !multi || stop_reason != "timeout" {
                        stop_reason = if settled { "settled" } else { stop_reason };
                        break;
                    }
                    // Wait briefly for the clicked cup's check/lift animation to begin
                    // clearing without overshooting the next round's ~1.8s reveal lift!
                    let post_wait = Instant::now();
                    while post_wait.elapsed() < Duration::from_millis(1_050)
                        && overall_started.elapsed() < max_dur
                    {
                        if stop_flag.load(Ordering::Acquire) || sess.human_interrupted() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(30));
                    }
                }

                return Ok(ReflexOutcome {
                    summary: format!(
                        "track_follow auto multi={multi} rounds={rounds_completed} clicks={total_clicks} reason={stop_reason} in {}ms",
                        overall_started.elapsed().as_millis()
                    ),
                    actions_fired: total_clicks.max(1),
                    final_point: last_pt,
                });
            }

            let f0 = sess.grab_frame(80)?;
            let Some(v0) = BgraView::new(&f0.bgra, f0.width, f0.height) else {
                bail!("invalid frame buffer");
            };
            let raw_x0 = map_coord(point[0], space[0], f0.width);
            let raw_y0 = map_coord(point[1], space[1], f0.height);
            let replay =
                replay_think_history(&think_history, raw_x0, raw_y0, f0.width, f0.height, false);
            let (x0, y0, init_vx, init_vy, init_travel, replay_still_ms, replayed_n) =
                if let Some(ref est) = replay {
                    // Refine replay handoff locally on live full-res frame `v0`.
                    let (fx0, fy0) = if let Some(ref seed) = seed_tpl
                        && let Some((rx, ry, _)) = seed.relocate_in(&v0, est.x, est.y, 44, 44)
                    {
                        (rx, ry)
                    } else {
                        (est.x, est.y)
                    };
                    (
                        fx0,
                        fy0,
                        est.vx,
                        est.vy,
                        est.travel_full,
                        est.tail_still_ms,
                        est.frames_replayed,
                    )
                } else if let Some(ref seed) = seed_tpl
                    && let Some((rx, ry, _)) = seed.relocate_in(&v0, raw_x0, raw_y0, 220, 200)
                {
                    (rx, ry, 0.0, 0.0, 0.0, 0, 0)
                } else {
                    (raw_x0, raw_y0, 0.0, 0.0, 0.0, 0, 0)
                };
            let tpl = SparseTemplate::capture_patch(&v0, x0, y0, 14, 2);
            let mut tracker = MomentumTracker::new(x0, y0, tpl);
            tracker.vx = init_vx;
            tracker.vy = init_vy;
            tracker.total_travel = init_travel;

            let _ = sess.execute(
                &NativeAction::PointerMoveRaw {
                    x: x0,
                    y: y0,
                    space: CoordinateSpace::Window,
                },
                Some(&mut sink),
            )?;

            let started = Instant::now();
            let mut prev_frame = f0;
            let mut prev_tick = Instant::now();
            let mut still_since: Option<Instant> = None;
            let mut settled = false;
            let settle_hold_ms = if init_travel >= 45.0 && replay_still_ms >= 350 {
                240
            } else {
                520
            };

            while started.elapsed() < max_dur {
                if stop_flag.load(Ordering::Acquire) {
                    break;
                }
                if sess.human_interrupted() {
                    return Err(crate::cua::HumanTakeover.into());
                }
                if crate::platform::foreground_hwnd() != Some(hwnd) {
                    return Err(crate::cua::FocusLeft {
                        input_maybe_sent: true,
                    }
                    .into());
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
                    let step_px = tracker.update(&pv, &cv, dt, false);
                    let tx = tracker.x.round() as i32;
                    let ty = tracker.y.round() as i32;
                    let _ = sess.execute(
                        &NativeAction::PointerMoveRaw {
                            x: tx,
                            y: ty,
                            space: CoordinateSpace::Window,
                        },
                        Some(&mut sink),
                    );
                    if tracker.total_travel >= 45.0 && step_px < 2.2 {
                        let since = *still_since.get_or_insert_with(Instant::now);
                        if since.elapsed() >= Duration::from_millis(settle_hold_ms) {
                            settled = true;
                            break;
                        }
                    } else {
                        still_since = None;
                    }
                    if tracker.total_travel < 35.0
                        && started.elapsed() >= Duration::from_millis(7500)
                    {
                        break;
                    }
                }
                prev_frame = cur_frame;
                std::thread::sleep(Duration::from_millis(4));
            }

            let fx = tracker.x.round().clamp(0.0, prev_frame.width as f32 - 1.0) as i32;
            let fy = tracker.y.round().clamp(0.0, prev_frame.height as f32 - 1.0) as i32;
            let mut fired = 1usize;
            // Never click blindly on a stale coordinate if the target never moved and settled.
            let should_click = click_on_settle && settled;
            if should_click && !stop_flag.load(Ordering::Acquire) && !sess.human_interrupted() {
                let _ = sess.execute(
                    &NativeAction::Click {
                        x: fx,
                        y: fy,
                        space: CoordinateSpace::Window,
                        button: Some(WindowsPointerButton::Left),
                        count: Some(1),
                        modifiers: Vec::new(),
                        pacing: None,
                    },
                    Some(&mut sink),
                );
                fired += 1;
            }
            Ok(ReflexOutcome {
                summary: format!(
                    "track_follow ({raw_x0},{raw_y0})->({x0},{y0})->({fx},{fy}) replay={replayed_n}f travel={:.0}px in {}ms settled={} clicked={}",
                    tracker.total_travel,
                    started.elapsed().as_millis(),
                    settled,
                    should_click
                ),
                actions_fired: fired,
                final_point: Some([fx as u32, fy as u32]),
            })
        })
        .await;
    bridge.abort();
    res
}
