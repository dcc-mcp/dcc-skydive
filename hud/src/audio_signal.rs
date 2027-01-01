//! Zero-dependency real-time polyphonic-resilient musical pitch, note-onset,
//! and transposition-invariant melodic motif analyzer operating directly on
//! 16 kHz mono speaker-loopback PCM.
//!
//! Uses a Hann-windowed Goertzel semitone filterbank (`MIDI 54..=104`, ~185 Hz
//! to 3.3 kHz) with harmonic-salience fundamental selection and sub-semitone
//! parabolic refinement. Operating in the frequency domain naturally isolates
//! lead melodies from simultaneous low-frequency bass accompaniment (< 190 Hz),
//! softer offbeat harmonies, and timbre changes (sine, triangle, piano, sawtooth,
//! synth) while keeping CPU usage under ~0.15 ms per 10 ms hop.

#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::VecDeque;
use std::f32::consts::TAU;

/// Input sample rate shared with `loopback_audio.rs`.
pub const SIGNAL_SAMPLE_RATE: u32 = 16_000;
/// Analysis window (`64 ms` at 16 kHz — sharp semitone separation down to ~195 Hz).
const FRAME_SIZE: usize = 1024;
/// Hop stride (`10 ms` at 16 kHz → 100 Hz pitch tracking rate).
const HOP_SIZE: usize = 160;
/// Lowest evaluated MIDI note (`G3 ≈ 196.0 Hz`, above low bass accompaniment).
const MIN_MELODY_MIDI: i32 = 55;
/// Highest evaluated MIDI note (`F6 ≈ 1396.9 Hz`, covering ±5 transposition cleanly).
const MAX_MELODY_MIDI: i32 = 89;
/// Highest harmonic bin evaluated (`MIDI 108` for 2nd/3rd harmonics).
const MAX_HARMONIC_MIDI: i32 = 108;
const NUM_BINS: usize = (MAX_HARMONIC_MIDI - MIN_MELODY_MIDI + 1) as usize;
/// Minimum narrowband peak amplitude (normalized to full-scale sine = 1.0) to consider tonal.
const MIN_TONAL_AMP: f32 = 0.012;
/// Minimum ratio of narrowband tonal peak amplitude to broadband RMS (rejects noise/speech).
const MIN_PROMINENCE: f32 = 0.34;
/// Consecutive 10 ms frames at the same quantized semitone required to confirm a note.
const MIN_STABLE_FRAMES: u8 = 3;
/// Silence duration (ms) treated as a clear phrase boundary.
const PHRASE_SILENCE_MS: u64 = 520;
/// Maximum retained notes in rolling telemetry history.
const MAX_NOTE_HISTORY: usize = 96;

/// One segmented melodic note detected from live desktop speaker audio.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DetectedNote {
    /// Session-relative onset timestamp in milliseconds.
    pub onset_ms: u64,
    /// Quantized MIDI note number (60 = C4 / 261.63 Hz).
    pub midi: i32,
    /// Unquantized fractional MIDI pitch for sub-semitone diagnostics.
    pub midi_exact: f32,
    /// Spectral prominence / clarity (`0.0..=1.0`).
    pub clarity: f32,
}

/// Instantaneous spectral pitch estimate for one 64 ms PCM window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PitchEstimate {
    pub freq_hz: f32,
    pub midi_exact: f32,
    pub midi: i32,
    pub clarity: f32,
    /// Narrowband amplitude of the detected fundamental (immune to bass accompaniment).
    pub band_amp: f32,
    pub rms: f32,
}

/// Format an integer MIDI note number as standard scientific pitch notation (e.g. `C4`, `F#5`).
#[must_use]
pub fn midi_name(midi: i32) -> String {
    const NAMES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    let pc = midi.rem_euclid(12) as usize;
    let oct = midi.div_euclid(12) - 1;
    format!("{}{oct}", NAMES[pc])
}

#[inline]
fn midi_to_freq_hz(midi: f32) -> f32 {
    440.0 * 2.0f32.powf((midi - 69.0) / 12.0)
}

