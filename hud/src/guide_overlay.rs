//! Native 60fps Direct3D11 + Direct2D1 + DirectComposition GuideKit overlay bridge.
//!
//! Runs `guidekit_overlay::EmbeddedOverlay` **100% in-process** on a dedicated
//! DirectComposition GPU thread (zero `guidekit-overlay.exe` child process spawn,
//! zero Named Pipe overhead), streaming Skydive-physics companion cursor
//! (`Spring2D`, velocity smear, press bounce), `TapBurst` click ripples,
//! physical-nib Beer-Lambert ink strokes, obstacle-avoiding frosted `Platter`
//! step cards, and `StatusPill` working shimmer directly from `dcc-cua-sdk`'s
//! real-time `TrajectoryEvent` callbacks.
//!
//! Because GuideKit enables `WDA_EXCLUDEFROMCAPTURE` (`CaptureHint::Exclude`) by
//! default and registers its exact overlay `HWND` as trusted on
//! `dcc-cua-sdk::native::NativeSession`, WGC screen capture never sees the
//! overlay and input dispatch never flickers.

#![cfg_attr(not(windows), allow(dead_code, unused_imports))]

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use guidekit::agent::{CaptureHint, CoordinateSpace as GkSpace};
use guidekit::physics::PointerSpeedPreset;
use guidekit::presentation::{
    BrushNib, BrushWidthModel, CancelReason, Mark, Placement, Point, PointerButton, PointerState,
    PointerTreatment, StatusPillVariant, StrokeCap, StrokeJoin, TextAlign, TextFont, Theme,
};
use guidekit_client::{GuideKitClient, SceneBuilder, WindowFollowOptions, surface};
use guidekit_overlay::{EmbeddedOverlay, EmbeddedOverlayConfig};

#[cfg(windows)]
use dcc_cua_sdk::native::{TrajectoryEvent, TrajectoryPhase};

const MIN_STREAM_INTERVAL: Duration = Duration::from_millis(16); // ~60 Hz
const MIN_REPLY_STREAM_INTERVAL: Duration = Duration::from_millis(75);
const REPLY_MAX_LINES: usize = 6;
const REPLY_LINE_UNITS: usize = 36;
const COMPANION_SPRITE_SIZE_DIPS: f32 = 62.0;

static DESKTOP_WRITER_HWND: AtomicU64 = AtomicU64::new(0);
static LAST_CURSOR_SCREEN: OnceLock<Mutex<Option<[i32; 2]>>> = OnceLock::new();

fn remember_cursor_screen(x: i32, y: i32) {
    if let Ok(mut g) = LAST_CURSOR_SCREEN.get_or_init(|| Mutex::new(None)).lock() {
        *g = Some([x, y]);
    }
}

fn last_cursor_screen() -> Option<[i32; 2]> {
    LAST_CURSOR_SCREEN
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|g| *g)
}

#[cfg(windows)]
fn current_os_cursor_screen() -> Option<[i32; 2]> {
    #[repr(C)]
    struct PointW {
        x: i32,
        y: i32,
    }
    unsafe extern "system" {
        fn GetCursorPos(lp_point: *mut PointW) -> i32;
    }
    let mut pt = PointW { x: 0, y: 0 };
    if unsafe { GetCursorPos(&raw mut pt) } != 0 {
        Some([pt.x, pt.y])
    } else {
        None
    }
}

#[cfg(not(windows))]
fn current_os_cursor_screen() -> Option<[i32; 2]> {
    None
}

/// Returns the live HWND of the desktop-wide GuideKit reply writer overlay,
/// so `dcc-cua` can trust it as a click-through, capture-excluded sibling.
#[must_use]
pub fn desktop_writer_hwnd() -> Option<u64> {
    let hwnd = DESKTOP_WRITER_HWND.load(Ordering::Acquire);
    (hwnd != 0).then_some(hwnd)
}

/// Zero-IPC `std::io::Write` adapter forwarding GuideKit JSONL frames directly
/// to the in-process `EmbeddedOverlay` channel.
struct EmbeddedSink {
    overlay: Arc<EmbeddedOverlay>,
    buf: Vec<u8>,
}

impl EmbeddedSink {
    fn new(overlay: Arc<EmbeddedOverlay>) -> Self {
        Self {
            overlay,
            buf: Vec::with_capacity(4096),
        }
    }

    fn flush_lines(&mut self) {
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            if let Ok(text) = std::str::from_utf8(&line) {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    let _ = self.overlay.send_json(trimmed);
                }
            }
        }
    }
}

impl Write for EmbeddedSink {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        self.flush_lines();
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_lines();
        if !self.buf.is_empty() {
            if let Ok(text) = std::str::from_utf8(&self.buf) {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    let _ = self.overlay.send_json(trimmed);
                }
            }
            self.buf.clear();
        }
        Ok(())
    }
}

struct Inner {
    overlay: Arc<EmbeddedOverlay>,
    client: GuideKitClient,
    rect: [i32; 4],
    last_cursor: Option<Point>,
    last_emit: Instant,
    click_pose_until: Option<Instant>,
    stroke_points: Vec<Point>,
    active_note: Option<(String, String)>, // (badge, purpose)
    goal: String,
    ripple_seq: u64,
    cursor_profile: crate::cursor_registry::ActiveCursorProfile,
    takeover_cancel: Option<Arc<AtomicBool>>,
}

