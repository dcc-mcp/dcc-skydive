//! 100 Hz melodic motif matcher (`audio_watch`) and negation-safe speech trigger (`watch_speech`).

#[allow(unused_imports)]
use super::*;

#[cfg(windows)]
pub(crate) async fn run_audio_watch(
    lease: &mut Lease,
    mode: &watch::Receiver<Mode>,
    app_audio: Option<&AppAudioListener>,
    key: &str,
    motif_notes: u8,
    duration_ms: u32,
    replay_since_ms: u64,
) -> Result<ReflexOutcome> {
    use dcc_cua_sdk::native::NativeAction;
    let chord = validate_safe_key(key)?;
    let key_label = key.to_owned();
    let Some(listener) = app_audio else {
        bail!("audio_watch requires active speaker loopback listener");
    };
    let audio = listener.reflex_handle();
    let (stop, bridge) = spawn_mode_cancel_bridge(mode);
    let stop_flag = Arc::clone(&stop);
    let max_dur = Duration::from_millis(u64::from(duration_ms.clamp(2_000, 120_000)));

    let res = lease
        .run_native_reflex(move |sess, overlay, hwnd| {
            let f0 = sess.grab_frame(80).ok();
            let v0_dims = f0.as_ref().map(|f| (f.width, f.height));
            let mut matcher = MotifMatcher::new(usize::from(motif_notes), replay_since_ms);
            let mut cursor_ms = replay_since_ms;
            let mut last_speech_ms = audio.last_speech_ms();
            let mut last_note_wall = Instant::now();
            let mut last_visual_check = Instant::now();
            let mut sink = |ev: dcc_cua_sdk::native::TrajectoryEvent| {
                if let Some(ref ov) = overlay {
                    ov.on_trajectory(ev);
                }
            };

            // Replay any sample notes already heard right after the preceding Start click!
            for note in audio.notes_since(cursor_ms) {
                cursor_ms = cursor_ms.max(note.onset_ms);
                last_note_wall = Instant::now();
                let _ = matcher.push_note(note);
            }

            let started = Instant::now();
            let mut fired = 0usize;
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
                        input_maybe_sent: fired > 0,
                    }
                    .into());
                }
                let cur_speech = audio.last_speech_ms();
                if cur_speech > last_speech_ms {
                    last_speech_ms = cur_speech;
                    matcher.on_speech_interruption(cur_speech);
                }
                for note in audio.notes_since(cursor_ms) {
                    cursor_ms = cursor_ms.max(note.onset_ms);
                    last_note_wall = Instant::now();
                    if matcher.push_note(note) {
                        let _ = sess.execute(
                            &NativeAction::Keypress {
                                keys: chord.clone(),
                                duration_ms: Some(28),
                            },
                            Some(&mut sink),
                        );
                        fired += 1;
                    }
                }
                matcher.tick_silence(audio.elapsed_ms());

                // Exit early when level finishes (screen changed + 2.4 s quiet).
                if last_visual_check.elapsed() >= Duration::from_millis(280) {
                    last_visual_check = Instant::now();
                    if started.elapsed() >= Duration::from_millis(3000)
                        && last_note_wall.elapsed() >= Duration::from_millis(2400)
                        && let (Some(base), Some((bw, bh))) = (f0.as_ref(), v0_dims)
                        && let Ok(cf) = sess.grab_frame(10)
                        && let (Some(bv), Some(cv)) = (
                            BgraView::new(&base.bgra, bw, bh),
                            BgraView::new(&cf.bgra, cf.width, cf.height),
                        )
                        && bv.global_diff(&cv) >= 0.14
                    {
                        reason = "scene_finished";
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            Ok(ReflexOutcome {
                summary: format!(
                    "audio_watch key={key_label} motif={:?} hits={fired} reason={reason} in {}ms",
                    matcher.reference_intervals(),
                    started.elapsed().as_millis()
                ),
                actions_fired: fired,
                final_point: None,
            })
        })
        .await;
    bridge.abort();
    res
}

pub(crate) fn normalize_speech_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_space = true;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_alphanumeric() {
            out.push(lower);
            last_space = false;
        } else if lower.is_whitespace() && !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    out.trim().to_owned()
}