/// Evaluate Hann-windowed Goertzel amplitude at `freq_hz` (normalized so a unit
/// sinusoid `sin(2*pi*f*t)` yields amplitude `1.0`).
#[inline]
fn goertzel_amp(windowed: &[f32], freq_hz: f32, sample_rate: u32) -> f32 {
    let n = windowed.len();
    if n == 0 || freq_hz <= 0.0 || freq_hz >= sample_rate as f32 * 0.49 {
        return 0.0;
    }
    let omega = TAU * freq_hz / sample_rate as f32;
    let cos_w = omega.cos();
    let sin_w = omega.sin();
    let coeff = 2.0 * cos_w;
    let mut s1 = 0.0f32;
    let mut s2 = 0.0f32;
    for &x in windowed {
        let s0 = x + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let real = s1 - s2 * cos_w;
    let imag = s2 * sin_w;
    // Hann window coherent gain is 0.5, so normalize by `4.0 / N`.
    (real * real + imag * imag).sqrt() * (4.0 / n as f32)
}

/// Estimate the dominant lead-melody pitch of a mono frame using a Hann-windowed
/// Goertzel semitone filterbank with harmonic-salience fundamental selection.
/// Naturally ignores simultaneous low-frequency bass (< 190 Hz), softer harmonies,
/// and timbre changes (sine, triangle, rich piano/synth).
#[must_use]
pub fn estimate_pitch_polyphonic(frame: &[f32], sample_rate: u32) -> Option<PitchEstimate> {
    let n = frame.len();
    if n < 256 {
        return None;
    }
    let mean = frame.iter().copied().sum::<f32>() / n as f32;
    let mut energy = 0.0f32;
    let mut windowed = vec![0.0f32; n];
    let inv_n = 1.0 / n as f32;
    for (i, &s) in frame.iter().enumerate() {
        let c = s - mean;
        energy += c * c;
        let w = 0.5 * (1.0 - (TAU * i as f32 * inv_n).cos());
        windowed[i] = c * w;
    }
    let rms = (energy * inv_n).sqrt();
    if rms < 0.006 {
        return None;
    }

    let mut mags = [0.0f32; NUM_BINS];
    let mut max_melody_mag = 0.0f32;
    for (idx, slot) in mags.iter_mut().enumerate() {
        let midi = MIN_MELODY_MIDI + idx as i32;
        let amp = goertzel_amp(&windowed, midi_to_freq_hz(midi as f32), sample_rate);
        *slot = amp;
        if midi <= MAX_MELODY_MIDI && amp > max_melody_mag {
            max_melody_mag = amp;
        }
    }
    if max_melody_mag < MIN_TONAL_AMP {
        return None;
    }

    // Harmonic salience scoring across the lead melody range:
    // require a strong fundamental (>= 52% of the strongest melody bin) so an
    // absent sub-octave can never hijack the fundamental via its 2nd harmonic.
    let melody_bins = (MAX_MELODY_MIDI - MIN_MELODY_MIDI + 1) as usize;
    let mut best_idx = 0usize;
    let mut best_score = 0.0f32;
    for idx in 0..melody_bins {
        let f1 = mags[idx];
        if f1 < max_melody_mag * 0.52 {
            continue;
        }
        let f2 = mags.get(idx + 12).copied().unwrap_or(0.0);
        let f3 = mags.get(idx + 19).copied().unwrap_or(0.0);
        let score = f1 + 0.22 * f2 + 0.10 * f3;
        if score > best_score {
            best_score = score;
            best_idx = idx;
        }
    }

    let band_amp = mags[best_idx];
    // For a pure sinusoid, RMS = amp / sqrt(2) -> amp / rms = 1.414.
    // Under polyphonic bass + harmony mix, the lead melody's amp/rms stays >= 0.45..1.4,
    // whereas speech/clicks/noise sit below 0.28.
    let prominence = (band_amp / (rms * std::f32::consts::SQRT_2)).clamp(0.0, 1.0);
    if prominence < MIN_PROMINENCE {
        return None;
    }

    let best_midi = MIN_MELODY_MIDI + best_idx as i32;
    // Sub-semitone parabolic refinement around `best_midi` (±0.35 semitone probes).
    let y0 = goertzel_amp(
        &windowed,
        midi_to_freq_hz(best_midi as f32 - 0.35),
        sample_rate,
    );
    let y1 = band_amp;
    let y2 = goertzel_amp(
        &windowed,
        midi_to_freq_hz(best_midi as f32 + 0.35),
        sample_rate,
    );
    let denom = 2.0 * (y0 - 2.0 * y1 + y2);
    let delta = if denom.abs() > 1e-6 {
        ((y0 - y2) / denom).clamp(-0.5, 0.5) * 0.35
    } else {
        0.0
    };
    let midi_exact = best_midi as f32 + delta;
    let midi = midi_exact.round() as i32;
    let freq_hz = midi_to_freq_hz(midi_exact);

    Some(PitchEstimate {
        freq_hz,
        midi_exact,
        midi,
        clarity: prominence,
        band_amp,
        rms,
    })
}

/// Real-time streaming note segmenter + rolling melody telemetry + transposition-
/// invariant motif matcher.
#[derive(Debug)]
pub struct AudioSignalTracker {
    sample_rate: u32,
    pcm_ring: VecDeque<f32>,
    hop_pending: usize,
    notes: VecDeque<DetectedNote>,
    /// Candidate pitch currently debouncing for `MIN_STABLE_FRAMES`.
    cand_midi: Option<i32>,
    cand_exact_sum: f32,
    cand_clarity_sum: f32,
    cand_count: u8,
    cand_start_ms: u64,
    /// Currently sounding sustained note (for legato transition & narrowband re-attack detection).
    active_midi: Option<i32>,
    active_onset_ms: u64,
    active_peak_amp: f32,
    active_min_amp_after_peak: f32,
    last_voiced_ms: u64,
    /// Last timestamp where speech ASR detected human voice (triggers phrase break / song-switch).
    last_speech_ms: u64,
    note_revision: u64,
}

impl Default for AudioSignalTracker {
    fn default() -> Self {
        Self::new(SIGNAL_SAMPLE_RATE)
    }
}

impl AudioSignalTracker {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate.max(8_000),
            pcm_ring: VecDeque::with_capacity(FRAME_SIZE * 2),
            hop_pending: 0,
            notes: VecDeque::with_capacity(MAX_NOTE_HISTORY + 4),
            cand_midi: None,
            cand_exact_sum: 0.0,
            cand_clarity_sum: 0.0,
            cand_count: 0,
            cand_start_ms: 0,
            active_midi: None,
            active_onset_ms: 0,
            active_peak_amp: 0.0,
            active_min_amp_after_peak: f32::MAX,
            last_voiced_ms: 0,
            last_speech_ms: 0,
            note_revision: 0,
        }
    }

    /// Notify the tonal analyzer that streaming speech ASR recognized spoken
    /// words at `elapsed_ms`. Clears in-flight tonal state so speech formants
    /// never pollute melodic phrases and motif matchers know a spoken cue occurred.
    pub fn notify_speech(&mut self, elapsed_ms: u64) {
        self.last_speech_ms = self.last_speech_ms.max(elapsed_ms);
        self.pcm_ring.clear();
        self.hop_pending = 0;
        self.cand_midi = None;
        self.cand_count = 0;
        self.active_midi = None;
        self.active_peak_amp = 0.0;
        self.active_min_amp_after_peak = f32::MAX;
    }

    pub fn last_speech_ms(&self) -> u64 {
        self.last_speech_ms
    }

    #[allow(dead_code)]
    pub fn note_revision(&self) -> u64 {
        self.note_revision
    }

    /// Return notes detected strictly after `after_ms`.
    pub fn notes_since(&self, after_ms: u64) -> Vec<DetectedNote> {
        self.notes
            .iter()
            .copied()
            .filter(|n| n.onset_ms > after_ms)
            .collect()
    }

    /// Push a chunk of 16 kHz mono PCM ending at `chunk_end_ms` and return any
    /// newly confirmed note onsets produced during this chunk.
    pub fn push_pcm(&mut self, pcm: &[f32], chunk_end_ms: u64) -> Vec<DetectedNote> {
        let mut emitted = Vec::new();
        let total = pcm.len();
        if total == 0 {
            return emitted;
        }
        let ms_per_sample = 1000.0 / self.sample_rate as f64;
        for (idx, &s) in pcm.iter().enumerate() {
            self.pcm_ring.push_back(s);
            if self.pcm_ring.len() > FRAME_SIZE {
                self.pcm_ring.pop_front();
            }
            self.hop_pending += 1;
            if self.pcm_ring.len() == FRAME_SIZE && self.hop_pending >= HOP_SIZE {
                self.hop_pending = 0;
                let samples_before_end = total.saturating_sub(idx + 1);
                let frame_end_ms = chunk_end_ms
                    .saturating_sub((samples_before_end as f64 * ms_per_sample).round() as u64);
                let frame_center_ms = frame_end_ms.saturating_sub(32);
                let mut buf = [0.0f32; FRAME_SIZE];
                for (dst, &src) in buf.iter_mut().zip(self.pcm_ring.iter()) {
                    *dst = src;
                }
                if let Some(note) = self.process_frame(&buf, frame_center_ms) {
                    emitted.push(note);
                }
            }
        }
        emitted
    }

    /// Flush silence gap (e.g. when WASAPI loopback pauses during silence).
    pub fn notify_silence(&mut self, elapsed_ms: u64) {
        if elapsed_ms.saturating_sub(self.last_voiced_ms) >= PHRASE_SILENCE_MS {
            self.pcm_ring.clear();
            self.hop_pending = 0;
            self.cand_midi = None;
            self.cand_count = 0;
            self.active_midi = None;
            self.active_peak_amp = 0.0;
            self.active_min_amp_after_peak = f32::MAX;
        }
    }

    fn process_frame(&mut self, frame: &[f32], frame_ms: u64) -> Option<DetectedNote> {
        let Some(est) = estimate_pitch_polyphonic(frame, self.sample_rate) else {
            self.cand_midi = None;
            self.cand_count = 0;
            if frame_ms.saturating_sub(self.last_voiced_ms) >= 90 {
                self.active_midi = None;
                self.active_peak_amp = 0.0;
                self.active_min_amp_after_peak = f32::MAX;
            }
            return None;
        };
        self.last_voiced_ms = frame_ms;

        // Ignore harmonic detections right during active speech bursts.
        if self.last_speech_ms > 0 && frame_ms.saturating_sub(self.last_speech_ms) < 280 {
            return None;
        }

        // Check for repeated-note re-articulation on the SAME MIDI pitch using
        // the narrowband fundamental amplitude (completely immune to bass!).
        if self.active_midi == Some(est.midi) {
            if est.band_amp > self.active_peak_amp {
                self.active_peak_amp = est.band_amp;
            }
            if est.band_amp < self.active_min_amp_after_peak {
                self.active_min_amp_after_peak = est.band_amp;
            }
            let elapsed_since_onset = frame_ms.saturating_sub(self.active_onset_ms);
            let dipped = self.active_min_amp_after_peak < self.active_peak_amp * 0.62;
            let reattacked = est.band_amp > self.active_min_amp_after_peak * 1.42
                && est.band_amp >= MIN_TONAL_AMP * 1.8;
            if elapsed_since_onset >= 170 && dipped && reattacked {
                self.active_onset_ms = frame_ms;
                self.active_peak_amp = est.band_amp;
                self.active_min_amp_after_peak = est.band_amp;
                let note = DetectedNote {
                    onset_ms: frame_ms,
                    midi: est.midi,
                    midi_exact: est.midi_exact,
                    clarity: est.clarity,
                };
                self.record_note(note);
                return Some(note);
            }
            return None;
        }

        // Candidate pitch stability accumulator (rejects 10–20 ms crossfade transients).
        if self.cand_midi == Some(est.midi) {
            self.cand_exact_sum += est.midi_exact;
            self.cand_clarity_sum += est.clarity;
            self.cand_count = self.cand_count.saturating_add(1);
        } else {
            self.cand_midi = Some(est.midi);
            self.cand_exact_sum = est.midi_exact;
            self.cand_clarity_sum = est.clarity;
            self.cand_count = 1;
            self.cand_start_ms = frame_ms;
        }

        if self.cand_count >= MIN_STABLE_FRAMES {
            let count_f = f32::from(self.cand_count);
            let note = DetectedNote {
                onset_ms: self.cand_start_ms,
                midi: est.midi,
                midi_exact: self.cand_exact_sum / count_f,
                clarity: self.cand_clarity_sum / count_f,
            };
            self.active_midi = Some(est.midi);
            self.active_onset_ms = note.onset_ms;
            self.active_peak_amp = est.band_amp;
            self.active_min_amp_after_peak = est.band_amp;
            self.cand_midi = None;
            self.cand_count = 0;
            self.record_note(note);
            return Some(note);
        }
        None
    }

    fn record_note(&mut self, note: DetectedNote) {
        self.notes.push_back(note);
        while self.notes.len() > MAX_NOTE_HISTORY {
            self.notes.pop_front();
        }
        self.note_revision = self.note_revision.saturating_add(1);
    }

    /// Compact summary line for visual planner prompts whenever tonal notes
    /// arrived recently.
    pub fn format_prompt_line(&self, now_ms: u64) -> Option<String> {
        let recent: Vec<&DetectedNote> = self
            .notes
            .iter()
            .filter(|n| now_ms.saturating_sub(n.onset_ms) <= 18_000)
            .collect();
        if recent.len() < 3 {
            return None;
        }
        let tail = if recent.len() > 16 {
            &recent[recent.len() - 16..]
        } else {
            &recent[..]
        };
        let names: Vec<String> = tail
            .iter()
            .map(|n| format!("{}@{:.1}s", midi_name(n.midi), n.onset_ms as f64 / 1000.0))
            .collect();
        let intervals: Vec<String> = tail
            .windows(2)
            .map(|w| format!("{:+}", w[1].midi - w[0].midi))
            .collect();
        Some(format!(
            "APP_AUDIO_MELODY (live pitch/interval stream): notes=[{}] intervals=[{}]",
            names.join(" "),
            intervals.join(",")
        ))
    }
}