/// Thread-safe handle to a live in-process GuideKit 60fps GPU overlay.
#[derive(Clone)]
pub struct GuideOverlay {
    overlay_pid: u32,
    overlay_hwnd: u64,
    inner: Arc<Mutex<Inner>>,
}

impl GuideOverlay {
    /// Start an in-process 60fps DirectComposition GPU overlay bound to
    /// `(target_pid, target_hwnd)` with initial physical bounds `[x, y, w, h]`.
    pub fn start(target_pid: u32, target_hwnd: u64, rect: [i32; 4]) -> Option<Self> {
        if std::env::var("DCC_BUDDY_DISABLE_GUIDEKIT")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
        {
            return None;
        }
        let allow_capture = std::env::var("DCC_BUDDY_GUIDEKIT_ALLOW_CAPTURE")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"));
        let capture_hint = if allow_capture {
            CaptureHint::Include
        } else {
            CaptureHint::Exclude
        };

        let embedded = EmbeddedOverlay::start(EmbeddedOverlayConfig {
            bind_pid: Some(target_pid),
            bind_hwnd: Some(target_hwnd as isize),
            monitor_index: None,
            hide_when_unfocused: false,
            disable_occlusion_hide: false,
            force_topmost: false,
            capture_hint,
        })
        .ok()?;
        let overlay_hwnd = embedded.overlay_hwnd() as u64;
        let overlay_arc = Arc::new(embedded);

        let w = rect[2].max(64) as f32;
        let h = rect[3].max(64) as f32;
        let surf = surface("dcc-skydive-target", w, h, Theme::Dark, true);
        let mut client =
            GuideKitClient::to_writer("dcc-skydive", surf, EmbeddedSink::new(overlay_arc.clone()));
        client.set_best_effort(true);
        client.set_capture_hint(Some(capture_hint));
        let _ = client.bind_window(
            target_hwnd as isize,
            Some(target_pid),
            WindowFollowOptions {
                follow_move: true,
                follow_resize: true,
                follow_visibility: true,
                follow_z_order: true,
                hide_when_unfocused: false,
                hide_when_occluded: true,
                auto_clear_on_exit: true,
            },
        );

        let cursor_profile = crate::cursor_registry::active_cursor_profile();
        let initial_cursor =
            last_cursor_screen()
                .or_else(current_os_cursor_screen)
                .map(|[sx, sy]| Point {
                    x: ((sx - rect[0]) as f32).clamp(16.0, (w - 16.0).max(16.0)),
                    y: ((sy - rect[1]) as f32).clamp(16.0, (h - 16.0).max(16.0)),
                });
        let handle = Self {
            overlay_pid: std::process::id(),
            overlay_hwnd,
            inner: Arc::new(Mutex::new(Inner {
                overlay: overlay_arc,
                client,
                rect,
                last_cursor: initial_cursor,
                last_emit: Instant::now() - Duration::from_secs(1),
                click_pose_until: None,
                stroke_points: Vec::new(),
                active_note: None,
                goal: String::new(),
                ripple_seq: 0,
                cursor_profile,
                takeover_cancel: None,
            })),
        };
        // Play a smooth cross-window arrival glide into the newly bound window
        // so switching pages/apps feels like one continuous living Skydive agent.
        handle.fly_entry_arrival();
        Some(handle)
    }

    /// Animate a crisp 200 ms Skydive spring arrival glide when binding to a new
    /// window/page so window transitions always display live agent cursor flight.
    fn fly_entry_arrival(&self) {
        let inner = Arc::clone(&self.inner);
        std::thread::spawn(move || {
            let (start, target, rect) = {
                let Ok(g) = inner.lock() else {
                    return;
                };
                let w = g.rect[2].max(100) as f32;
                let h = g.rect[3].max(100) as f32;
                let end = Point {
                    x: (w * 0.54).clamp(48.0, (w - 48.0).max(48.0)),
                    y: (h * 0.42).clamp(48.0, (h - 48.0).max(48.0)),
                };
                let start = g.last_cursor.unwrap_or(Point {
                    x: (w * 0.14).max(24.0),
                    y: (h * 0.18).max(24.0),
                });
                (start, end, g.rect)
            };
            let steps = 10usize;
            for step in 1..=steps {
                let t = step as f32 / steps as f32;
                let ease = 1.0 - (1.0 - t).powi(3);
                let arc = (t * std::f32::consts::PI).sin() * 24.0;
                let pos = Point {
                    x: start.x + (target.x - start.x) * ease,
                    y: start.y + (target.y - start.y) * ease - arc,
                };
                {
                    let Ok(mut g) = inner.lock() else {
                        return;
                    };
                    // Yield immediately if real trajectory input already took over.
                    if g.active_note.is_some() || g.takeover_cancel.is_some() {
                        return;
                    }
                    g.last_cursor = Some(pos);
                    remember_cursor_screen(rect[0] + pos.x as i32, rect[1] + pos.y as i32);
                    let ptr = companion_pointer(
                        pos,
                        PointerState::Hover,
                        None,
                        &g.cursor_profile.name,
                        &g.cursor_profile,
                        "app",
                    );
                    let _ = g.client.show(vec![ptr], GkSpace::Surface, None, None);
                }
                std::thread::sleep(Duration::from_millis(18));
            }
        });
    }

    #[must_use]
    pub const fn pid(&self) -> u32 {
        self.overlay_pid
    }

