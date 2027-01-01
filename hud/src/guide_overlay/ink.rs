//! Vector glyph stroke handwriting engine, Beer-Lambert physical-nib brush marks,
//! and CJK display-width line wrapping for GuideKit desktop overlays.

use super::*;

/// Display width in half-width units (ASCII/Latin = 1, CJK/wide = 2) for clean
/// wrapping inside GuideKit's `Mark::Reply` card without horizontal clipping.
pub(super) fn char_display_units(ch: char) -> usize {
    if ch.is_ascii() { 1 } else { 2 }
}

/// Wrap arbitrary UTF-8 (CJK + English) reply text into at most `max_lines`
/// clean display lines (GuideKit `Mark::Reply` schema allows up to 6 lines).
pub(crate) fn wrap_reply_lines(text: &str, max_units: usize, max_lines: usize) -> Vec<String> {
    let max_units = max_units.max(8);
    let max_lines = max_lines.clamp(1, REPLY_MAX_LINES);
    let mut lines: Vec<String> = Vec::new();
    let mut truncated = false;

    for raw_para in text.replace("\r\n", "\n").split('\n') {
        let para = raw_para.trim();
        if para.is_empty() {
            continue;
        }
        if lines.len() >= max_lines {
            truncated = true;
            break;
        }
        let mut cur = String::new();
        let mut units = 0usize;
        for ch in para.chars() {
            if ch.is_control() {
                continue;
            }
            let w = char_display_units(ch);
            if units + w > max_units && !cur.is_empty() {
                if lines.len() >= max_lines {
                    truncated = true;
                    break;
                }
                lines.push(cur.trim_end().to_owned());
                cur.clear();
                units = 0;
                if lines.len() >= max_lines {
                    truncated = true;
                    break;
                }
                if ch == ' ' {
                    continue;
                }
            }
            cur.push(ch);
            units += w;
        }
        if truncated {
            break;
        }
        let tail = cur.trim();
        if !tail.is_empty() {
            if lines.len() >= max_lines {
                truncated = true;
                break;
            }
            lines.push(tail.to_owned());
        }
    }

    if truncated && let Some(last) = lines.last_mut() {
        let mut trimmed = last.trim_end_matches(['…', '.', ' ']).to_owned();
        if trimmed.chars().count() > 2 {
            trimmed.pop();
        }
        trimmed.push('…');
        *last = trimmed;
    }
    lines
}

pub(super) fn push_ink_stroke(
    marks: &mut Vec<Mark>,
    id_prefix: &str,
    pts: &[Point],
    width: f32,
    is_accent: bool,
    speed_px_per_sec: f32,
) {
    if pts.len() < 2 {
        return;
    }
    // Vivid coral-magenta `#FF3B5C` has high contrast against BOTH dark studio
    // themes AND pure white pages; cyan-teal `#00D4FF` adds a crisp underline accent.
    let ink_color = if is_accent { "#00D4FF" } else { "#FF3B5C" };
    marks.push(Mark::Brush {
        id: format!("{id_prefix}_fg"),
        points: pts.to_vec(),
        width: Some(width),
        color: Some(ink_color.into()),
        opacity: 0.98,
        cap: StrokeCap::Round,
        join: StrokeJoin::Round,
        width_model: BrushWidthModel::PhysicalNib,
        nib: BrushNib::FeltPen,
        seed: None,
        speed: Some(speed_px_per_sec),
    });
}

pub(super) fn build_handwriting_marks(strokes: &[Vec<Point>]) -> Vec<Mark> {
    let mut marks = Vec::with_capacity(strokes.len());
    let total = strokes.len();
    // Scale stroke speed smoothly so even 10-letter words finish writing in ~1.5s
    // via GuideKit's native 60fps sequential Beer-Lambert ink playback.
    let letter_speed = (1650.0 + (total as f32) * 90.0).clamp(1650.0, 3200.0);
    for (idx, stroke) in strokes.iter().enumerate() {
        let is_under = idx + 1 == total && total >= 2;
        push_ink_stroke(
            &mut marks,
            &format!("hw_{idx}"),
            stroke,
            if is_under { 7.5 } else { 10.5 },
            is_under,
            if is_under {
                letter_speed * 1.25
            } else {
                letter_speed
            },
        );
    }
    marks
}

