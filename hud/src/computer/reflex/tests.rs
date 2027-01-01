//! Unit tests for pure visual, lane, capsule-accent, rail, and speech reflex primitives.

use super::*;

fn make_bgra(w: u32, h: u32, bg: [u8; 3]) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for px in buf.as_chunks_mut::<4>().0 {
        px[0] = bg[2];
        px[1] = bg[1];
        px[2] = bg[0];
        px[3] = 255;
    }
    buf
}

fn fill_rect(buf: &mut [u8], w: u32, h: u32, rect: [i32; 4], rgb: [u8; 3]) {
    for y in rect[1].max(0)..=rect[3].min(h as i32 - 1) {
        for x in rect[0].max(0)..=rect[2].min(w as i32 - 1) {
            let off = ((y as u32 * w + x as u32) * 4) as usize;
            buf[off] = rgb[2];
            buf[off + 1] = rgb[1];
            buf[off + 2] = rgb[0];
            buf[off + 3] = 255;
        }
    }
}

#[test]
fn visual_condition_distinguishes_cyan_play_now_from_yellow_ready_and_green_align() {
    let (w, h) = (200, 120);
    let base_buf = make_bgra(w, h, [20, 15, 10]);
    let v0 = BgraView::new(&base_buf, w, h).unwrap();
    let base = RoiBaseline::capture(&v0, [40, 20, 160, 80]);

    // Yellow "Ready" bar (#ffda8b) -> Yellow true, Cyan false!
    let mut yellow_buf = base_buf.clone();
    fill_rect(&mut yellow_buf, w, h, [50, 30, 150, 70], [255, 218, 139]);
    let vy = BgraView::new(&yellow_buf, w, h).unwrap();
    assert!(base.matches(&vy, VisualCondition::Yellow));
    assert!(!base.matches(&vy, VisualCondition::Cyan));

    // Mint-cyan "Play now" bar (#a4f6de) -> Cyan true, Yellow false!
    let mut cyan_buf = base_buf.clone();
    fill_rect(&mut cyan_buf, w, h, [50, 30, 150, 70], [164, 246, 222]);
    let vc = BgraView::new(&cyan_buf, w, h).unwrap();
    assert!(base.matches(&vc, VisualCondition::Cyan));
    assert!(!base.matches(&vc, VisualCondition::Yellow));

    // Green alignment crosshair -> Green true!
    let mut green_buf = base_buf.clone();
    fill_rect(&mut green_buf, w, h, [80, 40, 120, 65], [40, 215, 95]);
    let vg = BgraView::new(&green_buf, w, h).unwrap();
    assert!(base.matches(&vg, VisualCondition::Green));
}

#[test]
fn momentum_tracker_tracks_crossing_identical_objects_along_parabolic_arc() {
    let (w, h) = (320, 200);
    let bg = [30, 40, 60];
    let cup_rgb = [220, 80, 60];

    // Object A starts at (60, 100) moving right via upper arc (y dips to 60);
    // Identical Object B starts at (240, 100) moving left via lower arc (y goes to 140).
    let render = |t: f32| -> Vec<u8> {
        let mut buf = make_bgra(w, h, bg);
        let ax = (60.0 + 180.0 * t).round() as i32;
        let ay = (100.0 - 44.0 * (std::f32::consts::PI * t).sin()).round() as i32;
        let bx = (240.0 - 180.0 * t).round() as i32;
        let by = (100.0 + 44.0 * (std::f32::consts::PI * t).sin()).round() as i32;
        fill_rect(
            &mut buf,
            w,
            h,
            [ax - 16, ay - 18, ax + 16, ay + 18],
            cup_rgb,
        );
        fill_rect(
            &mut buf,
            w,
            h,
            [bx - 16, by - 18, bx + 16, by + 18],
            cup_rgb,
        );
        buf
    };

    let mut prev = render(0.0);
    let v0 = BgraView::new(&prev, w, h).unwrap();
    let tpl = SparseTemplate::capture_patch(&v0, 60, 100, 14, 2);
    let mut tracker = MomentumTracker::new(60, 100, tpl);

    for step in 1..=20 {
        let t = step as f32 / 20.0;
        let cur = render(t);
        let pv = BgraView::new(&prev, w, h).unwrap();
        let cv = BgraView::new(&cur, w, h).unwrap();
        tracker.update(&pv, &cv, 0.016, false);
        prev = cur;
    }
    assert!(
        (tracker.x - 240.0).abs() <= 6.0 && (tracker.y - 100.0).abs() <= 6.0,
        "expected final ~(240,100), got ({:.1},{:.1})",
        tracker.x,
        tracker.y
    );
}