const NEGATION_SUFFIXES: &[&str] = &[
    "dont",
    "donot",
    "never",
    "not",
    "no",
    "别",       // i18n-allow
    "不要",     // i18n-allow
    "不用",     // i18n-allow
    "不能",     // i18n-allow
    "不必",     // i18n-allow
    "不停",     // i18n-allow
    "没叫你",   // i18n-allow
    "没有叫你", // i18n-allow
    "没让你",   // i18n-allow
    "没有让你", // i18n-allow
    "没喊你",   // i18n-allow
    "没有喊你", // i18n-allow
    "不是叫你", // i18n-allow
    "勿",       // i18n-allow
    "莫",       // i18n-allow
];

/// True when `haystack` contains at least one occurrence of `needle` that is
/// NOT immediately preceded by a universal negation prefix (`don't`, `not`,
/// `别`, `不要`, `没叫你`, etc.).
fn contains_unnegated(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(needle) {
        let abs = start + rel;
        let prefix = &haystack[..abs];
        let negated = NEGATION_SUFFIXES.iter().any(|neg| prefix.ends_with(neg));
        if !negated {
            return true;
        }
        let next_step = haystack[abs..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(1);
        start = abs + next_step;
    }
    false
}

fn expr_matches_normalized(norm_text: &str, expr: &str, guard_negations: bool) -> bool {
    if norm_text.is_empty() {
        return false;
    }
    let compact_text: String = norm_text.chars().filter(|c| !c.is_whitespace()).collect();
    for branch in expr.split('|') {
        let branch = branch.trim();
        if branch.is_empty() {
            continue;
        }
        let mut all_terms_hit = true;
        let mut term_count = 0usize;
        for term in branch.split('+') {
            let norm_term = normalize_speech_text(term);
            if norm_term.is_empty() {
                continue;
            }
            term_count += 1;
            let compact_term: String = norm_term.chars().filter(|c| !c.is_whitespace()).collect();
            let hit = if guard_negations {
                contains_unnegated(&compact_text, &compact_term)
            } else {
                norm_text.contains(&norm_term) || compact_text.contains(&compact_term)
            };
            if !hit {
                all_terms_hit = false;
                break;
            }
        }
        if term_count > 0 && all_terms_hit {
            return true;
        }
    }
    false
}

/// True when an in-progress partial utterance has already matched a prefix
/// term (e.g. the addressee in `"addressee+stop"`) of an `A+B` conjunction
/// without triggering `unless_expr`, signaling `watch_speech` to hold its next
/// periodic pulse briefly while listening for the rest of the sentence.
pub(crate) fn speech_has_pending_prefix(
    text: &str,
    match_expr: &str,
    unless_expr: Option<&str>,
) -> bool {
    let norm = normalize_speech_text(text);
    if norm.is_empty() {
        return false;
    }
    if let Some(neg) = unless_expr
        && expr_matches_normalized(&norm, neg, false)
    {
        return false;
    }
    let compact_text: String = norm.chars().filter(|c| !c.is_whitespace()).collect();
    for branch in match_expr.split('|') {
        let mut terms = branch
            .split('+')
            .map(normalize_speech_text)
            .filter(|t| !t.is_empty());
        let Some(first) = terms.next() else {
            continue;
        };
        if terms.next().is_none() {
            continue;
        }
        let compact_first: String = first.chars().filter(|c| !c.is_whitespace()).collect();
        if compact_first.chars().count() >= 2 && compact_text.contains(&compact_first) {
            return true;
        }
    }
    false
}

/// Evaluate a general `|` (OR) + `+` (AND) speech matching expression with
/// optional negation filter (`unless_expr`) and built-in English/CJK negation
/// prefix protection (`不要停`, `别停`, `没叫你停`, `don't stop`, `not stop`).
pub(crate) fn speech_matches_rule(text: &str, match_expr: &str, unless_expr: Option<&str>) -> bool {
    let norm = normalize_speech_text(text);
    if norm.is_empty() {
        return false;
    }
    if let Some(neg) = unless_expr
        && expr_matches_normalized(&norm, neg, false)
    {
        return false;
    }
    expr_matches_normalized(&norm, match_expr, true)
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_watch_speech(
    lease: &mut Lease,
    mode: &watch::Receiver<Mode>,
    app_audio: Option<&AppAudioListener>,
    pulse_key: Option<&str>,
    pulse_interval_ms: Option<u32>,
    then_key: Option<&str>,
    match_expr: &str,
    unless_expr: Option<&str>,
    duration_ms: u32,
    since_ms: u64,
) -> Result<ReflexOutcome> {
    use dcc_cua_sdk::native::NativeAction;
    let pulse_chord = match pulse_key {
        Some(k) => Some(validate_safe_key(k)?),
        None => None,
    };
    let then_chord = match then_key {
        Some(k) => Some(validate_safe_key(k)?),
        None => None,
    };
    ensure!(
        pulse_chord.is_some() || then_chord.is_some(),
        "watch_speech requires pulse=KEY:MS or then=KEY; for voice-switched moving cards/mosaic tasks click Start first, then call track_hold"
    );
    let pulse_every = Duration::from_millis(u64::from(
        pulse_interval_ms.unwrap_or(1_200).clamp(250, 10_000),
    ));
    let Some(listener) = app_audio else {
        bail!("watch_speech requires active speaker loopback listener");
    };
    let audio = listener.reflex_handle();
    let match_owned = match_expr.to_owned();
    let unless_owned = unless_expr.map(str::to_owned);
    let (stop, bridge) = spawn_mode_cancel_bridge(mode);
    let stop_flag = Arc::clone(&stop);
    let max_dur = Duration::from_millis(u64::from(duration_ms.clamp(2_000, 90_000)));

    let res = lease
        .run_native_reflex(move |sess, overlay, hwnd| {
            // Capture the scene-finish visual baseline AFTER 750 ms so a
            // preceding Start-button click transition never looks like an
            // end-of-round result screen.
            let mut f0: Option<dcc_cua_sdk::native::NativeCapturedFrame> = None;
            let mut sink = |ev: dcc_cua_sdk::native::TrajectoryEvent| {
                if let Some(ref ov) = overlay {
                    ov.on_trajectory(ev);
                }
            };
            let started = Instant::now();
            let mut last_pulse: Option<Instant> = None;
            let mut last_visual_check = Instant::now();
            let mut scene_diff_streak = 0u8;
            let mut pending_partial: Option<(u64, Instant)> = None;
            let mut pending_prefix: Option<(u64, Instant)> = None;
            let mut pulses_fired = 0usize;
            let mut trigger_fired = false;
            let mut matched_text = String::new();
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
                        input_maybe_sent: pulses_fired > 0 || trigger_fired,
                    }
                    .into());
                }

                // 1. Evaluate live streaming + finalized ASR utterances.
                let items = audio.transcript_snapshot_since(since_ms);
                let mut active_partial_hit: Option<(u64, String)> = None;
                let mut active_prefix_onset: Option<u64> = None;
                let mut confirmed_hit: Option<String> = None;
                for (onset_ms, _elapsed_ms, text, is_final) in items {
                    if speech_matches_rule(&text, &match_owned, unless_owned.as_deref()) {
                        if is_final {
                            confirmed_hit = Some(text);
                            break;
                        } else {
                            active_partial_hit = Some((onset_ms, text));
                        }
                    } else if !is_final
                        && speech_has_pending_prefix(&text, &match_owned, unless_owned.as_deref())
                    {
                        active_prefix_onset = Some(onset_ms);
                    }
                }

                if let Some(hit_text) = confirmed_hit {
                    matched_text = hit_text;
                    if let Some(ref chord) = then_chord {
                        let _ = sess.execute(
                            &NativeAction::Keypress {
                                keys: chord.clone(),
                                duration_ms: Some(28),
                            },
                            Some(&mut sink),
                        );
                        trigger_fired = true;
                    }
                    reason = "speech_matched_final";
                    break;
                }

                if let Some((onset_ms, partial_text)) = active_partial_hit {
                    match pending_partial {
                        Some((prev_onset, first_seen)) if prev_onset == onset_ms => {
                            if first_seen.elapsed() >= Duration::from_millis(60) {
                                matched_text = partial_text;
                                if let Some(ref chord) = then_chord {
                                    let _ = sess.execute(
                                        &NativeAction::Keypress {
                                            keys: chord.clone(),
                                            duration_ms: Some(28),
                                        },
                                        Some(&mut sink),
                                    );
                                    trigger_fired = true;
                                }
                                reason = "speech_matched_partial";
                                break;
                            }
                        }
                        _ => {
                            pending_partial = Some((onset_ms, Instant::now()));
                        }
                    }
                } else {
                    pending_partial = None;
                }

                let hold_for_prefix = match active_prefix_onset {
                    Some(onset_ms) => match pending_prefix {
                        Some((prev_onset, started_at)) if prev_onset == onset_ms => {
                            started_at.elapsed() < Duration::from_millis(1_350)
                        }
                        _ => {
                            pending_prefix = Some((onset_ms, Instant::now()));
                            true
                        }
                    },
                    None => {
                        pending_prefix = None;
                        false
                    }
                };

                // 2. Fire periodic discrete key pulse only when no candidate match or addressee prefix is streaming.
                if pending_partial.is_none()
                    && !hold_for_prefix
                    && let Some(ref p_chord) = pulse_chord
                    && last_pulse.is_none_or(|t| t.elapsed() >= pulse_every)
                {
                    let _ = sess.execute(
                        &NativeAction::Keypress {
                            keys: p_chord.clone(),
                            duration_ms: Some(24),
                        },
                        Some(&mut sink),
                    );
                    pulses_fired += 1;
                    last_pulse = Some(Instant::now());
                }

                // 3. Auto-exit cleanly when the active screen transitions to a sustained result overlay.
                if f0.is_none() && started.elapsed() >= Duration::from_millis(750) {
                    f0 = sess.grab_frame(20).ok();
                }
                if last_visual_check.elapsed() >= Duration::from_millis(380) {
                    last_visual_check = Instant::now();
                    if started.elapsed() >= Duration::from_millis(5_000)
                        && let Some(base) = f0.as_ref()
                        && let Ok(cf) = sess.grab_frame(10)
                        && let (Some(bv), Some(cv)) = (
                            BgraView::new(&base.bgra, base.width, base.height),
                            BgraView::new(&cf.bgra, cf.width, cf.height),
                        )
                    {
                        if bv.global_diff(&cv) >= 0.42 {
                            scene_diff_streak = scene_diff_streak.saturating_add(1);
                            if scene_diff_streak >= 2 {
                                let modal_f = cf.clone();
                                reason = "final_summary";
                                let wait_start = Instant::now();
                                while wait_start.elapsed() < Duration::from_millis(5_200) {
                                    if stop_flag.load(Ordering::Acquire) || sess.human_interrupted()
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
                                        std::thread::sleep(Duration::from_millis(300));
                                        reason = "next_level_ready";
                                        break;
                                    }
                                }
                                break;
                            }
                        } else {
                            scene_diff_streak = 0;
                        }
                    }
                }

                std::thread::sleep(Duration::from_millis(8));
            }

            // When `trigger_fired` just pressed the stop key (`then_chord`), wait
            // through the post-stop round result card (up to ~5.2s) until either the
            // next level opens or the final summary screen settles, preventing the
            // VLM from seeing the pre-modal frame and pressing the stop key a second
            // time on the newly started next level!
            if trigger_fired
                && matches!(reason, "speech_matched_final" | "speech_matched_partial")
                && !stop_flag.load(Ordering::Acquire)
                && !sess.human_interrupted()
            {
                let pre_stop_f = sess.grab_frame(24).ok();
                let mut modal_f: Option<dcc_cua_sdk::native::NativeCapturedFrame> = None;
                let settle_start = Instant::now();
                while settle_start.elapsed() < Duration::from_millis(5_800) {
                    if stop_flag.load(Ordering::Acquire) || sess.human_interrupted() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(95));
                    let Ok(nf) = sess.grab_frame(24) else {
                        continue;
                    };
                    let Some(nv) = BgraView::new(&nf.bgra, nf.width, nf.height) else {
                        continue;
                    };
                    if let Some(ref mf) = modal_f {
                        if let Some(mv) = BgraView::new(&mf.bgra, mf.width, mf.height)
                            && mv.global_diff(&nv) >= 0.18
                        {
                            std::thread::sleep(Duration::from_millis(320));
                            reason = "triggered_next_level_ready";
                            break;
                        }
                    } else if let Some(ref pf) = pre_stop_f
                        && let Some(pv) = BgraView::new(&pf.bgra, pf.width, pf.height)
                        && pv.global_diff(&nv) >= 0.28
                    {
                        modal_f = Some(nf);
                    }
                }
            }

            let action_note = if trigger_fired {
                "ALREADY_PRESSED_THEN_KEY (round settled; DO NOT press stop key again!)"
            } else {
                "no_stop_trigger"
            };
            Ok(ReflexOutcome {
                summary: format!(
                    "watch_speech {action_note} pulses={pulses_fired} triggered={trigger_fired} matched=\"{}\" reason={reason} in {}ms",
                    crate::diag::preview(&matched_text, 48),
                    started.elapsed().as_millis()
                ),
                actions_fired: pulses_fired + usize::from(trigger_fired),
                final_point: None,
            })
        })
        .await;
    bridge.abort();
    res
}
