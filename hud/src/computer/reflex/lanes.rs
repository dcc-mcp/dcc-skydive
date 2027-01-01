//! 120 Hz keyboard/receptor geometry auto-calibrator and `watch_lanes` rhythm controller.

#[allow(unused_imports)]
use super::*;

/// Detect the crisp top horizontal boundary of a bright receptor/keyboard bar
/// across `lane_xs` near `hint_y` (`±14%` of frame height) so `watch_lanes`
/// self-calibrates to 1-pixel vertical accuracy even if the VLM `hit_y` lands
/// slightly too high or down inside bright piano keys.
pub(crate) fn detect_bright_bar_top_edge(
    view: &BgraView<'_>,
    lane_xs: &[i32],
    hint_y: i32,
) -> Option<i32> {
    if view.width < 64 || view.height < 64 {
        return None;
    }
    let w = view.width as i32;
    let h = view.height as i32;
    let span = ((h * 20) / 100).clamp(48, 220);
    let y_lo = (hint_y - span).max(16);
    let y_hi = (hint_y + span).min(h - 16);
    // Combine passed lane X coordinates with 25 dense horizontal probes across
    // [20%..80%] so black-key columns and side curtains never starve white-key sampling.
    let mut probes: Vec<i32> = Vec::with_capacity(lane_xs.len() + 25);
    probes.extend_from_slice(lane_xs);
    for i in 0..25 {
        probes.push((w * (40 + i * 5)) / 200);
    }
    let bright_frac = |y: i32| -> usize {
        let mut bright = 0usize;
        for &x in &probes {
            let [r, g, b] = view.rgb(x, y);
            if u16::from(r) + u16::from(g) + u16::from(b) >= 360 {
                bright += 1;
            }
        }
        (bright * 100) / probes.len().max(1)
    };
    let mut best: Option<(i32, i32)> = None;
    let mut y = y_lo;
    while y <= y_hi {
        // Exact top boundary: `y` and `y+4` are on the bright bar, while the row
        // immediately above (`y-2`) and the track slightly above (`y-10`) are dark.
        if bright_frac(y) >= 40
            && bright_frac((y + 4).min(h - 1)) >= 40
            && bright_frac((y - 2).max(0)) < 30
            && bright_frac((y - 10).max(0)) < 30
        {
            let mut edge_y = y;
            while edge_y > y_lo && bright_frac(edge_y - 1) >= 40 {
                edge_y -= 1;
            }
            let dist = (edge_y - hint_y).abs();
            if best.is_none_or(|(_, bd)| dist < bd) {
                best = Some((edge_y, dist));
            }
        }
        y += 1;
    }
    best.map(|(y, _)| y)
}

/// Calibrated lane geometry: `(x_center, optional_key_surface_y, key_chord)`.
pub(crate) type CalibratedLane = (i32, Option<i32>, Vec<String>);