#[test]
fn self_calibrating_collar_tracks_moving_card_under_opaque_mosaic_overlay() {
    let (w, h) = (500, 260);
    let bg = [20, 48, 66];
    let card_outer = [228, 222, 254];
    let card_inner = [255, 253, 246];
    let mosaic_col = [55, 69, 95];

    let render = |card_x: i32, card_y: i32, mask_pos: Option<(i32, i32)>| -> Vec<u8> {
        let mut buf = make_bgra(w, h, bg);
        // 244×96 card centered slightly above y
        fill_rect(
            &mut buf,
            w,
            h,
            [card_x - 122, card_y - 57, card_x + 122, card_y + 39],
            card_outer,
        );
        fill_rect(
            &mut buf,
            w,
            h,
            [card_x - 82, card_y - 19, card_x + 82, card_y + 19],
            card_inner,
        );
        if let Some((mx, my)) = mask_pos {
            // Opaque 224×70 mosaic centered on cursor
            fill_rect(
                &mut buf,
                w,
                h,
                [mx - 112, my - 35, mx + 112, my + 35],
                mosaic_col,
            );
        }
        buf
    };

    let f0 = render(180, 140, None);
    let f1 = render(180, 140, Some((180, 140)));
    let v0 = BgraView::new(&f0, w, h).unwrap();
    let v1 = BgraView::new(&f1, w, h).unwrap();
    let ov_rel = detect_cursor_overlay_rel(&v0, &v1, 180, 140).expect("overlay detected");
    let tpl = SparseTemplate::capture_collar(&v0, 180, 140, ov_rel);
    let mut tracker = MomentumTracker::new(180, 140, tpl);

    let mut prev = f1;
    for step in 1..=20 {
        let cx = 180 + step * 7;
        let cur = render(
            cx,
            140,
            Some((tracker.x.round() as i32, tracker.y.round() as i32)),
        );
        let pv = BgraView::new(&prev, w, h).unwrap();
        let cv = BgraView::new(&cur, w, h).unwrap();
        tracker.update(&pv, &cv, 0.016, true);
        prev = cur;
    }
    assert!(
        (tracker.x - 320.0).abs() <= 10.0,
        "collar tracker should follow occluded card to x=320, got x={:.1}",
        tracker.x
    );
}

#[test]
fn lane_classifier_separates_partner_gold_player_cyan_and_echo_lavender() {
    let bg = [18, 10, 32];
    assert_eq!(classify_lane_pixel([20, 12, 34], bg), LaneSignal::Idle);
    assert_eq!(
        classify_lane_pixel([255, 195, 95], bg),
        LaneSignal::PartnerWarm
    );
    assert_eq!(
        classify_lane_pixel([143, 246, 255], bg),
        LaneSignal::PlayerCool
    );
    assert_eq!(
        classify_lane_pixel([194, 107, 255], bg),
        LaneSignal::PlayerCool
    );
    assert_eq!(classify_lane_pixel([105, 78, 132], bg), LaneSignal::EchoBar);
}

#[test]
fn speech_rule_matcher_handles_english_cjk_conjunctions_and_negations() {
    let match_expr = "nova+stop|诺瓦+停|请你停|请停止|现在停"; // i18n-allow
    let unless_expr = "dont|don't|not|keep|别停|不要停|没叫你停|继续"; // i18n-allow
    assert!(speech_matches_rule(
        "Nova, please stop printing!",
        match_expr,
        Some(unless_expr)
    ));
    assert!(speech_matches_rule(
        "诺瓦，现在停下来！", // i18n-allow
        match_expr,
        Some(unless_expr)
    ));
    // Distractors containing "stop" or wrong addressee must NEVER match.
    assert!(!speech_matches_rule(
        "Nova, don't stop. Keep printing.",
        match_expr,
        Some(unless_expr)
    ));
    assert!(!speech_matches_rule(
        "Sam, please stop now!",
        match_expr,
        Some(unless_expr)
    ));
    assert!(!speech_matches_rule(
        "诺瓦，别停，继续打印！", // i18n-allow
        match_expr,
        Some(unless_expr)
    ));
    // Built-in universal negation prefix guard rejects bare "停"/"stop" even without `unless`.
    assert!(!speech_matches_rule("不要停继续", "停", None)); // i18n-allow
    assert!(!speech_matches_rule("助手别停", "停", None)); // i18n-allow
    assert!(!speech_matches_rule("没有叫你停", "停", None)); // i18n-allow
    assert!(!speech_matches_rule("Nova, don't stop", "stop", None));
    assert!(speech_matches_rule("助手，请停一下", "停", None)); // i18n-allow
    assert!(speech_has_pending_prefix(
        "助手马上",
        "助手+停",
        Some("别停|同事")
    )); // i18n-allow
    assert!(!speech_has_pending_prefix(
        "同事马上",
        "助手+停",
        Some("别停|同事")
    )); // i18n-allow
    assert!(!speech_has_pending_prefix(
        "助手别停",
        "助手+停",
        Some("别停|同事")
    )); // i18n-allow
}