pub(super) fn densify_polyline(pts: &[Point], max_step_px: f32) -> Vec<Point> {
    if pts.len() < 2 {
        return pts.to_vec();
    }
    let mut out = Vec::with_capacity(pts.len() * 4);
    out.push(pts[0]);
    for pair in pts.windows(2) {
        let a = pair[0];
        let b = pair[1];
        let dist = (b.x - a.x).hypot(b.y - a.y);
        let steps = (dist / max_step_px).ceil().max(1.0) as usize;
        for s in 1..=steps {
            let t = s as f32 / steps as f32;
            out.push(Point {
                x: a.x + (b.x - a.x) * t,
                y: a.y + (b.y - a.y) * t,
            });
        }
    }
    out
}

pub(super) fn build_underline_swoosh(x0: f32, x1: f32, y: f32) -> Vec<Point> {
    let span = (x1 - x0).max(80.0);
    let raw = [
        Point { x: x0, y: y + 4.0 },
        Point {
            x: x0 + span * 0.25,
            y: y - 3.5,
        },
        Point {
            x: x0 + span * 0.55,
            y: y - 1.5,
        },
        Point {
            x: x0 + span * 0.85,
            y: y + 2.0,
        },
        Point { x: x1, y: y - 4.0 },
    ];
    densify_polyline(&raw, 6.0)
}

pub(super) type GlyphStroke = &'static [(f32, f32)];

