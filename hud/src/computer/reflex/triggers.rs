//! 120 Hz ROI color/luma/change edge triggers (`hold_until`, `watch_triggers`).

use super::*;

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_hold_until(
    lease: &mut Lease,
    mode: &watch::Receiver<Mode>,
    app_audio: Option<&AppAudioListener>,
    key: &str,
    rect: [u16; 4],
    space: [u32; 2],
    cond_str: &str,
    duration_ms: u32,
    then_key: Option<&str>,
) -> Result<ReflexOutcome> {
    use dcc_cua_sdk::native::NativeAction;
    let chord = validate_safe_key(key)?;
    let main_key = chord.last().cloned().unwrap_or_else(|| key.to_owned());
    let then_chord = match then_key {
        Some(tk) => Some(validate_safe_key(tk)?),
        None => None,
    };
    let cond = VisualCondition::parse(cond_str)?;
    let (stop, bridge) = spawn_mode_cancel_bridge(mode);
    let stop_flag = Arc::clone(&stop);
    let max_dur = Duration::from_millis(u64::from(duration_ms.clamp(200, 15_000)));
    let audio_handle = app_audio.map(AppAudioListener::reflex_handle);
    let start_audio_ms = audio_handle.as_ref().map(|h| h.elapsed_ms()).unwrap_or(0);

    let res = lease
        .run_native_reflex(move |sess, overlay, hwnd| {
            let f0 = sess.grab_frame(80)?;
            let Some(v0) = BgraView::new(&f0.bgra, f0.width, f0.height) else {
                bail!("invalid frame buffer");
            };
            let roi_px = [
                map_coord(rect[0], space[0], f0.width),
                map_coord(rect[1], space[1], f0.height),
                map_coord(rect[2], space[0], f0.width),
                map_coord(rect[3], space[1], f0.height),
            ];
            let baseline = RoiBaseline::capture(&v0, roi_px);
            let mut sink = |ev: dcc_cua_sdk::native::TrajectoryEvent| {
                if let Some(ref ov) = overlay {
                    ov.on_trajectory(ev);
                }
            };
            let mut matched = cond.is_absolute_color() && baseline.matches(&v0, cond);
            let mut reason = if matched {
                "already_matched"
            } else {
                "timeout"
            };
            let started = Instant::now();

            if !matched {
                sess.execute(
                    &NativeAction::KeyDown {
                        key: main_key.clone(),
                    },
                    Some(&mut sink),
                )?;
                while started.elapsed() < max_dur {
                    if stop_flag.load(Ordering::Acquire) {
                        reason = "stopped";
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
                        && started.elapsed() >= Duration::from_millis(260)
                        && ah.new_speech_started_after(start_audio_ms.saturating_add(120))
                    {
                        reason = "new_speech";
                        break;
                    }
                    if let Ok(cf) = sess.grab_frame(8)
                        && let Some(cv) = BgraView::new(&cf.bgra, cf.width, cf.height)
                        && baseline.matches(&cv, cond)
                    {
                        matched = true;
                        reason = "matched";
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(3));
                }
                let _ = sess.execute(
                    &NativeAction::KeyUp {
                        key: main_key.clone(),
                    },
                    Some(&mut sink),
                );
            }

            let mut fired = 1usize;
            if matched
                && let Some(ref tc) = then_chord
                && !stop_flag.load(Ordering::Acquire)
            {
                std::thread::sleep(Duration::from_millis(22));
                let _ = sess.execute(
                    &NativeAction::Keypress {
                        keys: tc.clone(),
                        duration_ms: Some(30),
                    },
                    Some(&mut sink),
                );
                fired += 1;
            }
            Ok(ReflexOutcome {
                summary: format!(
                    "hold_until key={main_key} cond={} reason={reason} in {}ms then={:?}",
                    cond.as_str(),
                    started.elapsed().as_millis(),
                    then_chord
                ),
                actions_fired: fired,
                final_point: None,
            })
        })
        .await;
    bridge.abort();
    res
}

#[cfg(windows)]
pub(crate) async fn run_watch_triggers(
    lease: &mut Lease,
    mode: &watch::Receiver<Mode>,
    triggers: &[TriggerSpec],
    space: [u32; 2],
    duration_ms: u32,
    multi: bool,
) -> Result<ReflexOutcome> {
    use dcc_cua_sdk::native::NativeAction;
    ensure!(
        !triggers.is_empty() && triggers.len() <= 12,
        "invalid trigger count"
    );
    let mut compiled = Vec::with_capacity(triggers.len());
    for t in triggers {
        compiled.push((
            t.rect,
            validate_safe_key(&t.key)?,
            VisualCondition::parse(&t.cond)?,
        ));
    }
    let (stop, bridge) = spawn_mode_cancel_bridge(mode);
    let stop_flag = Arc::clone(&stop);
    let max_dur = Duration::from_millis(u64::from(duration_ms.clamp(400, 45_000)));

    let res = lease
        .run_native_reflex(move |sess, overlay, hwnd| {
            let f0 = sess.grab_frame(80)?;
            let Some(v0) = BgraView::new(&f0.bgra, f0.width, f0.height) else {
                bail!("invalid frame buffer");
            };
            type TriggerEntry = (
                RoiBaseline,
                Vec<String>,
                VisualCondition,
                bool,
                bool,
                u32,
                Option<Instant>,
            );
            let mut entries: Vec<TriggerEntry> = compiled
                .into_iter()
                .map(|(rect, chord, cond)| {
                    let px = [
                        map_coord(rect[0], space[0], f0.width),
                        map_coord(rect[1], space[1], f0.height),
                        map_coord(rect[2], space[0], f0.width),
                        map_coord(rect[3], space[1], f0.height),
                    ];
                    let base = RoiBaseline::capture(&v0, px);
                    // If a yellow "Ready / 准备" cue bar is active on Frame 0 while stray
                    // green pixels already sit inside a wide ROI, arm edge-triggered mode
                    // (`prev_on = true`, `skip_init = true`) instead of false-firing at t=0.
                    let init_on = base.matches(&v0, cond);
                    let init_yellow =
                        matches!(cond, VisualCondition::Green | VisualCondition::Cyan)
                            && base.matches(&v0, VisualCondition::Yellow);
                    let skip_init = init_on && init_yellow;
                    (base, chord, cond, skip_init, skip_init, 0, None)
                })
                .collect();

            let mut sink = |ev: dcc_cua_sdk::native::TrajectoryEvent| {
                if let Some(ref ov) = overlay {
                    ov.on_trajectory(ev);
                }
            };
            let started = Instant::now();
            let mut total_fired = 0usize;
            let mut last_global_check = Instant::now();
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
                        input_maybe_sent: total_fired > 0,
                    }
                    .into());
                }
                let cf = match sess.grab_frame(8) {
                    Ok(f) => f,
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(4));
                        continue;
                    }
                };
                if let Some(cv) = BgraView::new(&cf.bgra, cf.width, cf.height) {
                    for (base, chord, cond, prev_on, skip_init, fires, last_fire) in &mut entries {
                        if !multi && *fires > 0 {
                            continue;
                        }
                        let on = base.matches(&cv, *cond);
                        let rising = on
                            && (!*prev_on
                                || (cond.is_absolute_color() && *fires == 0 && !*skip_init));
                        let cooled =
                            last_fire.is_none_or(|t| t.elapsed() >= Duration::from_millis(260));
                        if rising && cooled {
                            let _ = sess.execute(
                                &NativeAction::Keypress {
                                    keys: chord.clone(),
                                    duration_ms: Some(25),
                                },
                                Some(&mut sink),
                            );
                            *fires += 1;
                            *last_fire = Some(Instant::now());
                            total_fired += 1;
                        }
                        *prev_on = on;
                    }
                    if !multi && entries.iter().all(|e| e.5 > 0) {
                        reason = "all_fired";
                        break;
                    }
                    if last_global_check.elapsed() >= Duration::from_millis(320) {
                        last_global_check = Instant::now();
                        if started.elapsed() >= Duration::from_millis(1200)
                            && v0.global_diff(&cv) >= 0.32
                        {
                            reason = "scene_changed";
                            break;
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok(ReflexOutcome {
                summary: format!(
                    "watch_triggers fired={total_fired} multi={multi} reason={reason} in {}ms",
                    started.elapsed().as_millis()
                ),
                actions_fired: total_fired,
                final_point: None,
            })
        })
        .await;
    bridge.abort();
    res
}