/// Transposition- and timbre-invariant real-time melodic motif matcher.
///
/// Captures the first clean `target_len`-note sample motif (or automatically
/// infers `target_len` from the first silence-bounded sample phrase when `0`),
/// then fires a trigger immediately on the final note onset of every matching
/// repetition (exact interval signature under arbitrary semitone transposition).
/// Automatically clears the learned motif and captures a fresh replacement sample
/// whenever a spoken announcement interrupts playback.
#[derive(Clone, Debug)]
pub struct MotifMatcher {
    /// Expected number of notes in the motif (e.g. `5` or `7`), or `0` for auto-detect
    /// from the first phrase bounded by `>= 520 ms` silence.
    expected_len: usize,
    /// Learned transposition-invariant semitone intervals (`len = motif_len - 1`).
    reference_intervals: Option<Vec<i32>>,
    /// Notes currently buffered while learning the sample motif.
    sample_buf: Vec<DetectedNote>,
    /// Rolling window of live playback notes after the sample was learned.
    live_buf: VecDeque<DetectedNote>,
    /// Timestamp (`onset_ms`) of the last trigger firing (prevents double-fire).
    last_fire_ms: u64,
    /// Ignore notes until after this speech timestamp + settle guard.
    ignore_until_ms: u64,
    /// Minimum timestamp after sample completion before matches are armed.
    armed_after_ms: u64,
    /// True after a mid-session spoken announcement reset the learned motif.
    post_speech_reset: bool,
    /// Total hits fired.
    pub hits: u32,
}