    #[must_use]
    pub const fn hwnd(&self) -> u64 {
        self.overlay_hwnd
    }

    /// Update the tracked window bounds and show the subtle `Working` shimmer pill.
    pub fn show_thinking(&self, rect: [i32; 4], goal: &str) {
        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        g.cancel_takeover_companion();
        g.update_rect(rect);
        g.goal = truncate_label(goal, 34);
        g.stroke_points.clear();
        g.active_note = None;

        let w = g.rect[2].max(100) as f32;
        let h = g.rect[3].max(100) as f32;
        let mut marks = vec![status_pill_mark(
            "skydive_status",
            Point {
                x: (w - 170.0).max(24.0),
                y: 22.0,
            },
            StatusPillVariant::Working,
            g.cursor_profile.name.clone(),
            (!g.goal.is_empty()).then(|| g.goal.clone()),
            &g.cursor_profile.accent,
        )];
        let pos = g.last_cursor.unwrap_or(Point {
            x: (w * 0.52).clamp(40.0, (w - 40.0).max(40.0)),
            y: (h * 0.44).clamp(40.0, (h - 40.0).max(40.0)),
        });
        g.last_cursor = Some(pos);
        marks.push(companion_pointer(
            pos,
            PointerState::Hover,
            None,
            &g.cursor_profile.name,
            &g.cursor_profile,
            "observe",
        ));
        let _ = g.client.show(marks, GkSpace::Surface, None, None);
    }

    /// Skydive-style live human takeover: preserve 100% native OS user cursor
    /// ownership while keeping the Buddy companion alive with a calm amber pill
    /// and a 30 Hz spring-dodge companion tracker that politely glides aside
    /// whenever the human moves the mouse (click-through, capture-excluded).
    pub fn show_paused(&self, rect: [i32; 4], note: &str) {
        let detail = if note.trim().is_empty() {
            None
        } else {
            Some(truncate_label(note, 40))
        };
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let Ok(mut g) = self.inner.lock() else {
                return;
            };
            g.cancel_takeover_companion();
            g.update_rect(rect);
            g.stroke_points.clear();
            g.click_pose_until = None;
            g.active_note = None;
            g.takeover_cancel = Some(Arc::clone(&cancel));

            let w = g.rect[2].max(100) as f32;
            let mut marks = vec![status_pill_mark(
                "skydive_paused",
                Point {
                    x: (w - 230.0).max(24.0),
                    y: 22.0,
                },
                StatusPillVariant::Notice,
                tr!("ui.cursor.paused"),
                detail.clone(),
                "#F59E0B",
            )];
            if let Some(pos) = g.last_cursor {
                marks.push(companion_pointer(
                    pos,
                    PointerState::Hover,
                    None,
                    &tr!("ui.cursor.paused"),
                    &g.cursor_profile,
                    "observe",
                ));
            }
            let _ = g.client.show(marks, GkSpace::Surface, None, None);
        }