pub(super) fn glyph_strokes(ch: char) -> (f32, &'static [GlyphStroke]) {
    match ch.to_ascii_uppercase() {
        ' ' => (0.58, &[]),
        'A' => (
            0.90,
            &[
                &[
                    (0.10, 0.96),
                    (0.30, 0.48),
                    (0.48, 0.04),
                    (0.68, 0.48),
                    (0.88, 0.96),
                ],
                &[(0.24, 0.62), (0.50, 0.60), (0.74, 0.62)],
            ],
        ),
        'B' => (
            0.86,
            &[
                &[(0.14, 0.04), (0.12, 0.50), (0.12, 0.96)],
                &[
                    (0.14, 0.06),
                    (0.56, 0.05),
                    (0.76, 0.14),
                    (0.78, 0.30),
                    (0.64, 0.45),
                    (0.16, 0.48),
                    (0.66, 0.50),
                    (0.84, 0.64),
                    (0.84, 0.82),
                    (0.64, 0.95),
                    (0.12, 0.95),
                ],
            ],
        ),
        'C' => (
            0.88,
            &[&[
                (0.86, 0.20),
                (0.70, 0.06),
                (0.44, 0.04),
                (0.20, 0.18),
                (0.10, 0.48),
                (0.16, 0.78),
                (0.38, 0.94),
                (0.68, 0.95),
                (0.88, 0.82),
            ]],
        ),
        'D' => (
            0.92,
            &[
                &[(0.14, 0.04), (0.13, 0.50), (0.12, 0.96)],
                &[
                    (0.14, 0.06),
                    (0.48, 0.04),
                    (0.76, 0.16),
                    (0.88, 0.42),
                    (0.86, 0.70),
                    (0.70, 0.88),
                    (0.44, 0.96),
                    (0.12, 0.95),
                ],
            ],
        ),
        'E' => (
            0.82,
            &[
                &[
                    (0.78, 0.06),
                    (0.16, 0.06),
                    (0.14, 0.50),
                    (0.14, 0.95),
                    (0.80, 0.95),
                ],
                &[(0.16, 0.49), (0.64, 0.48)],
            ],
        ),
        'F' => (
            0.78,
            &[
                &[(0.76, 0.06), (0.16, 0.06), (0.14, 0.50), (0.13, 0.96)],
                &[(0.16, 0.48), (0.64, 0.47)],
            ],
        ),
        'G' => (
            0.92,
            &[&[
                (0.86, 0.20),
                (0.68, 0.05),
                (0.42, 0.04),
                (0.18, 0.20),
                (0.10, 0.50),
                (0.18, 0.80),
                (0.44, 0.95),
                (0.76, 0.92),
                (0.88, 0.72),
                (0.88, 0.54),
                (0.54, 0.54),
            ]],
        ),
        'H' => (
            0.88,
            &[
                &[(0.14, 0.04), (0.13, 0.50), (0.12, 0.96)],
                &[(0.82, 0.04), (0.81, 0.50), (0.80, 0.96)],
                &[(0.14, 0.50), (0.48, 0.49), (0.82, 0.50)],
            ],
        ),
        'I' => (
            0.52,
            &[
                &[(0.16, 0.06), (0.50, 0.06)],
                &[(0.33, 0.06), (0.32, 0.50), (0.31, 0.94)],
                &[(0.14, 0.94), (0.50, 0.94)],
            ],
        ),
        'J' => (
            0.76,
            &[&[
                (0.68, 0.05),
                (0.66, 0.66),
                (0.58, 0.88),
                (0.38, 0.96),
                (0.18, 0.90),
                (0.10, 0.74),
            ]],
        ),
        'K' => (
            0.86,
            &[
                &[(0.14, 0.04), (0.13, 0.50), (0.12, 0.96)],
                &[
                    (0.82, 0.06),
                    (0.46, 0.34),
                    (0.16, 0.54),
                    (0.52, 0.74),
                    (0.84, 0.96),
                ],
            ],
        ),
        'L' => (
            0.76,
            &[&[(0.16, 0.04), (0.14, 0.52), (0.14, 0.94), (0.74, 0.94)]],
        ),
        'M' => (
            1.02,
            &[&[
                (0.08, 0.96),
                (0.12, 0.50),
                (0.16, 0.06),
                (0.35, 0.42),
                (0.52, 0.72),
                (0.69, 0.40),
                (0.86, 0.06),
                (0.90, 0.52),
                (0.94, 0.96),
            ]],
        ),
        'N' => (
            0.90,
            &[&[
                (0.12, 0.96),
                (0.14, 0.50),
                (0.16, 0.06),
                (0.50, 0.52),
                (0.82, 0.94),
                (0.84, 0.50),
                (0.86, 0.04),
            ]],
        ),
        'O' => (
            0.92,
            &[&[
                (0.48, 0.04),
                (0.22, 0.14),
                (0.10, 0.46),
                (0.18, 0.80),
                (0.46, 0.96),
                (0.76, 0.84),
                (0.88, 0.50),
                (0.78, 0.16),
                (0.48, 0.04),
            ]],
        ),
        'P' => (
            0.86,
            &[
                &[(0.14, 0.04), (0.13, 0.50), (0.12, 0.96)],
                &[
                    (0.14, 0.07),
                    (0.52, 0.05),
                    (0.78, 0.14),
                    (0.84, 0.30),
                    (0.76, 0.47),
                    (0.52, 0.55),
                    (0.14, 0.55),
                ],
            ],
        ),
        'Q' => (
            0.94,
            &[
                &[
                    (0.48, 0.04),
                    (0.22, 0.14),
                    (0.10, 0.46),
                    (0.18, 0.80),
                    (0.46, 0.95),
                    (0.76, 0.84),
                    (0.88, 0.50),
                    (0.78, 0.16),
                    (0.48, 0.04),
                ],
                &[(0.58, 0.72), (0.88, 0.98)],
            ],
        ),
        'R' => (
            0.88,
            &[
                &[(0.14, 0.04), (0.13, 0.50), (0.12, 0.96)],
                &[
                    (0.14, 0.07),
                    (0.54, 0.05),
                    (0.78, 0.15),
                    (0.82, 0.32),
                    (0.72, 0.48),
                    (0.46, 0.54),
                    (0.14, 0.54),
                ],
                &[(0.48, 0.54), (0.68, 0.76), (0.84, 0.96)],
            ],
        ),
        'S' => (
            0.84,
            &[&[
                (0.78, 0.16),
                (0.58, 0.04),
                (0.30, 0.06),
                (0.14, 0.20),
                (0.18, 0.38),
                (0.48, 0.48),
                (0.76, 0.60),
                (0.82, 0.78),
                (0.64, 0.94),
                (0.34, 0.96),
                (0.12, 0.84),
            ]],
        ),
        'T' => (
            0.84,
            &[
                &[(0.08, 0.07), (0.46, 0.06), (0.82, 0.07)],
                &[(0.45, 0.06), (0.44, 0.52), (0.43, 0.96)],
            ],
        ),
        'U' => (
            0.88,
            &[&[
                (0.14, 0.05),
                (0.14, 0.66),
                (0.24, 0.88),
                (0.48, 0.96),
                (0.72, 0.88),
                (0.82, 0.66),
                (0.82, 0.05),
            ]],
        ),
        'V' => (
            0.88,
            &[&[
                (0.10, 0.05),
                (0.30, 0.54),
                (0.48, 0.96),
                (0.66, 0.54),
                (0.86, 0.05),
            ]],
        ),
        'W' => (
            1.08,
            &[&[
                (0.06, 0.05),
                (0.20, 0.54),
                (0.30, 0.95),
                (0.46, 0.54),
                (0.56, 0.28),
                (0.68, 0.56),
                (0.80, 0.95),
                (0.92, 0.52),
                (1.02, 0.05),
            ]],
        ),
        'X' => (
            0.86,
            &[
                &[(0.12, 0.06), (0.48, 0.50), (0.82, 0.95)],
                &[(0.82, 0.06), (0.48, 0.50), (0.12, 0.95)],
            ],
        ),
        'Y' => (
            0.86,
            &[
                &[(0.10, 0.05), (0.46, 0.50), (0.82, 0.05)],
                &[(0.46, 0.50), (0.45, 0.96)],
            ],
        ),
        'Z' => (
            0.84,
            &[&[
                (0.12, 0.07),
                (0.80, 0.07),
                (0.46, 0.50),
                (0.12, 0.94),
                (0.82, 0.94),
            ]],
        ),
        '0' => (
            0.84,
            &[&[
                (0.44, 0.05),
                (0.18, 0.18),
                (0.12, 0.50),
                (0.20, 0.84),
                (0.44, 0.95),
                (0.70, 0.82),
                (0.76, 0.48),
                (0.68, 0.16),
                (0.44, 0.05),
            ]],
        ),
        '1' => (
            0.60,
            &[
                &[(0.22, 0.22), (0.40, 0.06), (0.39, 0.95)],
                &[(0.18, 0.95), (0.58, 0.95)],
            ],
        ),
        '2' => (
            0.82,
            &[&[
                (0.14, 0.22),
                (0.32, 0.06),
                (0.58, 0.06),
                (0.74, 0.20),
                (0.70, 0.40),
                (0.42, 0.68),
                (0.12, 0.94),
                (0.78, 0.94),
            ]],
        ),
        '3' => (
            0.80,
            &[&[
                (0.16, 0.16),
                (0.44, 0.05),
                (0.70, 0.14),
                (0.72, 0.34),
                (0.46, 0.48),
                (0.74, 0.60),
                (0.74, 0.82),
                (0.48, 0.95),
                (0.16, 0.86),
            ]],
        ),
        '4' => (
            0.84,
            &[&[(0.64, 0.95), (0.64, 0.06), (0.12, 0.66), (0.80, 0.66)]],
        ),
        '5' => (
            0.80,
            &[&[
                (0.72, 0.06),
                (0.18, 0.06),
                (0.16, 0.46),
                (0.48, 0.40),
                (0.74, 0.54),
                (0.74, 0.80),
                (0.48, 0.95),
                (0.16, 0.86),
            ]],
        ),
        '6' => (
            0.82,
            &[&[
                (0.68, 0.12),
                (0.40, 0.05),
                (0.16, 0.28),
                (0.12, 0.66),
                (0.24, 0.92),
                (0.56, 0.94),
                (0.74, 0.74),
                (0.68, 0.52),
                (0.42, 0.46),
                (0.16, 0.58),
            ]],
        ),
        '7' => (
            0.78,
            &[&[(0.12, 0.07), (0.76, 0.07), (0.50, 0.50), (0.32, 0.95)]],
        ),
        '8' => (
            0.82,
            &[&[
                (0.44, 0.48),
                (0.20, 0.34),
                (0.22, 0.12),
                (0.46, 0.05),
                (0.68, 0.14),
                (0.68, 0.34),
                (0.44, 0.48),
                (0.16, 0.64),
                (0.18, 0.86),
                (0.46, 0.95),
                (0.72, 0.84),
                (0.72, 0.62),
                (0.44, 0.48),
            ]],
        ),
        '9' => (
            0.82,
            &[&[
                (0.72, 0.34),
                (0.54, 0.52),
                (0.24, 0.48),
                (0.14, 0.28),
                (0.28, 0.08),
                (0.58, 0.06),
                (0.74, 0.26),
                (0.70, 0.64),
                (0.54, 0.90),
                (0.24, 0.95),
            ]],
        ),
        '-' => (0.62, &[&[(0.14, 0.52), (0.54, 0.52)]]),
        '_' => (0.70, &[&[(0.10, 0.94), (0.64, 0.94)]]),
        '.' => (0.38, &[&[(0.18, 0.88), (0.22, 0.94)]]),
        '/' => (0.66, &[&[(0.58, 0.06), (0.14, 0.95)]]),
        '+' => (
            0.76,
            &[&[(0.14, 0.52), (0.66, 0.52)], &[(0.40, 0.24), (0.40, 0.80)]],
        ),
        '!' => (
            0.40,
            &[&[(0.20, 0.06), (0.19, 0.68)], &[(0.19, 0.88), (0.21, 0.94)]],
        ),
        '?' => (
            0.76,
            &[
                &[
                    (0.18, 0.24),
                    (0.32, 0.06),
                    (0.56, 0.06),
                    (0.68, 0.22),
                    (0.56, 0.42),
                    (0.40, 0.54),
                    (0.40, 0.70),
                ],
                &[(0.40, 0.88), (0.42, 0.94)],
            ],
        ),
        ':' => (
            0.40,
            &[&[(0.20, 0.30), (0.22, 0.36)], &[(0.20, 0.82), (0.22, 0.88)]],
        ),
        _ => (0.50, &[]),
    }
}