/// Visually calibrate horizontal lane centers and physical key-surface probe Y
/// rows from a bright keyboard / lane bar starting at `hit_y`: returns
/// `(x_center, Some(key_surface_y), chord)` for each detected key so partner
/// reference notes can be read cleanly from solid key illumination (zero sparkle
/// or adjacent-lane crosstalk) while player notes are tracked above `hit_y`.
pub(crate) fn calibrate_bright_bar_lanes(
    view: &BgraView<'_>,
    hit_y: i32,
    lanes: &[(i32, Vec<String>)],
) -> Option<Vec<CalibratedLane>> {
    let w = view.width as i32;
    let h = view.height as i32;
    if w < 240 || h < 160 || hit_y < 24 || hit_y + 36 >= h {
        return None;
    }
    // 1. Measure vertical height of the bright bar below `hit_y`.
    let mut bar_h = 0i32;
    let max_h = ((h - hit_y).min(h * 35 / 100)).max(36);
    while bar_h < max_h {
        let y = hit_y + bar_h;
        let mut bright = 0usize;
        for i in 0..25 {
            let [r, g, b] = view.rgb((w * (40 + i * 5)) / 200, y);
            if u16::from(r) + u16::from(g) + u16::from(b) >= 360 {
                bright += 1;
            }
        }
        if bright < 8 && bar_h >= 32 {
            break;
        }
        bar_h += 2;
    }
    if bar_h < 36 {
        return None;
    }
    // 2. Scan clean lower-middle band (below black keys, above bottom key labels)
    //    to locate the full horizontal bar span `[bar_l .. bar_r]` and key dividers.
    let y_a = (hit_y + (bar_h * 66) / 100).clamp(hit_y + 8, h - 2);
    let y_b = (hit_y + (bar_h * 73) / 100).clamp(hit_y + 8, h - 2);
    let mut row_lum = vec![0u16; w as usize];
    for x in 0..w {
        let [r1, g1, b1] = view.rgb(x, y_a);
        let [r2, g2, b2] = view.rgb(x, y_b);
        let l1 = (u16::from(r1) + u16::from(g1) + u16::from(b1)) / 3;
        let l2 = (u16::from(r2) + u16::from(g2) + u16::from(b2)) / 3;
        row_lum[x as usize] = l1.max(l2);
    }
    // Find longest bright horizontal run (tolerating dark key-divider lines <= 8 px).
    let mut best_span: Option<(i32, i32)> = None;
    let mut x = 0i32;
    while x < w {
        if row_lum[x as usize] >= 165 {
            let start = x;
            let mut dark_run = 0i32;
            let mut last_bright = x;
            x += 1;
            while x < w {
                if row_lum[x as usize] >= 165 {
                    last_bright = x;
                    dark_run = 0;
                } else {
                    dark_run += 1;
                    if dark_run > 8 {
                        break;
                    }
                }
                x += 1;
            }
            let len = last_bright - start;
            if best_span.is_none_or(|(bl, br)| len > br - bl) {
                best_span = Some((start, last_bright));
            }
        } else {
            x += 1;
        }
    }
    let (bar_l, bar_r) = best_span?;
    if bar_r - bar_l < (w * 35) / 100 {
        return None;
    }

    // 3. Segment white keys by vertical divider troughs inside `[bar_l .. bar_r]`.
    let mut sample_lums: Vec<u16> = row_lum[bar_l as usize..=bar_r as usize].to_vec();
    sample_lums.sort_unstable();
    let white_peak = sample_lums[(sample_lums.len() * 85) / 100];
    if white_peak < 180 {
        return None;
    }
    let div_thresh = white_peak.saturating_sub(24);
    let mut white_spans: Vec<(i32, i32)> = Vec::new();
    let mut cx = bar_l;
    while cx <= bar_r {
        if row_lum[cx as usize] >= div_thresh {
            let s = cx;
            while cx <= bar_r && row_lum[cx as usize] >= div_thresh {
                cx += 1;
            }
            let e = cx - 1;
            if e - s >= 20 {
                white_spans.push((s, e));
            }
        } else {
            cx += 1;
        }
    }
    if white_spans.len() < 4 || white_spans.len() > 16 {
        return None;
    }
    let min_w = white_spans.iter().map(|(l, r)| r - l).min().unwrap_or(0);
    let max_w = white_spans.iter().map(|(l, r)| r - l).max().unwrap_or(0);
    if min_w < 20 || max_w * 10 > min_w * 15 {
        return None;
    }
    let white_cx: Vec<i32> = white_spans.iter().map(|(l, r)| (l + r) / 2).collect();

    // 4. Detect upper black-key blocks straddling gaps `(i, i + 1)`.
    let y_blk = (hit_y + (bar_h * 26) / 100).clamp(hit_y + 4, h - 2);
    let mut black_blocks: Vec<(usize, i32)> = Vec::new();
    let search_half = (min_w / 3).max(12);
    for gap in 0..white_spans.len().saturating_sub(1) {
        let seam = (white_spans[gap].1 + white_spans[gap + 1].0) / 2;
        let lo = (seam - search_half).max(bar_l);
        let hi = (seam + search_half).min(bar_r);
        let mut run_l = -1i32;
        let mut run_r = -1i32;
        let mut best_blk: Option<(i32, i32)> = None;
        for bx in lo..=hi {
            let [r, g, b] = view.rgb(bx, y_blk);
            if u16::from(r) + u16::from(g) + u16::from(b) < 210 {
                if run_l < 0 {
                    run_l = bx;
                }
                run_r = bx;
            } else if run_l >= 0 {
                if run_r - run_l >= 12
                    && best_blk.is_none_or(|(bl, br)| (run_r - run_l) > (br - bl))
                {
                    best_blk = Some((run_l, run_r));
                }
                run_l = -1;
            }
        }
        if run_l >= 0
            && run_r - run_l >= 12
            && best_blk.is_none_or(|(bl, br)| (run_r - run_l) > (br - bl))
        {
            best_blk = Some((run_l, run_r));
        }
        if let Some((bl, br)) = best_blk {
            black_blocks.push((gap, (bl + br) / 2));
        }
    }

    // 5a. Piano layout with visible black keys + QWERTY home-row white keys (`A,S,D,F,...`).
    const QWERTY_WHITE: [&str; 10] = ["A", "S", "D", "F", "G", "H", "J", "K", "L", ";"];
    const QWERTY_BLACK: [(usize, &str); 7] = [
        (0, "W"),
        (1, "E"),
        (3, "T"),
        (4, "Y"),
        (5, "U"),
        (7, "O"),
        (8, "P"),
    ];
    if !black_blocks.is_empty() && (7..=10).contains(&white_cx.len()) {
        let mut matched_white = 0usize;
        let mut prev_pos: Option<usize> = None;
        let mut ascending = true;
        for (_, chord) in lanes {
            if let Some(k) = chord.last()
                && let Some(pos) = QWERTY_WHITE.iter().position(|w| {
                    w.eq_ignore_ascii_case(k) || (*w == ";" && k.eq_ignore_ascii_case("Semicolon"))
                })
            {
                if prev_pos.is_some_and(|p| pos < p) {
                    ascending = false;
                }
                prev_pos = Some(pos);
                matched_white += 1;
            }
        }
        if lanes.is_empty() || (ascending && matched_white >= 4) {
            let mut out: Vec<(i32, Option<i32>, Vec<String>)> = Vec::new();
            for (idx, &cx_val) in white_cx.iter().enumerate() {
                if let Some(&key_s) = QWERTY_WHITE.get(idx)
                    && let Ok(chord) = validate_safe_key(key_s)
                {
                    out.push((cx_val, Some(y_a), chord));
                }
            }
            for &(gap, bcx) in &black_blocks {
                if let Some((_, key_s)) = QWERTY_BLACK.iter().find(|(g, _)| *g == gap)
                    && let Ok(chord) = validate_safe_key(key_s)
                {
                    out.push((bcx, Some(y_blk), chord));
                }
            }
            out.sort_by_key(|(x_val, _, _)| *x_val);
            return Some(out);
        }
    }

    // 5b. Generic uniform lane bar (no black keys): snap each lane to its exact column center.
    if black_blocks.is_empty() && lanes.len() == white_cx.len() {
        let mut sorted: Vec<(i32, Vec<String>)> = lanes.to_vec();
        sorted.sort_by_key(|(x_val, _)| *x_val);
        let out = sorted
            .into_iter()
            .zip(white_cx.iter())
            .map(|((_, chord), &cx_val)| (cx_val, Some(y_a), chord))
            .collect();
        return Some(out);
    }
    None
}