#[test]
fn thin_green_crosshair_triggers_visual_condition_without_background_false_positives() {
    let (w, h) = (160, 160);
    let base_buf = make_bgra(w, h, [28, 32, 38]);
    let v0 = BgraView::new(&base_buf, w, h).unwrap();
    let base = RoiBaseline::capture(&v0, [20, 20, 140, 140]);
    assert!(!base.matches(&v0, VisualCondition::Green));

    // Thin 4px-thick #34d399 crosshair (~2.5% of ROI pixels) must match.
    let mut cross = base_buf.clone();
    fill_rect(&mut cross, w, h, [62, 78, 98, 82], [52, 211, 153]);
    fill_rect(&mut cross, w, h, [78, 62, 82, 98], [52, 211, 153]);
    let vc = BgraView::new(&cross, w, h).unwrap();
    assert!(base.matches(&vc, VisualCondition::Green));
}

#[test]
fn sparse_template_relocate_snaps_onto_displaced_object() {
    let (w, h) = (360, 260);
    let mut frame0 = make_bgra(w, h, [22, 58, 38]);
    fill_rect(&mut frame0, w, h, [100, 60, 148, 108], [210, 72, 48]);
    let v0 = BgraView::new(&frame0, w, h).unwrap();
    let seed = SparseTemplate::capture_patch(&v0, 124, 84, 24, 4);

    // Simulate object dropping 64px vertically and drifting 42px right during VLM inference.
    let mut frame1 = make_bgra(w, h, [22, 58, 38]);
    fill_rect(&mut frame1, w, h, [142, 124, 190, 172], [210, 72, 48]);
    let v1 = BgraView::new(&frame1, w, h).unwrap();
    let (rx, ry, _) = seed
        .relocate_in(&v1, 124, 84, 120, 120)
        .expect("should relocate displaced object");
    assert!((rx - 166).abs() <= 4, "expected x~166, got {rx}");
    assert!((ry - 148).abs() <= 4, "expected y~148, got {ry}");
}

#[test]
fn think_history_replay_tracks_object_across_vlm_latency() {
    let (w, h) = (1200u32, 800u32);
    let t0 = Instant::now();
    let mut history = Vec::new();
    // Simulate 40 frames (~1.32s of VLM inference): object drops 150px vertically,
    // then swaps horizontally along a parabolic arc from x=300 to x=900.
    for i in 0..=40u32 {
        let mut buf = make_bgra(w, h, [20, 62, 42]);
        let (cx, cy) = if i <= 10 {
            (300i32, 240 + (i as i32) * 15)
        } else {
            let u = (i - 10) as f32 / 30.0;
            let x = (300.0 + 600.0 * u).round() as i32;
            let y = (390.0 - 110.0 * (std::f32::consts::PI * u).sin()).round() as i32;
            (x, y)
        };
        // Draw decoy stationary cup at x=600, y=390.
        fill_rect(&mut buf, w, h, [560, 350, 640, 430], [215, 65, 45]);
        // Draw tracked red cup with bright rim.
        fill_rect(
            &mut buf,
            w,
            h,
            [cx - 40, cy - 40, cx + 40, cy + 40],
            [215, 65, 45],
        );
        fill_rect(
            &mut buf,
            w,
            h,
            [cx - 24, cy - 44, cx + 24, cy - 30],
            [245, 200, 90],
        );
        history.push(ThinkReplayFrame::from_bgra_downsampled(
            t0 + Duration::from_millis(u64::from(i) * 33),
            w,
            h,
            &buf,
        ));
    }
    let est = replay_think_history(&history, 300, 240, w, h, false).expect("replay estimate");
    assert!((est.x - 900).abs() <= 18, "expected x~900, got {}", est.x);
    assert!((est.y - 390).abs() <= 18, "expected y~390, got {}", est.y);
    assert!(est.travel_full >= 650.0, "travel={}", est.travel_full);
}