        // Spawn a lightweight 30 Hz read-only mouse observer so Buddy springs
        // politely aside when the user drives the mouse during takeover!
        let inner = Arc::clone(&self.inner);
        std::thread::spawn(move || {
            let mut vx = 0.0f32;
            let mut vy = 0.0f32;
            let dt = 0.033f32;
            while !cancel.load(Ordering::Acquire) {
                if let Some([mx, my]) = current_os_cursor_screen() {
                    let Ok(mut g) = inner.lock() else {
                        break;
                    };
                    if cancel.load(Ordering::Acquire) {
                        break;
                    }
                    let w = g.rect[2].max(100) as f32;
                    let h = g.rect[3].max(100) as f32;
                    let lx = (mx - g.rect[0]) as f32;
                    let ly = (my - g.rect[1]) as f32;
                    // Choose a respectful dodge offset away from edges so Buddy never
                    // gets in the way of the human's clicks while staying visibly reactive.
                    let ox = if lx > w - 160.0 { -92.0 } else { 78.0 };
                    let oy = if ly > h - 140.0 { -74.0 } else { 54.0 };
                    let tx = (lx + ox).clamp(28.0, (w - 44.0).max(28.0));
                    let ty = (ly + oy).clamp(28.0, (h - 44.0).max(28.0));
                    let cur = g.last_cursor.unwrap_or(Point { x: tx, y: ty });
                    // Critically damped 2D spring (omega = 9.5 rad/s)
                    let omega = 9.5f32;
                    let ax = omega * omega * (tx - cur.x) - 2.0 * omega * vx;
                    let ay = omega * omega * (ty - cur.y) - 2.0 * omega * vy;
                    vx += ax * dt;
                    vy += ay * dt;
                    let next = Point {
                        x: (cur.x + vx * dt).clamp(16.0, (w - 16.0).max(16.0)),
                        y: (cur.y + vy * dt).clamp(16.0, (h - 16.0).max(16.0)),
                    };
                    let moved = (next.x - cur.x).hypot(next.y - cur.y) >= 0.6;
                    if moved {
                        g.last_cursor = Some(next);
                        remember_cursor_screen(
                            g.rect[0] + next.x as i32,
                            g.rect[1] + next.y as i32,
                        );
                        let marks = vec![
                            status_pill_mark(
                                "skydive_paused",
                                Point {
                                    x: (w - 230.0).max(24.0),
                                    y: 22.0,
                                },
                                StatusPillVariant::Notice,
                                tr!("ui.cursor.paused"),
                                detail.clone(),
                                "#F59E0B",
                            ),
                            companion_pointer(
                                next,
                                PointerState::Hover,
                                None,
                                &tr!("ui.cursor.paused"),
                                &g.cursor_profile,
                                "observe",
                            ),
                        ];
                        let _ = g.client.show(marks, GkSpace::Surface, None, None);
                    }
                }
                std::thread::sleep(Duration::from_millis(33));
            }
        });
    }

    /// Preview an upcoming step (frosted obstacle-avoiding platter + optional path preview).
    pub fn show_preview(
        &self,
        rect: [i32; 4],
        badge: &str,
        purpose: &str,
        point_norm: Option<[u16; 2]>,
        stroke_norm: Option<&[[u16; 2]]>,
    ) {
        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        g.cancel_takeover_companion();
        g.update_rect(rect);
        g.stroke_points.clear();
        let short_purpose = truncate_label(purpose, 42);
        g.active_note = Some((badge.to_owned(), short_purpose.clone()));
        let accent = g.cursor_profile.accent.clone();
        let profile_name = g.cursor_profile.name.clone();

        let mut marks: Vec<Mark>;
        if let Some(pts) = stroke_norm
            && pts.len() >= 2
        {
            let local_pts: Vec<Point> = pts.iter().map(|&p| norm_to_local(p, g.rect)).collect();
            let mut scene = SceneBuilder::new().chisel_highlighter(
                "skydive_preview_path",
                local_pts.clone(),
                10.0,
                accent.as_str(),
                0.35,
            );
            if let Some(&first) = local_pts.first() {
                scene = scene.platter(
                    "skydive_step_platter",
                    first,
                    Some(badge.to_owned()),
                    short_purpose,
                );
                g.last_cursor = Some(first);
                remember_cursor_screen(g.rect[0] + first.x as i32, g.rect[1] + first.y as i32);
            }
            marks = scene.build();
        } else if let Some(pt) = point_norm {
            let local = norm_to_local(pt, g.rect);
            let scene = SceneBuilder::new().platter(
                "skydive_step_platter",
                local,
                Some(badge.to_owned()),
                short_purpose,
            );
            marks = scene.build();
            g.last_cursor = Some(local);
            remember_cursor_screen(g.rect[0] + local.x as i32, g.rect[1] + local.y as i32);
        } else {
            let w = g.rect[2].max(100) as f32;
            marks = vec![status_pill_mark(
                "skydive_status",
                Point {
                    x: (w - 170.0).max(24.0),
                    y: 22.0,
                },
                StatusPillVariant::Working,
                badge,
                Some(short_purpose),
                &accent,
            )];
        }
        if let Some(pos) = g.last_cursor {
            marks.push(companion_pointer(
                pos,
                PointerState::Hover,
                None,
                &profile_name,
                &g.cursor_profile,
                "waiting",
            ));
        }
        let _ = g.client.show(marks, GkSpace::Surface, None, None);
    }

    /// Consume a live real-time `TrajectoryEvent` from `dcc-cua-sdk` and update
    /// the 60fps GuideKit GPU cursor, `TapBurst` click ripples, and live ink stroke!
    #[cfg(windows)]
    pub fn on_trajectory(&self, ev: TrajectoryEvent) {
        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        g.cancel_takeover_companion();
        let critical = matches!(
            ev.phase,
            TrajectoryPhase::PressDown
                | TrajectoryPhase::ReleaseUp
                | TrajectoryPhase::KeyPress
                | TrajectoryPhase::Scroll
        );
        if !critical && g.last_emit.elapsed() < MIN_STREAM_INTERVAL {
            return;
        }
        let now = Instant::now();
        g.last_emit = now;

        let local = Point {
            x: (ev.x - g.rect[0]) as f32,
            y: (ev.y - g.rect[1]) as f32,
        };
        g.last_cursor = Some(local);
        remember_cursor_screen(ev.x, ev.y);
        let accent = g.cursor_profile.accent.clone();
        let profile_name = g.cursor_profile.name.clone();
        let click_pose_ms = g.cursor_profile.click_pose_ms;

        let mut marks: Vec<Mark> = Vec::with_capacity(4);
        match ev.phase {
            TrajectoryPhase::PressDown => {
                g.click_pose_until = Some(now + Duration::from_millis(click_pose_ms));
                g.stroke_points.clear();
                g.stroke_points.push(local);
                g.ripple_seq = g.ripple_seq.saturating_add(1);
                marks.push(Mark::Ripple {
                    id: format!("skydive_ripple_{}", g.ripple_seq),
                    anchor: None,
                    position: Some(local),
                    radius: Some(30.0),
                    duration_ms: 420,
                    color: Some("#59DDB1".into()),
                });
            }
            TrajectoryPhase::DragMove => {
                if g.stroke_points
                    .last()
                    .is_none_or(|p| (p.x - local.x).hypot(p.y - local.y) >= 2.0)
                {
                    g.stroke_points.push(local);
                }
            }
            TrajectoryPhase::ReleaseUp => {
                if g.stroke_points.len() >= 2 {
                    g.stroke_points.push(local);
                } else {
                    g.ripple_seq = g.ripple_seq.saturating_add(1);
                    marks.push(Mark::Ripple {
                        id: format!("skydive_ripple_{}", g.ripple_seq),
                        anchor: None,
                        position: Some(local),
                        radius: Some(32.0),
                        duration_ms: 420,
                        color: Some(accent.clone()),
                    });
                }
            }
            _ => {}
        }

        if g.stroke_points.len() >= 2 {
            let brush_scene = SceneBuilder::new().felt_pen(
                "skydive_live_ink",
                g.stroke_points.clone(),
                5.5,
                accent.as_str(),
            );
            marks.extend(brush_scene.build());
        }

        if let Some((ref badge, ref purpose)) = g.active_note {
            let w = g.rect[2].max(100) as f32;
            marks.push(status_pill_mark(
                "skydive_status",
                Point {
                    x: (w - 170.0).max(24.0),
                    y: 22.0,
                },
                StatusPillVariant::Working,
                badge.clone(),
                Some(purpose.clone()),
                &accent,
            ));
        }

        let in_click_pose = g.click_pose_until.is_some_and(|until| now < until);
        let ptr_state = match ev.phase {
            TrajectoryPhase::PressDown => PointerState::Press,
            TrajectoryPhase::DragMove => PointerState::Drag,
            TrajectoryPhase::ReleaseUp if in_click_pose => PointerState::Press,
            TrajectoryPhase::ReleaseUp
            | TrajectoryPhase::Approach
            | TrajectoryPhase::Hover
            | TrajectoryPhase::Scroll
            | TrajectoryPhase::KeyPress => PointerState::Hover,
        };
        let button = (ev.button_down != 0).then_some(PointerButton::Left);
        let ptr_label = match ev.phase {
            TrajectoryPhase::PressDown => tr!("ui.cursor.click"),
            TrajectoryPhase::ReleaseUp if in_click_pose => tr!("ui.cursor.click"),
            TrajectoryPhase::DragMove if g.stroke_points.len() >= 4 => tr!("ui.cursor.draw"),
            TrajectoryPhase::DragMove => tr!("ui.cursor.drag"),
            TrajectoryPhase::Scroll => tr!("ui.cursor.scroll"),
            TrajectoryPhase::KeyPress => tr!("ui.cursor.type"),
            TrajectoryPhase::ReleaseUp | TrajectoryPhase::Approach | TrajectoryPhase::Hover => {
                profile_name
            }
        };
        let skin_state = match ev.phase {
            TrajectoryPhase::PressDown => "click",
            TrajectoryPhase::ReleaseUp if in_click_pose => "click",
            TrajectoryPhase::DragMove => "drag",
            TrajectoryPhase::Scroll => "scroll",
            TrajectoryPhase::KeyPress => "key",
            TrajectoryPhase::Approach => "app",
            TrajectoryPhase::ReleaseUp | TrajectoryPhase::Hover => "idle",
        };
        marks.push(companion_pointer(
            local,
            ptr_state,
            button,
            &ptr_label,
            &g.cursor_profile,
            skin_state,
        ));

        let _ = g.client.show(marks, GkSpace::Surface, None, None);
    }

    /// Clear all active GuideKit marks with an explicit lifecycle reason.
    #[allow(dead_code)]
    pub fn clear(&self, reason: CancelReason) {
        if let Ok(mut g) = self.inner.lock() {
            g.cancel_takeover_companion();
            g.stroke_points.clear();
            g.active_note = None;
            let _ = g.client.clear(reason);
        }
    }

    /// Cleanly clear and stop the in-process DirectComposition overlay thread.
    pub fn stop(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.cancel_takeover_companion();
            let _ = g.client.clear(CancelReason::Stop);
            let _ = g.overlay.clear();
        }
    }
}