/// True when a physical keyboard key surface pixel is illuminated warm gold/amber
/// (partner/reference note press) — immune to white cursors (`r ≈ b`), cyan player
/// highlights (`b > r`), and dark unlit black keys (`r < 90`).
#[inline]
pub(crate) fn is_key_lit_gold(rgb: [u8; 3]) -> bool {
    let [r, g, b] = rgb;
    r >= 195 && g >= 135 && (i32::from(r) - i32::from(b)) >= 70
}

/// Lane event classifier for `watch_lanes` (pure function, unit tested).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaneSignal {
    Idle,
    PartnerWarm,
    PlayerCool,
    EchoBar,
}

#[inline]
pub(crate) fn classify_lane_pixel(rgb: [u8; 3], bg: [u8; 3]) -> LaneSignal {
    let [r, g, b] = rgb;
    let [br, bg_g, bb] = bg;
    let dr = i32::from(r) - i32::from(br);
    let dg = i32::from(g) - i32::from(bg_g);
    let db = i32::from(b) - i32::from(bb);
    let delta = dr.abs() + dg.abs() + db.abs();

    // Strong warm amber/gold highlight = partner/reference note.
    if r >= 185 && g >= 115 && (i32::from(r) - i32::from(b)) >= 55 && delta >= 60 {
        return LaneSignal::PartnerWarm;
    }
    // Strong cool cyan/violet/bright note = player note.
    if ((b >= 165 && (i32::from(g) + i32::from(b)) >= 300 && (i32::from(r) - i32::from(b)) <= 45)
        || (delta >= 150 && (i32::from(r) - i32::from(b)) <= 45 && b >= 145))
        && delta >= 70
    {
        return LaneSignal::PlayerCool;
    }
    // Moderate translucent lavender/white horizontal echo bar across lanes.
    if db >= 22 && dr >= 16 && b >= 75 && (i32::from(b) - i32::from(g)) >= 10 {
        return LaneSignal::EchoBar;
    }
    LaneSignal::Idle
}