#[test]
fn large_roi_detects_thin_2px_green_crosshair_and_single_object_reveal() {
    // Large inset viewport (380x280) with a thin 2px emerald crosshair must match Green.
    let (w, h) = (400u32, 300u32);
    let base_buf = make_bgra(w, h, [32, 38, 46]);
    let v0 = BgraView::new(&base_buf, w, h).unwrap();
    let base = RoiBaseline::capture(&v0, [10, 10, 390, 290]);
    assert!(!base.matches(&v0, VisualCondition::Green));

    let mut cross = base_buf.clone();
    fill_rect(&mut cross, w, h, [160, 149, 240, 151], [52, 211, 153]);
    fill_rect(&mut cross, w, h, [199, 110, 201, 190], [52, 211, 153]);
    let vc = BgraView::new(&cross, w, h).unwrap();
    assert!(base.matches(&vc, VisualCondition::Green));

    // Single-object reveal detector isolates 1 lifted cup column out of 3 cups.
    let (bw, bh) = (900u32, 600u32);
    let mut rest = make_bgra(bw, bh, [18, 62, 44]);
    for cx in [220, 450, 680] {
        fill_rect(
            &mut rest,
            bw,
            bh,
            [cx - 42, 310, cx + 42, 400],
            [210, 58, 42],
        );
    }
    let mut reveal = rest.clone();
    // Lift middle cup up by 120px and expose bright ball beneath.
    fill_rect(&mut reveal, bw, bh, [408, 310, 492, 400], [18, 62, 44]);
    fill_rect(&mut reveal, bw, bh, [408, 190, 492, 280], [210, 58, 42]);
    fill_rect(&mut reveal, bw, bh, [432, 345, 468, 381], [248, 224, 130]);
    let vr = BgraView::new(&rest, bw, bh).unwrap();
    let vc2 = BgraView::new(&reveal, bw, bh).unwrap();
    let (rx, hits, _) =
        detect_single_object_reveal(&vr, &vc2).expect("detect single object reveal");
    assert!((rx - 450).abs() <= 16, "expected rx~450, got {rx} ({hits})");
    let ty = foreground_vertical_center(&vr, rx);
    assert!((ty - 355).abs() <= 12, "expected table_y~355, got {ty}");
}