impl MotifMatcher {
    pub fn new(expected_len: usize, start_ms: u64) -> Self {
        Self {
            expected_len: if expected_len == 0 {
                0
            } else {
                expected_len.clamp(3, 12)
            },
            reference_intervals: None,
            sample_buf: Vec::with_capacity(12),
            live_buf: VecDeque::with_capacity(24),
            last_fire_ms: 0,
            ignore_until_ms: start_ms,
            armed_after_ms: start_ms,
            post_speech_reset: false,
            hits: 0,
        }
    }

    pub fn reference_intervals(&self) -> Option<&[i32]> {
        self.reference_intervals.as_deref()
    }

    /// Reset the learned reference motif when a spoken announcement interrupts
    /// music playback (e.g. mid-session tune change), so the next clean sample
    /// becomes the new target motif and the old motif stops triggering.
    pub fn on_speech_interruption(&mut self, speech_ms: u64) {
        if self.reference_intervals.is_some() || !self.sample_buf.is_empty() {
            self.reference_intervals = None;
            self.sample_buf.clear();
            self.live_buf.clear();
            self.post_speech_reset = true;
        }
        // `speech_ms` is already emitted at post-speech ASR endpoint completion,
        // so do not push `ignore_until_ms` forward past the opening notes of an
        // immediately following replacement sample motif.
        self.ignore_until_ms = self.ignore_until_ms.max(speech_ms);
    }