#[cfg(windows)]
pub(crate) async fn run_watch_lanes(
    lease: &mut Lease,
    mode: &watch::Receiver<Mode>,
    hit_y: u16,
    lanes: &[(u16, String)],
    space: [u32; 2],
    duration_ms: u32,
) -> Result<ReflexOutcome> {
    use dcc_cua_sdk::native::NativeAction;
    ensure!(lanes.len() <= 24, "invalid lane count");
    let auto_mode = lanes.is_empty();
    let mut compiled = Vec::with_capacity(lanes.len());
    for (lx, key) in lanes {
        compiled.push((*lx, validate_safe_key(key)?));
    }
    let (stop, bridge) = spawn_mode_cancel_bridge(mode);
    let stop_flag = Arc::clone(&stop);
    let max_dur = Duration::from_millis(u64::from(duration_ms.clamp(1_000, 240_000)));
    let multi_level = duration_ms >= 60_000;

    let res = lease
        .run_native_reflex(move |sess, overlay, hwnd| {
            let f0 = sess.grab_frame(80)?;
            let Some(v0) = BgraView::new(&f0.bgra, f0.width, f0.height) else {
                bail!("invalid frame buffer");
            };
            let hint_hit_px = if auto_mode || hit_y == 0 {
                ((f0.height as i32) * 72) / 100
            } else {
                map_coord(hit_y, space[1], f0.height)
            };
            let lead_px = ((f0.height as f32 * 0.011).round() as i32).clamp(6, 15);
            let body_gap = ((f0.height as f32 * 0.013).round() as i32).clamp(7, 16);
            let upper_gap = ((f0.height as f32 * 0.019).round() as i32).clamp(11, 24);
            let raw_lanes: Vec<(i32, Vec<String>)> = compiled
                .into_iter()
                .map(|(lx, chord)| (map_coord(lx, space[0], f0.width), chord))
                .collect();
            let lane_xs: Vec<i32> = raw_lanes.iter().map(|(x, _)| *x).collect();
            let mut hit_px = hint_hit_px;
            let mut edge_snapped = false;
            let mut lanes_calibrated = false;
            let initial_lanes: Vec<CalibratedLane> =
                if let Some(edge_y) = detect_bright_bar_top_edge(&v0, &lane_xs, hint_hit_px) {
                    if let Some(cal) = calibrate_bright_bar_lanes(&v0, edge_y, &raw_lanes) {
                        hit_px = edge_y;
                        edge_snapped = true;
                        lanes_calibrated = true;
                        cal
                    } else if !auto_mode {
                        hit_px = edge_y;
                        edge_snapped = true;
                        raw_lanes
                            .iter()
                            .map(|(x, ch)| (*x, None, ch.clone()))
                            .collect()
                    } else {
                        Vec::new()
                    }
                } else {
                    raw_lanes
                        .iter()
                        .map(|(x, ch)| (*x, None, ch.clone()))
                        .collect()
                };
            let mut probe_y = (hit_px - lead_px).clamp(8, f0.height as i32 - 5);
            let mut body_y = (probe_y - body_gap).clamp(6, probe_y);
            let mut upper_y = (body_y - upper_gap).clamp(4, body_y);

            struct LaneState {
                x: i32,
                key_y: Option<i32>,
                chord: Vec<String>,
                bg: [u8; 3],
                bg_body: [u8; 3],
                bg_upper: [u8; 3],
                player_on: bool,
                partner_on: bool,
                partner_idle_streak: u8,
                idle_streak: u8,
                last_player: Option<Instant>,
                last_partner: Option<Instant>,
            }

            let build_states = |view: &BgraView<'_>,
                                lanes_in: &[CalibratedLane],
                                py: i32,
                                by: i32,
                                uy: i32|
             -> Vec<LaneState> {
                lanes_in
                    .iter()
                    .map(|(x, key_y, chord)| LaneState {
                        x: *x,
                        key_y: *key_y,
                        chord: chord.clone(),
                        bg: view.mean_rgb_patch(*x, py, 2),
                        bg_body: view.mean_rgb_patch(*x, by, 2),
                        bg_upper: view.mean_rgb_patch(*x, uy, 2),
                        player_on: false,
                        partner_on: false,
                        partner_idle_streak: 0,
                        idle_streak: 0,
                        last_player: None,
                        last_partner: None,
                    })
                    .collect()
            };

            let mut states: Vec<LaneState> =
                build_states(&v0, &initial_lanes, probe_y, body_y, upper_y);

            let mut sink = |ev: dcc_cua_sdk::native::TrajectoryEvent| {
                if let Some(ref ov) = overlay {
                    ov.on_trajectory(ev);
                }
            };
            let mut partner_queue: VecDeque<Vec<String>> = VecDeque::new();
            let mut last_partner_time: Option<Instant> = None;
            let mut replayed_echo_since_partner = false;
            let mut echo_bar_on = false;
            let mut last_echo_fire: Option<Instant> = None;
            let mut last_activity: Option<Instant> = None;
            let mut last_edge_check = Instant::now();
            let mut last_static_check = Instant::now();
            let mut prev_static_frame = f0.clone();
            let mut static_summary_since: Option<Instant> = None;
            let mut total_hits = 0usize;
            let mut partner_recorded = 0usize;
            let mut echo_hits = 0usize;
            let started = Instant::now();
            let mut reason = "timeout";

            while started.elapsed() < max_dur {
                if stop_flag.load(Ordering::Acquire) {
                    reason = "stopped";
                    break;
                }
                if sess.human_interrupted() {
                    return Err(crate::cua::HumanTakeover.into());
                }
                if crate::platform::foreground_hwnd() != Some(hwnd) {
                    return Err(crate::cua::FocusLeft {
                        input_maybe_sent: total_hits > 0,
                    }
                    .into());
                }
                let cf = match sess.grab_frame(8) {
                    Ok(f) => f,
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(3));
                        continue;
                    }
                };
                if let Some(cv) = BgraView::new(&cf.bgra, cf.width, cf.height) {
                    if (!edge_snapped || !lanes_calibrated)
                        && last_edge_check.elapsed() >= Duration::from_millis(60)
                    {
                        last_edge_check = Instant::now();
                        if let Some(edge_y) =
                            detect_bright_bar_top_edge(&cv, &lane_xs, hint_hit_px)
                        {
                            if let Some(cal) = calibrate_bright_bar_lanes(&cv, edge_y, &raw_lanes) {
                                hit_px = edge_y;
                                probe_y = (hit_px - lead_px).clamp(8, cv.height as i32 - 5);
                                body_y = (probe_y - body_gap).clamp(6, probe_y);
                                upper_y = (body_y - upper_gap).clamp(4, body_y);
                                states = build_states(&cv, &cal, probe_y, body_y, upper_y);
                                edge_snapped = true;
                                lanes_calibrated = true;
                            } else if !auto_mode && !edge_snapped {
                                hit_px = edge_y;
                                probe_y = (hit_px - lead_px).clamp(8, cv.height as i32 - 5);
                                body_y = (probe_y - body_gap).clamp(6, probe_y);
                                upper_y = (body_y - upper_gap).clamp(4, body_y);
                                for st in &mut states {
                                    st.bg = cv.mean_rgb_patch(st.x, probe_y, 2);
                                    st.bg_body = cv.mean_rgb_patch(st.x, body_y, 2);
                                    st.bg_upper = cv.mean_rgb_patch(st.x, upper_y, 2);
                                }
                                edge_snapped = true;
                            }
                        }
                    }
                    if states.is_empty() {
                        std::thread::sleep(Duration::from_millis(4));
                        continue;
                    }
                    let mut signals = Vec::with_capacity(states.len());
                    let mut strengths = Vec::with_capacity(states.len());
                    let mut echo_count = 0usize;
                    let mut player_count = 0usize;
                    let mut partner_count = 0usize;
                    for st in &mut states {
                        let rgb = cv.mean_rgb_patch(st.x, probe_y, 2);
                        let rgb_body = cv.mean_rgb_patch(st.x, body_y, 2);
                        let rgb_upper = cv.mean_rgb_patch(st.x, upper_y, 2);
                        let sig_lead = classify_lane_pixel(rgb, st.bg);
                        let sig_body = classify_lane_pixel(rgb_body, st.bg_body);
                        let sig_upper = classify_lane_pixel(rgb_upper, st.bg_upper);
                        // Require a solid vertical note body (`probe_y`, `body_y`, AND
                        // `upper_y` ~40px tall when calibrated) for `PlayerCool` / `PartnerWarm`
                        // so 18-33px rising hit-popup text ("完美"/"不错") and sparkles right
                        // above the keys can NEVER re-trigger a second stray keypress!
                        let upper_player_ok =
                            !lanes_calibrated || sig_upper == LaneSignal::PlayerCool;
                        let upper_partner_ok =
                            !lanes_calibrated || sig_upper == LaneSignal::PartnerWarm;
                        let sig = match (sig_lead, sig_body) {
                            (LaneSignal::PlayerCool, LaneSignal::PlayerCool)
                                if upper_player_ok =>
                            {
                                LaneSignal::PlayerCool
                            }
                            (LaneSignal::PartnerWarm, LaneSignal::PartnerWarm)
                                if upper_partner_ok =>
                            {
                                LaneSignal::PartnerWarm
                            }
                            (LaneSignal::EchoBar, _) => LaneSignal::EchoBar,
                            _ => LaneSignal::Idle,
                        };
                        let strength = (i32::from(rgb[0]) - i32::from(st.bg[0])).abs()
                            + (i32::from(rgb[1]) - i32::from(st.bg[1])).abs()
                            + (i32::from(rgb[2]) - i32::from(st.bg[2])).abs()
                            + (i32::from(rgb_body[0]) - i32::from(st.bg_body[0])).abs()
                            + (i32::from(rgb_body[1]) - i32::from(st.bg_body[1])).abs()
                            + (i32::from(rgb_body[2]) - i32::from(st.bg_body[2])).abs();
                        match sig {
                            LaneSignal::EchoBar => echo_count += 1,
                            LaneSignal::PlayerCool => player_count += 1,
                            LaneSignal::PartnerWarm => partner_count += 1,
                            LaneSignal::Idle => {
                                // Slowly track dark lane background (handles moving spotlight).
                                if rgb[0] < 90 && rgb[1] < 90 && rgb[2] < 110 {
                                    for (bg_c, &rgb_c) in st.bg.iter_mut().zip(rgb.iter()) {
                                        *bg_c = ((u16::from(*bg_c) * 15 + u16::from(rgb_c)) / 16)
                                            as u8;
                                    }
                                }
                                if rgb_body[0] < 90 && rgb_body[1] < 90 && rgb_body[2] < 110 {
                                    for (bg_c, &rgb_c) in st.bg_body.iter_mut().zip(rgb_body.iter())
                                    {
                                        *bg_c = ((u16::from(*bg_c) * 15 + u16::from(rgb_c)) / 16)
                                            as u8;
                                    }
                                }
                                if rgb_upper[0] < 90 && rgb_upper[1] < 90 && rgb_upper[2] < 110 {
                                    for (bg_c, &rgb_c) in
                                        st.bg_upper.iter_mut().zip(rgb_upper.iter())
                                    {
                                        *bg_c = ((u16::from(*bg_c) * 15 + u16::from(rgb_c)) / 16)
                                            as u8;
                                    }
                                }
                            }
                        }
                        signals.push(sig);
                        strengths.push(strength);
                    }

                    // Suppress adjacent-lane optical bleed (e.g. wide white-key note aura
                    // grazing a neighboring black-key lane center) for BOTH player and
                    // partner notes while keeping real equal-brightness chords intact.
                    let adj_px = ((f0.width as f32 * 0.044).round() as i32).clamp(28, 62);
                    let mut suppressed = vec![false; signals.len()];
                    for a in 0..signals.len() {
                        if !matches!(signals[a], LaneSignal::PlayerCool | LaneSignal::PartnerWarm) {
                            continue;
                        }
                        for b in 0..signals.len() {
                            if a == b || signals[b] != signals[a] {
                                continue;
                            }
                            if (states[a].x - states[b].x).abs() <= adj_px
                                && strengths[a] < 180
                                && strengths[b] > strengths[a] + 95
                            {
                                suppressed[a] = true;
                                break;
                            }
                        }
                    }

                    // 1. When physical key surfaces are calibrated (`key_y = Some`), record
                    //    partner reference notes directly from solid gold key illumination:
                    //    zero sparkle noise, zero adjacent-key crosstalk, 100% 1-to-1 order!
                    let has_key_surface = states.iter().any(|st| st.key_y.is_some());
                    if has_key_surface {
                        for st in &mut states {
                            if let Some(ky) = st.key_y {
                                let p1 = cv.rgb(st.x, (ky - 6).max(0));
                                let p2 = cv.rgb(st.x, (ky + 6).min(cv.height as i32 - 1));
                                let lit = is_key_lit_gold(p1) || is_key_lit_gold(p2);
                                if lit {
                                    st.partner_idle_streak = 0;
                                    let cooled = st.last_partner.is_none_or(|t| {
                                        t.elapsed() >= Duration::from_millis(85)
                                    });
                                    if !st.partner_on && cooled {
                                        if replayed_echo_since_partner
                                            && last_partner_time.is_some_and(|t| {
                                                t.elapsed() >= Duration::from_millis(650)
                                            })
                                        {
                                            partner_queue.clear();
                                            replayed_echo_since_partner = false;
                                        }
                                        partner_queue.push_back(st.chord.clone());
                                        partner_recorded += 1;
                                        st.last_partner = Some(Instant::now());
                                        last_partner_time = Some(Instant::now());
                                        last_activity = Some(Instant::now());
                                    }
                                    st.partner_on = true;
                                } else {
                                    st.partner_idle_streak = st.partner_idle_streak.saturating_add(1);
                                    if st.partner_idle_streak >= 2 {
                                        st.partner_on = false;
                                    }
                                }
                            }
                        }
                    }

                    // Scan single-pixel horizontal rows around `probe_y` (without 5x5 blur
                    // dilution!) so 1-2 px thin full-width horizontal echo bars are detected
                    // cleanly even at high tempos (150 BPM) or right as the final partner
                    // key glow fades out.
                    let echo_threshold = (states.len() * 55 / 100).max(3);
                    let mut row_echo_peak = echo_count;
                    if player_count == 0 && (has_key_surface || partner_count <= 1) {
                        let y_lo = (probe_y - 4).max(2);
                        let y_hi = (probe_y + 3).min(cv.height as i32 - 2);
                        for ry in y_lo..=y_hi {
                            let mut row_hits = 0usize;
                            for st in &states {
                                let p = cv.rgb(st.x, ry);
                                if matches!(
                                    classify_lane_pixel(p, st.bg),
                                    LaneSignal::EchoBar | LaneSignal::PlayerCool
                                ) {
                                    row_hits += 1;
                                }
                            }
                            if row_hits > row_echo_peak {
                                row_echo_peak = row_hits;
                            }
                        }
                    }
                    let is_echo_bar = row_echo_peak >= echo_threshold
                        && player_count == 0
                        && (has_key_surface || partner_count <= 1);

                    if is_echo_bar {
                        let cooled = last_echo_fire
                            .is_none_or(|t| t.elapsed() >= Duration::from_millis(85));
                        if !echo_bar_on
                            && cooled
                            && let Some(chord) = partner_queue.pop_front()
                        {
                            let now_hit = Instant::now();
                            for st in &mut states {
                                if st.chord == chord {
                                    st.last_player = Some(now_hit);
                                    st.player_on = true;
                                    st.idle_streak = 0;
                                }
                            }
                            let _ = sess.execute(
                                &NativeAction::Keypress {
                                    keys: chord,
                                    duration_ms: Some(22),
                                },
                                Some(&mut sink),
                            );
                            total_hits += 1;
                            echo_hits += 1;
                            replayed_echo_since_partner = true;
                            last_echo_fire = Some(now_hit);
                            last_activity = Some(now_hit);
                        }
                        echo_bar_on = true;
                    } else {
                        echo_bar_on = false;
                        let echo_cooled = last_echo_fire
                            .is_none_or(|t| t.elapsed() >= Duration::from_millis(170));
                        for idx in 0..states.len() {
                            let sig = if suppressed[idx] {
                                LaneSignal::Idle
                            } else {
                                signals[idx]
                            };
                            let st = &mut states[idx];
                            match sig {
                                LaneSignal::PartnerWarm if !has_key_surface => {
                                    st.idle_streak = 0;
                                    let cooled = st.last_partner.is_none_or(|t| {
                                        t.elapsed() >= Duration::from_millis(90)
                                    });
                                    if !st.partner_on && cooled {
                                        if replayed_echo_since_partner
                                            && last_partner_time.is_some_and(|t| {
                                                t.elapsed() >= Duration::from_millis(900)
                                            })
                                        {
                                            partner_queue.clear();
                                            replayed_echo_since_partner = false;
                                        }
                                        partner_queue.push_back(st.chord.clone());
                                        partner_recorded += 1;
                                        st.last_partner = Some(Instant::now());
                                        last_partner_time = Some(Instant::now());
                                        last_activity = Some(Instant::now());
                                    }
                                    st.partner_on = true;
                                    st.player_on = false;
                                }
                                LaneSignal::PartnerWarm => {
                                    // Partner note tracked via physical key surface above;
                                    // keep `last_activity` fresh during partner turns.
                                    last_activity = Some(Instant::now());
                                }
                                LaneSignal::PlayerCool => {
                                    st.idle_streak = 0;
                                    let cooled = echo_cooled
                                        && st.last_player.is_none_or(|t| {
                                            t.elapsed() >= Duration::from_millis(155)
                                        });
                                    if !st.player_on && cooled {
                                        let _ = sess.execute(
                                            &NativeAction::Keypress {
                                                keys: st.chord.clone(),
                                                duration_ms: Some(22),
                                            },
                                            Some(&mut sink),
                                        );
                                        total_hits += 1;
                                        st.last_player = Some(Instant::now());
                                        last_activity = Some(Instant::now());
                                    }
                                    st.player_on = true;
                                    if !has_key_surface {
                                        st.partner_on = false;
                                    }
                                }
                                LaneSignal::Idle | LaneSignal::EchoBar => {
                                    st.idle_streak = st.idle_streak.saturating_add(1);
                                    if st.idle_streak >= 3 {
                                        st.player_on = false;
                                        if !has_key_surface {
                                            st.partner_on = false;
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Multi-level continuity: span the full ~8s inter-level transition
                    // + 3-2-1 countdown + note fall time (`14.5s` cap), flushing leftover
                    // partner notes after `2.6s` idle and exiting promptly (`4.5s`) when
                    // a completely static final summary modal replaces the playfield.
                    if let Some(act) = last_activity {
                        let idle_ms = act.elapsed().as_millis();
                        if multi_level && idle_ms >= 2_600 && !partner_queue.is_empty() {
                            partner_queue.clear();
                            replayed_echo_since_partner = false;
                        }
                        if multi_level
                            && idle_ms >= 3_500
                            && last_static_check.elapsed() >= Duration::from_millis(320)
                        {
                            last_static_check = Instant::now();
                            let same_prev = BgraView::new(
                                &prev_static_frame.bgra,
                                prev_static_frame.width,
                                prev_static_frame.height,
                            )
                            .is_some_and(|pv| pv.global_diff(&cv) < 0.004);
                            let keyboard_gone =
                                detect_bright_bar_top_edge(&cv, &lane_xs, hit_px).is_none();
                            if same_prev && keyboard_gone {
                                let since = *static_summary_since.get_or_insert_with(Instant::now);
                                if since.elapsed() >= Duration::from_millis(4_500) {
                                    reason = "summary_static";
                                    break;
                                }
                            } else {
                                static_summary_since = None;
                            }
                            prev_static_frame = cf.clone();
                        } else if idle_ms < 3_500 {
                            static_summary_since = None;
                        }
                        let exit_idle_ms: u128 = if multi_level { 14_500 } else { 3_200 };
                        if idle_ms >= exit_idle_ms {
                            reason = "finished_idle";
                            break;
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok(ReflexOutcome {
                summary: format!(
                    "watch_lanes lanes={} cal={} hits={total_hits} (echo={echo_hits}, partner_rec={partner_recorded}, hit_y={hit_px}, snap={edge_snapped}) reason={reason} in {}ms",
                    states.len(),
                    lanes_calibrated,
                    started.elapsed().as_millis()
                ),
                actions_fired: total_hits,
                final_point: None,
            })
        })
        .await;
    bridge.abort();
    res
}