pub(crate) fn build_handwriting_strokes(
    text: &str,
    center_x: f32,
    center_y: f32,
    max_width: f32,
) -> Vec<Vec<Point>> {
    let chars: Vec<char> = text.trim().chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let gap_units = 0.20f32;
    let total_units: f32 = chars
        .iter()
        .enumerate()
        .map(|(i, &c)| glyph_strokes(c).0 + if i + 1 < chars.len() { gap_units } else { 0.0 })
        .sum();
    if total_units <= 0.01 {
        return Vec::new();
    }
    let cap_h = (max_width / total_units).clamp(56.0, 128.0);
    let actual_w = total_units * cap_h;
    let start_x = center_x - actual_w * 0.5;
    let top_y = center_y - cap_h * 0.5;
    let slant = -0.10f32;

    let mut strokes = Vec::new();
    let mut cursor_x = start_x;
    for ch in chars {
        let (adv, glyph) = glyph_strokes(ch);
        for &raw_stroke in glyph {
            let pts: Vec<Point> = raw_stroke
                .iter()
                .map(|&(gx, gy)| Point {
                    x: cursor_x + (gx + slant * (gy - 0.5)) * cap_h,
                    y: top_y + gy * cap_h,
                })
                .collect();
            strokes.push(densify_polyline(&pts, 5.0));
        }
        cursor_x += (adv + gap_units) * cap_h;
    }
    if !strokes.is_empty() {
        strokes.push(build_underline_swoosh(
            start_x - 10.0,
            start_x + actual_w + 10.0,
            top_y + cap_h + 24.0,
        ));
    }
    strokes
}