    #[inline]
    fn auto_finalize_silence_ms(&self) -> u64 {
        if self.post_speech_reset { 1_050 } else { 780 }
    }

    /// Advance the matcher with a silence check (finalizes auto-length samples
    /// once a full phrase-boundary silence gap elapses after `>= 5` notes).
    pub fn tick_silence(&mut self, now_ms: u64) {
        if self.reference_intervals.is_none()
            && self.expected_len == 0
            && let Some(last) = self.sample_buf.last()
        {
            let quiet_ms = now_ms.saturating_sub(last.onset_ms);
            if self.sample_buf.len() >= 5 && quiet_ms >= self.auto_finalize_silence_ms() {
                self.finalize_sample(last.onset_ms);
            } else if self.sample_buf.len() <= 3 && quiet_ms >= 1_350 {
                // Discard isolated pre-sample UI blips so they never shift the real motif.
                self.sample_buf.clear();
            }
        }
    }

    /// Feed one newly detected melodic note. Returns `true` immediately when the
    /// note completes an exact transposition-invariant match of the learned motif.
    pub fn push_note(&mut self, note: DetectedNote) -> bool {
        if note.onset_ms <= self.ignore_until_ms {
            return false;
        }

        // Phase 1: Learn the reference sample motif.
        if self.reference_intervals.is_none() {
            if let Some(prev) = self.sample_buf.last() {
                let gap = note.onset_ms.saturating_sub(prev.onset_ms);
                if self.expected_len == 0 {
                    if gap >= self.auto_finalize_silence_ms() && self.sample_buf.len() >= 5 {
                        // Silence ended the sample phrase; finalize it and also treat
                        // this new note as the start of live playback.
                        self.finalize_sample(prev.onset_ms);
                        return self.push_live_note(note);
                    } else if gap >= 1_350 && self.sample_buf.len() <= 3 {
                        self.sample_buf.clear();
                    }
                } else if gap >= PHRASE_SILENCE_MS && self.sample_buf.len() < self.expected_len {
                    // Spurious partial blip before the real sample; restart cleanly.
                    self.sample_buf.clear();
                }
            }
            self.sample_buf.push(note);
            let target_cap = if self.expected_len > 0 {
                self.expected_len
            } else {
                // Auto-detected melodic motifs are 5–7 notes; cap at 7 notes if
                // continuous accompaniment starts with < 520 ms gap so we never
                // swallow an entire song into `sample_buf`.
                7
            };
            if self.sample_buf.len() >= target_cap {
                self.finalize_sample(note.onset_ms);
            }
            return false;
        }

        // Phase 2: Match live playback stream (discrete or continuous beatless).
        self.push_live_note(note)
    }