#[test]
fn voice_hold_directive_and_bright_bar_edge_detector_work_accurately() {
    // 1. Streaming ASR 2-char partials and release phrases switch targets cleanly.
    let labels = vec![
        "电话号码".to_owned(), // i18n-allow
        "收件地址".to_owned(), // i18n-allow
        "验证码".to_owned(),   // i18n-allow
    ];
    let u1 = vec![(1000, 1400, "请遮住地址".to_owned(), false)]; // i18n-allow
    assert_eq!(
        match_voice_hold_directive(&u1, &labels, Some("都可以|放行")), // i18n-allow
        Some((1000, VoiceHoldDirective::Hold(1)))
    );
    let u2 = vec![
        (1000, 1400, "请遮住地址".to_owned(), true), // i18n-allow
        (4200, 4500, "验证码".to_owned(), false),    // i18n-allow
    ];
    assert_eq!(
        match_voice_hold_directive(&u2, &labels, Some("都可以|放行")), // i18n-allow
        Some((4200, VoiceHoldDirective::Hold(2)))
    );
    let u3 = vec![
        (4200, 4500, "验证码".to_owned(), true),      // i18n-allow
        (7100, 7400, "都可以播了".to_owned(), false), // i18n-allow
    ];
    assert_eq!(
        match_voice_hold_directive(&u3, &labels, Some("都可以播了")), // i18n-allow
        Some((7100, VoiceHoldDirective::Release))
    );
    // Custom release phrase must STILL match universal release synonyms & 3-char partials!
    let u4 = vec![(8100, 8400, "全部放行".to_owned(), false)]; // i18n-allow
    assert_eq!(
        match_voice_hold_directive(&u4, &labels, Some("都可以播了")), // i18n-allow
        Some((8100, VoiceHoldDirective::Release))
    );
    let u5 = vec![(9100, 9300, "可以播".to_owned(), false)]; // i18n-allow
    assert_eq!(
        match_voice_hold_directive(&u5, &labels, Some("都可以播了")), // i18n-allow
        Some((9100, VoiceHoldDirective::Release))
    );

    // 2. Bright receptor/keyboard top-edge detector snaps even when hint_y lands 40px inside keys,
    //    and horizontal geometry calibration recovers all 17 piano keys from cramped VLM hints!
    let (w, h) = (1000u32, 700u32);
    let mut buf = make_bgra(w, h, [32, 18, 52]);
    // Draw 10 white keys across x=100..900 (80px each, 2px dark seams) at y=480..620.
    fill_rect(&mut buf, w, h, [100, 480, 900, 620], [244, 242, 236]);
    for i in 1..10 {
        let sx = 100 + i * 80;
        fill_rect(&mut buf, w, h, [sx - 1, 480, sx + 1, 620], [95, 92, 100]);
    }
    // Draw 7 upper black keys at gaps 0,1,3,4,5,7,8.
    for gap in [0, 1, 3, 4, 5, 7, 8] {
        let seam = 100 + (gap + 1) * 80;
        fill_rect(
            &mut buf,
            w,
            h,
            [seam - 16, 480, seam + 16, 558],
            [22, 20, 28],
        );
    }
    let view = BgraView::new(&buf, w, h).unwrap();
    let lane_xs = vec![430, 460, 490, 520, 550, 580, 610];
    let edge = detect_bright_bar_top_edge(&view, &lane_xs, 520).expect("edge snapped");
    assert!((edge - 480).abs() <= 2, "expected edge~480, got {edge}");
    let cramped_vlm: Vec<(i32, Vec<String>)> = ["A", "S", "D", "F", "G", "H", "J"]
        .into_iter()
        .enumerate()
        .map(|(i, k)| (430 + i as i32 * 30, vec![k.to_owned()]))
        .collect();
    let cal = calibrate_bright_bar_lanes(&view, edge, &cramped_vlm).expect("calibrated 17 keys");
    assert_eq!(
        cal.len(),
        17,
        "expected 10 white + 7 black keys, got {}",
        cal.len()
    );
    assert!((cal[0].0 - 140).abs() <= 3 && cal[0].1.is_some() && cal[0].2 == vec!["A"]);
    assert!((cal[1].0 - 180).abs() <= 3 && cal[1].1.is_some() && cal[1].2 == vec!["W"]);
    assert!(
        (cal[16].0 - 860).abs() <= 3 && cal[16].1.is_some() && cal[16].2 == vec!["Semicolon"],
        "expected Semicolon at ~860, got {:?}",
        cal[16]
    );
    assert!(is_key_lit_gold([252, 207, 101]));
    assert!(is_key_lit_gold([255, 192, 60]));
    assert!(!is_key_lit_gold([237, 232, 221]));
    assert!(!is_key_lit_gold([240, 240, 240]));
    assert!(!is_key_lit_gold([120, 235, 255]));

    // 3. Capsule accent color extractor & occluded bbox center + monotonic SmoothRail1D!
    let (cw, ch) = (800u32, 500u32);
    let mut cbuf = make_bgra(cw, ch, [18, 22, 34]);
    // Lavender outer pill centered at (250, 200), PLUS pink decoy on same row at (620, 200).
    fill_rect(&mut cbuf, cw, ch, [145, 162, 355, 238], [224, 216, 248]);
    fill_rect(&mut cbuf, cw, ch, [165, 182, 335, 222], [248, 248, 250]);
    fill_rect(&mut cbuf, cw, ch, [520, 162, 720, 238], [248, 216, 224]);
    let cview = BgraView::new(&cbuf, cw, ch).unwrap();
    let accent = sample_capsule_accent(&cview, 250, 200).expect("extracted lavender rim");
    assert!(
        rgb_l1(accent, [224, 216, 248]) <= 15,
        "unexpected accent {accent:?}"
    );
    // Now cover 85% of the lavender card with an opaque gray mosaic [155, 172, 345, 228]!
    fill_rect(&mut cbuf, cw, ch, [155, 172, 345, 228], [72, 74, 84]);
    let occ_view = BgraView::new(&cbuf, cw, ch).unwrap();
    let all_acc = vec![Some(accent), Some([248, 208, 152]), Some([152, 232, 208])];
    let (ocx, ocy) =
        locate_accent_bbox_center(&occ_view, accent, &all_acc, 0, 60, 460).expect("occluded bbox");
    assert!(
        (ocx - 250).abs() <= 8 && (ocy - 200).abs() <= 8,
        "expected ~(250,200) under mosaic, got ({ocx},{ocy})"
    );

    // SmoothRail1D suppresses +/-8px measurement jitter into strictly monotonic motion!
    let mut rail = SmoothRail1D::new(100);
    let mut prev_out = 100;
    for step_i in 1..=30 {
        let true_x = 100.0 + (step_i as f32) * 3.0;
        let noisy = true_x + if step_i % 2 == 0 { 8.0 } else { -8.0 };
        if let Some(nx) = rail.step(noisy, 0.016, 16, 780) {
            assert!(nx >= prev_out, "rail reversed from {prev_out} to {nx}!");
            prev_out = nx;
        }
    }
    assert!(prev_out >= 155, "rail did not advance smoothly: {prev_out}");

    // Discrete lane snapper locks single-rim +/-37px occluded centroids to exact lane center
    // AND follows L4/L5 row swaps cleanly without sticking at mid-air offsets!
    let mut lanes = Vec::new();
    assert_eq!(snap_vertical_to_lanes(224, 68, false, 224, &mut lanes), 224);
    assert_eq!(snap_vertical_to_lanes(359, 68, false, 359, &mut lanes), 359);
    assert_eq!(snap_vertical_to_lanes(496, 68, false, 496, &mut lanes), 496);
    assert_eq!(lanes, vec![224, 359, 496]);
    // Top rim alone (187) and bottom rim alone (261) while held on Row 01 BOTH lock to 224!
    assert_eq!(snap_vertical_to_lanes(187, 14, true, 224, &mut lanes), 224);
    assert_eq!(snap_vertical_to_lanes(261, 14, true, 224, &mut lanes), 224);
    // Smooth row swap to Row 02 (even when one rim is occluded at 322) snaps cleanly to 359!
    assert_eq!(snap_vertical_to_lanes(322, 14, true, 224, &mut lanes), 359);

    // Dull olive background foliage inside a wide cue ROI must NOT false-trigger Green,
    // whereas luminous mint-green active cue bars MUST trigger Green.
    let mut foil_buf = make_bgra(400, 240, [34, 28, 22]);
    fill_rect(&mut foil_buf, 400, 240, [185, 162, 215, 185], [95, 148, 82]);
    let v_foil = BgraView::new(&foil_buf, 400, 240).unwrap();
    let cue_base = RoiBaseline::capture(&v_foil, [100, 120, 300, 188]);
    assert!(!cue_base.matches(&v_foil, VisualCondition::Green));
    fill_rect(
        &mut foil_buf,
        400,
        240,
        [130, 128, 270, 142],
        [164, 246, 222],
    );
    let v_cue = BgraView::new(&foil_buf, 400, 240).unwrap();
    assert!(cue_base.matches(&v_cue, VisualCondition::Green));

    // `foreground_table_row_y` locks onto the resting cup row (~355) even when 1 of 3 cups is lifted!
    let (tw, th) = (900u32, 600u32);
    let mut lifted_board = make_bgra(tw, th, [18, 62, 44]);
    fill_rect(
        &mut lifted_board,
        tw,
        th,
        [178, 190, 262, 280],
        [210, 58, 42],
    ); // lifted cup 1
    fill_rect(
        &mut lifted_board,
        tw,
        th,
        [408, 310, 492, 400],
        [210, 58, 42],
    ); // resting cup 2
    fill_rect(
        &mut lifted_board,
        tw,
        th,
        [638, 310, 722, 400],
        [210, 58, 42],
    ); // resting cup 3
    let v_board = BgraView::new(&lifted_board, tw, th).unwrap();
    let row_y = foreground_table_row_y(&v_board).expect("resting table row detected");
    assert!(
        (row_y - 355).abs() <= 12,
        "expected resting row ~355, got {row_y}"
    );
}