impl Inner {
    fn cancel_takeover_companion(&mut self) {
        if let Some(flag) = self.takeover_cancel.take() {
            flag.store(true, Ordering::Release);
        }
    }

    fn update_rect(&mut self, rect: [i32; 4]) {
        if rect != self.rect && rect[2] > 0 && rect[3] > 0 {
            self.rect = rect;
            self.client.set_surface(surface(
                "dcc-skydive-target",
                rect[2] as f32,
                rect[3] as f32,
                Theme::Dark,
                true,
            ));
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.cancel_takeover_companion();
        let _ = self.client.clear(CancelReason::Stop);
        let _ = self.overlay.clear();
    }
}

fn status_pill_mark(
    id: &str,
    position: Point,
    variant: StatusPillVariant,
    title: impl Into<String>,
    detail: Option<String>,
    accent: &str,
) -> Mark {
    Mark::StatusPill {
        id: id.into(),
        anchor: None,
        position: Some(position),
        variant,
        title: title.into(),
        detail,
        countdown_ms: 0,
        color: Some(accent.to_owned()),
        dismissible: true,
    }
}

fn companion_pointer(
    position: Point,
    state: PointerState,
    button: Option<PointerButton>,
    label: &str,
    profile: &crate::cursor_registry::ActiveCursorProfile,
    skin_state: &str,
) -> Mark {
    let (sprite_path, badge_path) = profile.sprite_for_state(skin_state);
    Mark::Pointer {
        id: "skydive_cursor".into(),
        anchor: None,
        position: Some(position),
        state,
        button,
        angle: None,
        label: Some(label.to_owned()),
        motion: None,
        treatment: Some(PointerTreatment::Skydive),
        speed_preset: Some(PointerSpeedPreset::Balanced),
        trail: Some(true),
        smear: Some(true),
        sprite_path,
        sprite_hotspot: Some(profile.hotspot),
        sprite_size: Some(COMPANION_SPRITE_SIZE_DIPS),
        badge_path,
        accent: Some(profile.accent.clone()),
    }
}

fn norm_to_local(pt: [u16; 2], rect: [i32; 4]) -> Point {
    let w = rect[2].max(1) as f32;
    let h = rect[3].max(1) as f32;
    Point {
        x: (f32::from(pt[0].min(999)) / 1000.0) * w,
        y: (f32::from(pt[1].min(999)) / 1000.0) * h,
    }
}

fn truncate_label(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let mut s: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

/// Display width in half-width units (ASCII/Latin = 1, CJK/wide = 2) for clean
/// wrapping inside GuideKit's `Mark::Reply` card without horizontal clipping.
fn char_display_units(ch: char) -> usize {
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

struct WriterInner {
    overlay: Arc<EmbeddedOverlay>,
    client: GuideKitClient,
    width: f32,
    height: f32,
    last_stream_emit: Instant,
    active_title: String,
    active_body: String,
    active_status: Option<String>,
    streaming: bool,
}

impl Drop for WriterInner {
    fn drop(&mut self) {
        DESKTOP_WRITER_HWND.store(0, Ordering::Release);
        let _ = self.client.clear(CancelReason::Stop);
        let _ = self.overlay.clear();
    }
}

/// Persistent, desktop-wide 60fps DirectComposition GuideKit writer (`Mark::Reply`)
/// modeled on Skydive's `DesktopDrawingPresenter` / `Platter` + `RasterInkLabel`.
///
/// Renders smooth GPU typewriter replies, live streaming voice captions (`▍`),
/// and parallel execution status directly over the desktop with zero focus
/// stealing, zero taskbar button, click-through passthrough, and strict
/// `WDA_EXCLUDEFROMCAPTURE` isolation from vision screenshots.
#[derive(Clone)]
pub struct DesktopGuideWriter {
    inner: Arc<Mutex<WriterInner>>,
    write_gen: Arc<AtomicU64>,
}

impl DesktopGuideWriter {
    pub fn start() -> Option<Self> {
        if std::env::var("DCC_BUDDY_DISABLE_GUIDEKIT")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
        {
            return None;
        }
        let allow_capture = std::env::var("DCC_BUDDY_GUIDEKIT_ALLOW_CAPTURE")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"));
        let capture_hint = if allow_capture {
            CaptureHint::Include
        } else {
            CaptureHint::Exclude
        };

        let embedded = match EmbeddedOverlay::start(EmbeddedOverlayConfig {
            bind_pid: None,
            bind_hwnd: None,
            monitor_index: Some(0),
            hide_when_unfocused: false,
            disable_occlusion_hide: true,
            force_topmost: true,
            capture_hint,
        }) {
            Ok(ov) => ov,
            Err(err) => {
                crate::diag::record(
                    "guide.desktop_writer_failed",
                    serde_json::json!({ "error": err }),
                );
                return None;
            }
        };
        let info = embedded.info().clone();
        let hwnd = info.overlay_hwnd as u64;
        if hwnd != 0 {
            DESKTOP_WRITER_HWND.store(hwnd, Ordering::Release);
        }
        crate::diag::record(
            "guide.desktop_writer_ready",
            serde_json::json!({
                "hwnd": hwnd,
                "width": info.width,
                "height": info.height,
                "adapter": info.gpu_adapter,
            }),
        );
        let overlay_arc = Arc::new(embedded);
        let w = (info.width.max(800)) as f32;
        let h = (info.height.max(600)) as f32;
        let surf = surface("dcc-skydive-desktop-reply", w, h, Theme::Dark, true);
        let mut client = GuideKitClient::to_writer(
            "dcc-skydive-reply",
            surf,
            EmbeddedSink::new(overlay_arc.clone()),
        );
        client.set_best_effort(true);
        client.set_capture_hint(Some(capture_hint));

        Some(Self {
            inner: Arc::new(Mutex::new(WriterInner {
                overlay: overlay_arc,
                client,
                width: w,
                height: h,
                last_stream_emit: Instant::now() - Duration::from_secs(1),
                active_title: String::new(),
                active_body: String::new(),
                active_status: None,
                streaming: false,
            })),
            write_gen: Arc::new(AtomicU64::new(0)),
        })
    }

    /// Write a complete reply card with GuideKit's native 60fps typewriter glide.
    pub fn write_reply(&self, title: &str, body: &str, status_line: Option<&str>) {
        self.write_gen.fetch_add(1, Ordering::AcqRel);
        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        g.active_title = title.trim().to_owned();
        g.active_body = body.trim().to_owned();
        g.active_status = status_line
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        g.streaming = false;
        g.render(false, false);
    }

    /// Write an explicit user-requested message prominently onto the desktop
    /// screen via GuideKit GPU rendering (e.g., `"把 DCC MCP 写在屏幕上"`),
    /// centered in the upper workspace with smooth typewriter animation.
    #[allow(dead_code)]
    pub fn write_screen_note(&self, title: &str, text: &str) {
        self.write_gen.fetch_add(1, Ordering::AcqRel);
        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        let clean = text.trim();
        if clean.is_empty() {
            return;
        }
        g.active_title = title.trim().to_owned();
        g.active_body = clean.to_owned();
        g.active_status = None;
        g.streaming = false;

        let card_w = (g.width * 0.42).clamp(420.0, 620.0);
        let anchor_x = ((g.width - card_w) * 0.5).max(24.0);
        let anchor_y = (g.height * 0.22).clamp(120.0, 260.0);
        let lines = wrap_reply_lines(clean, 32, REPLY_MAX_LINES);
        if lines.is_empty() {
            return;
        }
        let mark = Mark::Reply {
            id: "skydive_desktop_reply".into(),
            anchor: None,
            position: Some(Point {
                x: anchor_x,
                y: anchor_y,
            }),
            width: Some(card_w),
            title: (!g.active_title.is_empty()).then(|| g.active_title.clone()),
            lines,
            interval_ms: 95,
            instant: false,
            tint: Some("#0F1D30".into()),
            radius: 20.0,
            placement: None,
            motion: None,
        };
        let _ = g.client.show(vec![mark], GkSpace::Surface, None, None);
    }

    /// Handwrite text directly across the desktop screen at 60fps using
    /// GuideKit's native incremental Beer-Lambert GPU `Mark::Brush` engine
    /// (`BrushNib::FeltPen` + `BrushWidthModel::PhysicalNib`).
    ///
    /// IMPORTANT: `guidekit-overlay`'s `IncrementalSceneInk` natively plays all
    /// brush marks sequentially stroke-by-stroke at 60fps (`speed` in px/sec)
    /// from ONE submitted `RenderFrame`. Submitting a single frame avoids
    /// resetting `frame_started` and clearing GPU ink bitmaps on every tick.
    pub fn handwrite_on_screen(&self, text: &str) {
        let clean = text.trim();
        if clean.is_empty() {
            return;
        }
        let _epoch = self
            .write_gen
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        g.active_title.clear();
        g.active_body = clean.to_owned();
        g.active_status = None;
        g.streaming = false;

        let surface_w = g.width;
        let surface_h = g.height;
        let center_x = surface_w * 0.5;
        let center_y = (surface_h * 0.34).clamp(150.0, 360.0);
        let max_w = (surface_w * 0.72).clamp(440.0, 1180.0);
        let can_vector_handwrite = clean.is_ascii()
            && clean.chars().count() <= 28
            && clean.chars().any(|c| c.is_ascii_alphanumeric());

        if can_vector_handwrite {
            let strokes = build_handwriting_strokes(clean, center_x, center_y, max_w);
            if strokes.is_empty() {
                return;
            }
            let stroke_count = strokes.len();
            let marks = build_handwriting_marks(&strokes);
            let _ = g.client.show(marks, GkSpace::Surface, None, None);
            crate::diag::record(
                "guide.handwrite_dispatched",
                serde_json::json!({
                    "mode": "vector_brush",
                    "strokes": stroke_count,
                    "surface": [surface_w, surface_h],
                    "center": [center_x, center_y],
                }),
            );
            return;
        }

        // CJK / longer text: crisp GPU Handwriting font + single-shot animated felt-pen underline.
        let font_size = if clean.chars().count() <= 14 {
            64.0
        } else if clean.chars().count() <= 28 {
            48.0
        } else {
            38.0
        };
        let underline = build_underline_swoosh(
            center_x - (max_w * 0.34),
            center_x + (max_w * 0.34),
            center_y + 54.0,
        );
        let mut marks = vec![
            Mark::Text {
                id: "hw_text_shadow".into(),
                position: Point {
                    x: center_x + 2.5,
                    y: center_y + 3.0,
                },
                text: clean.to_owned(),
                font: TextFont::Handwriting,
                font_size: Some(font_size),
                text_style: None,
                emphasized: true,
                color: Some("#08101C".into()),
                max_width: Some(max_w),
                align: TextAlign::Center,
            },
            Mark::Text {
                id: "hw_text_fg".into(),
                position: Point {
                    x: center_x,
                    y: center_y,
                },
                text: clean.to_owned(),
                font: TextFont::Handwriting,
                font_size: Some(font_size),
                text_style: None,
                emphasized: true,
                color: Some("#FF3B5C".into()),
                max_width: Some(max_w),
                align: TextAlign::Center,
            },
        ];
        push_ink_stroke(&mut marks, "hw_under", &underline, 7.5, true, 2000.0);
        let _ = g.client.show(marks, GkSpace::Surface, None, None);
        crate::diag::record(
            "guide.handwrite_dispatched",
            serde_json::json!({
                "mode": "handwriting_text",
                "chars": clean.chars().count(),
                "surface": [surface_w, surface_h],
            }),
        );
    }

    /// Stream live incremental voice/assistant text deltas without restarting the
    /// typewriter animation from character 0. Appends a live `▍` caret while writing.
    pub fn stream_reply(&self, title: &str, body: &str, status_line: Option<&str>) {
        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        let body_trimmed = body.trim();
        if body_trimmed.is_empty() && status_line.is_none_or(|s| s.trim().is_empty()) {
            return;
        }
        g.active_title = title.trim().to_owned();
        g.active_body = body_trimmed.to_owned();
        if let Some(st) = status_line.map(str::trim).filter(|s| !s.is_empty()) {
            g.active_status = Some(st.to_owned());
        }
        g.streaming = true;
        if g.last_stream_emit.elapsed() < MIN_REPLY_STREAM_INTERVAL {
            return;
        }
        g.last_stream_emit = Instant::now();
        g.render(true, true);
    }

    /// Update only the live execution progress line while keeping any concurrent
    /// spoken/written reply visible in the same GuideKit card (parallel reply + action).
    pub fn update_status(&self, title: &str, status_line: &str) {
        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        let st = status_line.trim();
        if st.is_empty() {
            return;
        }
        if g.active_title.is_empty() || !g.streaming {
            g.active_title = title.trim().to_owned();
        }
        g.active_status = Some(st.to_owned());
        let has_body = !g.active_body.is_empty();
        let streaming = g.streaming;
        g.render(has_body, streaming);
    }

    /// Finalize a streamed reply (drops the live `▍` caret cleanly).
    pub fn finish_stream(&self, title: &str, final_text: Option<&str>) {
        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        if let Some(text) = final_text.map(str::trim).filter(|s| !s.is_empty()) {
            g.active_body = text.to_owned();
        }
        if !title.trim().is_empty() {
            g.active_title = title.trim().to_owned();
        }
        let was_streaming = g.streaming;
        g.streaming = false;
        if !g.active_body.is_empty() || g.active_status.is_some() {
            g.render(was_streaming, false);
        }
    }

    /// Clear the active GuideKit desktop reply card cleanly.
    pub fn clear(&self, reason: CancelReason) {
        self.write_gen.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut g) = self.inner.lock() {
            g.active_title.clear();
            g.active_body.clear();
            g.active_status = None;
            g.streaming = false;
            let _ = g.client.clear(reason);
        }
    }
}

impl WriterInner {
    fn render(&mut self, instant: bool, show_caret: bool) {
        let max_body_lines = if self.active_status.is_some() {
            REPLY_MAX_LINES - 1
        } else {
            REPLY_MAX_LINES
        };
        let mut lines = if self.active_body.is_empty() {
            Vec::new()
        } else {
            wrap_reply_lines(&self.active_body, REPLY_LINE_UNITS, max_body_lines)
        };
        if show_caret && let Some(last) = lines.last_mut() {
            last.push('▍');
        }
        if let Some(ref st) = self.active_status {
            let mut status_row = format!("→ {}", truncate_label(st, 30));
            if lines.is_empty() && show_caret {
                status_row.push('▍');
            }
            lines.push(status_row);
        }
        if lines.is_empty() {
            return;
        }
        // Position cleanly in the upper-center/right clear zone below the top
        // pill so on-screen text replies are immediately legible on 1180p..4K
        // screens while keeping the chat timeline as background audit history.
        let card_w = (self.width * 0.36).clamp(360.0, 480.0);
        let anchor_x = (self.width - card_w - 32.0).max(24.0);
        let anchor_y = (self.height * 0.11).clamp(74.0, 118.0);
        let title = (!self.active_title.is_empty()).then(|| self.active_title.clone());
        let mark = Mark::Reply {
            id: "skydive_desktop_reply".into(),
            anchor: None,
            position: Some(Point {
                x: anchor_x,
                y: anchor_y,
            }),
            width: Some(card_w),
            title,
            lines,
            interval_ms: 65,
            instant,
            tint: Some("#0D1524".into()),
            radius: 16.0,
            placement: Some(Placement::Right),
            motion: None,
        };
        let _ = self.client.show(vec![mark], GkSpace::Surface, None, None);
    }
}

fn push_ink_stroke(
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

fn build_handwriting_marks(strokes: &[Vec<Point>]) -> Vec<Mark> {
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

fn densify_polyline(pts: &[Point], max_step_px: f32) -> Vec<Point> {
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

fn build_underline_swoosh(x0: f32, x1: f32, y: f32) -> Vec<Point> {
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

type GlyphStroke = &'static [(f32, f32)];

fn glyph_strokes(ch: char) -> (f32, &'static [GlyphStroke]) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_reply_lines_respects_cjk_display_width_and_six_line_limit() {
        let short = wrap_reply_lines("好的，正在为你打开 Blender 并创建十个小球。", 36, 6); // i18n-allow
        assert!(!short.is_empty() && short.len() <= 2);

        let long = (1..=10)
            .map(|n| format!("第{n}行：这是用于验证 GuideKit 卡片换行截断的测试文本内容。")) // i18n-allow
            .collect::<Vec<_>>()
            .join("\n");
        let wrapped = wrap_reply_lines(&long, 36, 6);
        assert_eq!(wrapped.len(), 6);
        assert!(wrapped[5].ends_with('…'));
    }

    #[test]
    fn handwriting_strokes_generate_smooth_bounded_polylines_for_dcc_mcp() {
        let strokes = build_handwriting_strokes("DCC MCP", 960.0, 320.0, 960.0);
        // D(2) + C(1) + C(1) + M(1) + C(1) + P(2) + underline(1) = 9 strokes.
        assert_eq!(strokes.len(), 9);
        assert!(strokes.iter().all(|s| s.len() >= 8));
        for pt in strokes.iter().flatten() {
            assert!(pt.x > 300.0 && pt.x < 1620.0, "x out of bounds: {}", pt.x);
            assert!(pt.y > 160.0 && pt.y < 520.0, "y out of bounds: {}", pt.y);
        }
        let marks = build_handwriting_marks(&strokes);
        assert_eq!(marks.len(), 9);
        // Speed must be in pixels/sec (>= 1500 px/s), never a sub-1 fraction!
        for mark in marks {
            match mark {
                Mark::Brush { speed, .. } => assert!(speed.unwrap_or(0.0) >= 1500.0),
                other => panic!("expected Brush mark, got {other:?}"),
            }
        }
    }
}