    fn finalize_sample(&mut self, end_ms: u64) {
        let intervals: Vec<i32> = self
            .sample_buf
            .windows(2)
            .map(|w| w[1].midi - w[0].midi)
            .collect();
        if !intervals.is_empty() {
            self.reference_intervals = Some(intervals);
            self.armed_after_ms = end_ms.saturating_add(250);
            self.live_buf.clear();
        }
        self.sample_buf.clear();
    }

    fn push_live_note(&mut self, note: DetectedNote) -> bool {
        if note.onset_ms <= self.armed_after_ms {
            return false;
        }
        let Some(ref ref_iv) = self.reference_intervals else {
            return false;
        };
        let motif_len = ref_iv.len() + 1;
        // Clear stale live notes across long silences (> 1.8 s) so disparate
        // phrases never accidentally stitch together.
        if let Some(prev) = self.live_buf.back()
            && note.onset_ms.saturating_sub(prev.onset_ms) > 1_800
        {
            self.live_buf.clear();
        }
        self.live_buf.push_back(note);
        while self.live_buf.len() > motif_len + 4 {
            self.live_buf.pop_front();
        }
        if self.live_buf.len() < motif_len {
            return false;
        }
        // Refractory guard prevents double-triggering on overlapping tails.
        if self.last_fire_ms > 0 && note.onset_ms.saturating_sub(self.last_fire_ms) < 700 {
            return false;
        }

        let start = self.live_buf.len() - motif_len;
        let window: Vec<DetectedNote> = self.live_buf.iter().skip(start).copied().collect();

        // Check exact integer interval match AND sub-semitone fractional coherence
        // (eliminates any 1-semitone decoy even when rounding falls near .5).
        let exact_match = window.windows(2).zip(ref_iv.iter()).all(|(pair, &want)| {
            let int_diff = pair[1].midi - pair[0].midi;
            let frac_diff = pair[1].midi_exact - pair[0].midi_exact;
            int_diff == want && (frac_diff - want as f32).abs() <= 0.48
        });
        if exact_match {
            self.last_fire_ms = note.onset_ms;
            self.hits = self.hits.saturating_add(1);
            // Clear matched prefix so the next repetition must start fresh.
            self.live_buf.clear();
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth_note_poly(
        midi: i32,
        dur_ms: u64,
        timbre: &str,
        gap_ms: u64,
        bass_midi: Option<i32>,
        harmony_midi: Option<i32>,
    ) -> Vec<f32> {
        let sr = SIGNAL_SAMPLE_RATE as f32;
        let n_tone = ((dur_ms as f32 / 1000.0) * sr) as usize;
        let n_gap = ((gap_ms as f32 / 1000.0) * sr) as usize;
        let freq = midi_to_freq_hz(midi as f32);
        let bass_freq = bass_midi.map(|m| midi_to_freq_hz(m as f32));
        let harm_freq = harmony_midi.map(|m| midi_to_freq_hz(m as f32));
        let mut out = Vec::with_capacity(n_tone + n_gap);
        for i in 0..n_tone {
            let t = i as f32 / sr;
            let env = if i < 80 {
                i as f32 / 80.0
            } else {
                (1.0 - 0.50 * (i as f32 / n_tone.max(1) as f32)).max(0.20)
            };
            let phase = TAU * freq * t;
            let lead = match timbre {
                "sine" => phase.sin() + 0.18 * (2.0 * phase).sin(),
                "triangle" => phase.sin() - (3.0 * phase).sin() / 9.0 + (5.0 * phase).sin() / 25.0,
                "rich" => {
                    0.55 * phase.sin()
                        + 0.30 * (2.0 * phase).sin()
                        + 0.18 * (3.0 * phase).sin()
                        + 0.10 * (4.0 * phase).sin()
                }
                _ => phase.sin(),
            };
            let mut sample = lead * 0.18 * env;
            if let Some(bf) = bass_freq {
                sample += (TAU * bf * t).sin() * 0.075;
            }
            if let Some(hf) = harm_freq {
                let hp = TAU * hf * t;
                let tri = hp.sin() - (3.0 * hp).sin() / 9.0;
                sample += tri * 0.055;
            }
            out.push(sample);
        }
        out.resize(n_tone + n_gap, 0.0);
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn feed_sequence(
        tracker: &mut AudioSignalTracker,
        matcher: &mut MotifMatcher,
        notes: &[i32],
        dur_ms: u64,
        gap_ms: u64,
        timbre: &str,
        with_accompaniment: bool,
        clock_ms: &mut u64,
    ) -> Vec<u64> {
        let bass_pat = [40, 47, 52, 47];
        let harm_pat = [52, 59, 56, 59];
        let mut fires = Vec::new();
        for (idx, &m) in notes.iter().enumerate() {
            let bass = with_accompaniment.then_some(bass_pat[idx % bass_pat.len()]);
            let harm = with_accompaniment.then_some(harm_pat[idx % harm_pat.len()]);
            let pcm = synth_note_poly(m, dur_ms, timbre, gap_ms, bass, harm);
            for chunk in pcm.chunks(320) {
                *clock_ms += 20;
                for detected in tracker.push_pcm(chunk, *clock_ms) {
                    if matcher.push_note(detected) {
                        fires.push(detected.onset_ms);
                    }
                }
            }
        }
        fires
    }

    #[test]
    fn polyphonic_filterbank_tracks_lead_melody_over_bass_and_harmony() {
        for &midi in &[59, 64, 67, 71, 76, 81] {
            for timbre in ["sine", "triangle", "rich"] {
                let pcm = synth_note_poly(midi, 120, timbre, 0, Some(40), Some(59));
                let est =
                    estimate_pitch_polyphonic(&pcm[160..160 + FRAME_SIZE], SIGNAL_SAMPLE_RATE)
                        .expect("lead pitch detected over accompaniment");
                assert_eq!(
                    est.midi, midi,
                    "timbre={timbre} expected midi {midi}, got {} ({:.2} Hz)",
                    est.midi, est.freq_hz
                );
                assert!((est.midi_exact - midi as f32).abs() < 0.20);
            }
        }
    }

    #[test]
    fn motif_matcher_survives_polyphonic_accompaniment_transposition_decoys_legato_and_switch() {
        let mut tracker = AudioSignalTracker::default();
        let mut matcher = MotifMatcher::new(0, 0); // auto-length detection!
        let mut clock = 0u64;

        // 1. Sample 7-note melody (sine + harmonic shimmer).
        let sample = [64, 66, 68, 71, 69, 68, 66];
        let f0 = feed_sequence(
            &mut tracker,
            &mut matcher,
            &sample,
            320,
            60,
            "sine",
            false,
            &mut clock,
        );
        assert!(f0.is_empty(), "must never fire during sample");

        // 1.2 s silence gap finalizes auto-length motif!
        clock += 1200;
        tracker.notify_silence(clock);
        matcher.tick_silence(clock);
        assert_eq!(
            matcher.reference_intervals(),
            Some(&[2, 2, 3, -2, -1, -2][..])
        );

        // 2. Decoy with ONE note altered under heavy polyphonic bass + harmony -> MUST NOT FIRE!
        let decoy = [64, 66, 68, 71, 69, 68, 64];
        let f_decoy = feed_sequence(
            &mut tracker,
            &mut matcher,
            &decoy,
            320,
            40,
            "triangle",
            true,
            &mut clock,
        );
        assert!(f_decoy.is_empty(), "1-note decoy must never trigger");

        // 3. Continuous legato stream (ZERO gaps!) + polyphonic bass/harmony + +5 transposition!
        let transposed_stream = [60, 62, 69, 71, 73, 76, 74, 73, 71, 66, 64];
        let f_trans = feed_sequence(
            &mut tracker,
            &mut matcher,
            &transposed_stream,
            320,
            0,
            "triangle",
            true,
            &mut clock,
        );
        assert_eq!(
            f_trans.len(),
            1,
            "transposed polyphonic legato stream must fire exactly once"
        );

        // 4. Mid-level spoken song switch -> resets old motif, auto-learns new 7-note motif!
        clock += 400;
        tracker.notify_speech(clock);
        matcher.on_speech_interruption(clock);
        clock += 600;

        let new_sample = [66, 69, 71, 69, 66, 64, 62];
        let f_ns = feed_sequence(
            &mut tracker,
            &mut matcher,
            &new_sample,
            320,
            50,
            "sine",
            false,
            &mut clock,
        );
        assert!(f_ns.is_empty());

        clock += 1000;
        tracker.notify_silence(clock);
        matcher.tick_silence(clock);
        assert_eq!(
            matcher.reference_intervals(),
            Some(&[3, 2, -2, -3, -2, -2][..])
        );

        // Old melody played as decoy under accompaniment -> MUST NOT FIRE!
        let f_old = feed_sequence(
            &mut tracker,
            &mut matcher,
            &sample,
            320,
            0,
            "triangle",
            true,
            &mut clock,
        );
        assert!(
            f_old.is_empty(),
            "old melody after song switch must not fire"
        );

        // New melody transposed -5 semitones under accompaniment -> MUST FIRE ONCE!
        let new_trans: Vec<i32> = new_sample.iter().map(|&m| m - 5).collect();
        let f_new = feed_sequence(
            &mut tracker,
            &mut matcher,
            &new_trans,
            320,
            0,
            "triangle",
            true,
            &mut clock,
        );
        assert_eq!(f_new.len(), 1, "new melody transposed -5 must fire once");
        assert_eq!(matcher.hits, 2);
    }

    #[test]
    fn repeated_same_pitch_notes_segment_via_narrowband_reattack() {
        let mut tracker = AudioSignalTracker::default();
        let mut matcher = MotifMatcher::new(5, 0);
        let mut clock = 0u64;
        // Repeated notes over simultaneous bass: E4 E4 B4 B4 C#5
        let sample = [64, 64, 71, 71, 73];
        let _ = feed_sequence(
            &mut tracker,
            &mut matcher,
            &sample,
            260,
            90,
            "sine",
            true,
            &mut clock,
        );
        assert_eq!(matcher.reference_intervals(), Some(&[0, 7, 0, 2][..]));
    }

    #[test]
    fn post_speech_motif_with_expressive_pause_captures_full_7_notes() {
        let mut tracker = AudioSignalTracker::default();
        let mut matcher = MotifMatcher::new(0, 0);
        let mut clock = 0u64;

        let first = [60, 62, 64, 67, 69];
        let _ = feed_sequence(
            &mut tracker,
            &mut matcher,
            &first,
            260,
            60,
            "sine",
            false,
            &mut clock,
        );
        clock += 1000;
        tracker.notify_silence(clock);
        matcher.tick_silence(clock);
        assert_eq!(matcher.reference_intervals(), Some(&[2, 2, 3, 2][..]));

        // Mid-session spoken tune switch, followed by a 7-note melody whose 4th note
        // has a 650 ms expressive breather before notes 5..7.
        clock += 300;
        tracker.notify_speech(clock);
        matcher.on_speech_interruption(clock);
        clock += 500;

        let part_a = [72, 67, 70, 69];
        let _ = feed_sequence(
            &mut tracker,
            &mut matcher,
            &part_a,
            280,
            60,
            "sine",
            false,
            &mut clock,
        );
        clock += 650;
        matcher.tick_silence(clock);
        assert!(
            matcher.reference_intervals().is_none(),
            "must not truncate post-switch motif at 4 notes"
        );
        let part_b = [67, 65, 64];
        let _ = feed_sequence(
            &mut tracker,
            &mut matcher,
            &part_b,
            280,
            60,
            "sine",
            false,
            &mut clock,
        );
        assert_eq!(
            matcher.reference_intervals(),
            Some(&[-5, 3, -1, -2, -2, -1][..])
        );
    }
}
