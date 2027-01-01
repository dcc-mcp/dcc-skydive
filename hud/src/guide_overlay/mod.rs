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
use guidekit_client::{GuideKitClient, WindowFollowOptions, surface};
use guidekit_overlay::{EmbeddedOverlay, EmbeddedOverlayConfig};

#[cfg(windows)]
use dcc_cua_sdk::native::{TrajectoryEvent, TrajectoryPhase};

const MIN_STREAM_INTERVAL: Duration = Duration::from_millis(16); // ~60 Hz
const MIN_REPLY_STREAM_INTERVAL: Duration = Duration::from_millis(75);
const REPLY_MAX_LINES: usize = 6;
const REPLY_LINE_UNITS: usize = 36;
const COMPANION_SPRITE_SIZE_DIPS: f32 = 54.0;
/// Skydive.exe (`ev_5a0402e9…`) spring settle horizon: hide the agent cursor and
/// restore the native OS cursor automatically once pointer motion settles.
const AGENT_CURSOR_IDLE_HIDE_MS: u64 = 480;

static DESKTOP_WRITER_HWND: AtomicU64 = AtomicU64::new(0);
static LAST_CURSOR_SCREEN: OnceLock<Mutex<Option<[i32; 2]>>> = OnceLock::new();
static SYSTEM_CURSOR_HIDDEN: AtomicBool = AtomicBool::new(false);

/// Clean display title for the active agent profile (strips technical asset suffixes
/// like `"·头像"` / `" · 头像"` so HUD banners never print meaningless asset labels).
fn clean_agent_title(raw: &str) -> String {
    let base = raw
        .split(['·', '|'])
        .next()
        .map(str::trim)
        .unwrap_or("")
        .trim();
    if base.is_empty() {
        "DCC Buddy".to_owned()
    } else {
        base.to_owned()
    }
}

/// Skydive-aligned `SystemCursorVisibility` (`Magnification.dll` `MagInitialize` +
/// `MagShowSystemCursor`, `0x140a73b23`) so human and agent cursors stay strictly
/// separated with zero double-cursor ghosting. Automatically restores the OS cursor
/// whenever a gesture settles, the human touches the mouse, or the overlay drops.
#[cfg(windows)]
mod system_cursor {
    use super::SYSTEM_CURSOR_HIDDEN;
    use std::ffi::c_void;
    use std::sync::{OnceLock, atomic::Ordering};

    type MagInitializeFn = unsafe extern "system" fn() -> i32;
    type MagShowSystemCursorFn = unsafe extern "system" fn(i32) -> i32;

    struct MagApi {
        show: MagShowSystemCursorFn,
    }

    unsafe extern "system" {
        fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
    }

    fn api() -> Option<&'static MagApi> {
        static API: OnceLock<Option<MagApi>> = OnceLock::new();
        API.get_or_init(|| {
            if std::env::var("DCC_BUDDY_KEEP_SYSTEM_CURSOR")
                .ok()
                .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
            {
                return None;
            }
            let name: Vec<u16> = "Magnification.dll\0".encode_utf16().collect();
            let hmod = unsafe { LoadLibraryW(name.as_ptr()) };
            if hmod.is_null() {
                return None;
            }
            let init_ptr = unsafe { GetProcAddress(hmod, c"MagInitialize".as_ptr().cast()) };
            let show_ptr = unsafe { GetProcAddress(hmod, c"MagShowSystemCursor".as_ptr().cast()) };
            if init_ptr.is_null() || show_ptr.is_null() {
                return None;
            }
            let init: MagInitializeFn = unsafe { std::mem::transmute(init_ptr) };
            let show: MagShowSystemCursorFn = unsafe { std::mem::transmute(show_ptr) };
            if unsafe { init() } == 0 {
                return None;
            }
            Some(MagApi { show })
        })
        .as_ref()
    }

    pub fn set_visible(visible: bool) {
        let want_hidden = !visible;
        let prev_hidden = SYSTEM_CURSOR_HIDDEN.swap(want_hidden, Ordering::AcqRel);
        if prev_hidden == want_hidden {
            return;
        }
        if let Some(m) = api() {
            unsafe {
                let _ = (m.show)(if visible { 1 } else { 0 });
            }
        }
    }
}

#[cfg(not(windows))]
mod system_cursor {
    pub fn set_visible(_visible: bool) {}
}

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

/// Process-wide singleton `DesktopGuideWriter` shared between the HUD `App` and
/// headless/CLI visual execution gates (`takeover`, `safety`, `Step::Ask`) so
/// user-action notes render cleanly on-screen with zero duplicate GPU overlays.
pub fn shared_desktop_writer() -> Option<DesktopGuideWriter> {
    if cfg!(test) {
        return None;
    }
    static SHARED: OnceLock<Mutex<Option<DesktopGuideWriter>>> = OnceLock::new();
    let cell = SHARED.get_or_init(|| Mutex::new(None));
    let mut guard = cell.lock().ok()?;
    if guard.is_none() {
        *guard = DesktopGuideWriter::start();
    }
    guard.clone()
}

/// Render a prominent capture-excluded note directly on the desktop screen
/// whenever the agent yields or needs manual user assistance (login, confirmation,
/// takeover pause, or ambiguity).
pub fn write_action_note(title: &str, body: &str) {
    if cfg!(test) || body.trim().is_empty() {
        return;
    }
    if let Some(writer) = shared_desktop_writer() {
        writer.write_screen_note(title, body);
    }
}

/// Clear any active on-screen user-action note when automation resumes or stops.
pub fn clear_action_note() {
    if cfg!(test) {
        return;
    }
    if let Some(writer) = shared_desktop_writer() {
        writer.clear(CancelReason::StepChange);
    }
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
    cursor_idle_gen: Arc<AtomicU64>,
}

/// Thread-safe handle to a live in-process GuideKit 60fps GPU overlay.
#[derive(Clone)]
pub struct GuideOverlay {
    overlay_pid: u32,
    overlay_hwnd: u64,
    inner: Arc<Mutex<Inner>>,
}

/// Per-target-window `StatusPill` defaults to **disabled** (`false`) so `dcc-skydive`
/// strictly mirrors native `Skydive.exe` (`ActivityPillWindows` vs `CursorOverlayWindows`):
/// there is ONLY ONE system-wide Dynamic Island, and target process windows render
/// ONLY the separated Agent Cursor + 105 ms motion trail + click ripples + ink strokes.
fn target_status_pill_enabled() -> bool {
    std::env::var("DCC_BUDDY_TARGET_STATUS_PILL")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
}

/// Compute a centered, ultra-compact single-line top HUD anchor for
/// `Mark::StatusPill` so it nests cleanly in the empty middle of the target
/// window's title/header bar without ever overlapping app navigation controls.
fn top_hud_pill_position(rect: [i32; 4], title: &str, detail: Option<&str>) -> Point {
    let w = rect[2].max(200) as f32;
    let title_units: f32 = title
        .chars()
        .map(|c| if c.is_ascii() { 7.6 } else { 13.8 })
        .sum();
    let detail_units: f32 = detail
        .map(|d| {
            d.chars()
                .map(|c| if c.is_ascii() { 6.8 } else { 12.2 })
                .sum()
        })
        .unwrap_or(0.0);
    let est_w = (title_units.max(detail_units) + 64.0).clamp(124.0, (w * 0.34).clamp(160.0, 280.0));
    let x = ((w - est_w) * 0.5).clamp(24.0, (w - est_w - 24.0).max(24.0));
    Point { x, y: 8.0 }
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
        let info = embedded.info().clone();
        let overlay_hwnd = embedded.overlay_hwnd() as u64;
        let overlay_arc = Arc::new(embedded);

        let w = (if info.width >= 64 {
            info.width as i32
        } else {
            rect[2].max(64)
        }) as f32;
        let h = (if info.height >= 64 {
            info.height as i32
        } else {
            rect[3].max(64)
        }) as f32;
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
                cursor_idle_gen: Arc::new(AtomicU64::new(0)),
            })),
        };
        Some(handle)
    }

    /// Schedule automatic Skydive settle fade-out: if no further agent pointer
    /// events arrive within `AGENT_CURSOR_IDLE_HIDE_MS` (~480 ms), cleanly hide
    /// the agent cursor and restore the human's native OS cursor.
    fn arm_cursor_idle_restore(&self, generation: u64) {
        let inner = Arc::clone(&self.inner);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(AGENT_CURSOR_IDLE_HIDE_MS));
            let Ok(mut g) = inner.lock() else {
                system_cursor::set_visible(true);
                return;
            };
            if g.cursor_idle_gen.load(Ordering::Acquire) != generation {
                return;
            }
            g.stroke_points.clear();
            system_cursor::set_visible(true);
            let marks = g.status_pill_only_marks();
            if marks.is_empty() {
                let _ = g.client.clear(CancelReason::Stop);
            } else {
                let _ = g.client.show(marks, GkSpace::Surface, None, None);
            }
        });
    }

    /// Immediately restore human OS cursor ownership when an agent gesture ends
    /// or is interrupted by the user (`human_interrupted == true` restores in `< 1 ms`).
    pub fn on_gesture_finished(&self, human_interrupted: bool) {
        let Ok(mut g) = self.inner.lock() else {
            system_cursor::set_visible(true);
            return;
        };
        if human_interrupted {
            g.cursor_idle_gen.fetch_add(1, Ordering::AcqRel);
            g.stroke_points.clear();
            g.click_pose_until = None;
            system_cursor::set_visible(true);
            let marks = g.status_pill_only_marks();
            if marks.is_empty() {
                let _ = g.client.clear(CancelReason::Stop);
            } else {
                let _ = g.client.show(marks, GkSpace::Surface, None, None);
            }
        } else {
            let idle_gen = g.cursor_idle_gen.fetch_add(1, Ordering::AcqRel) + 1;
            drop(g);
            self.arm_cursor_idle_restore(idle_gen);
        }
    }

    #[must_use]
    pub const fn pid(&self) -> u32 {
        self.overlay_pid
    }

    #[must_use]
    pub const fn hwnd(&self) -> u64 {
        self.overlay_hwnd
    }

    /// Update the tracked window bounds and show ONLY a sleek single-line top
    /// `Working` status pill while the VLM thinks—never dumping the raw user
    /// prompt onto the target window and always keeping the human OS cursor visible.
    pub fn show_thinking(&self, rect: [i32; 4], _goal: &str) {
        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        g.cursor_idle_gen.fetch_add(1, Ordering::AcqRel);
        system_cursor::set_visible(true);
        g.update_rect(rect);
        g.goal.clear();
        g.stroke_points.clear();
        g.active_note = None;

        if !target_status_pill_enabled() {
            let _ = g.client.clear(CancelReason::Stop);
            return;
        }
        let agent = clean_agent_title(&g.cursor_profile.name);
        let phase = tr!("ui.overlay.phase_thinking");
        let compact_title = format!("{agent} · {phase}");
        let pill_pos = top_hud_pill_position(g.rect, &compact_title, None);
        let marks = vec![status_pill_mark(
            "skydive_status",
            pill_pos,
            StatusPillVariant::Working,
            compact_title,
            None,
            &g.cursor_profile.accent,
        )];
        let _ = g.client.show(marks, GkSpace::Surface, None, None);
    }

    /// Skydive-aligned live human takeover: immediately restore 100% native OS
    /// human cursor ownership, hide the Agent cursor completely (zero cursor
    /// overlap or mouse-chasing), and show only a clean single-line paused pill.
    pub fn show_paused(&self, rect: [i32; 4], _note: &str) {
        let Ok(mut g) = self.inner.lock() else {
            system_cursor::set_visible(true);
            return;
        };
        g.cursor_idle_gen.fetch_add(1, Ordering::AcqRel);
        system_cursor::set_visible(true);
        g.update_rect(rect);
        g.stroke_points.clear();
        g.click_pose_until = None;
        g.active_note = None;

        if !target_status_pill_enabled() {
            let _ = g.client.clear(CancelReason::Stop);
            return;
        }
        let paused_title = tr!("ui.cursor.paused");
        let pill_pos = top_hud_pill_position(g.rect, &paused_title, None);
        let marks = vec![status_pill_mark(
            "skydive_paused",
            pill_pos,
            StatusPillVariant::Notice,
            paused_title,
            None,
            "#F59E0B",
        )];
        let _ = g.client.show(marks, GkSpace::Surface, None, None);
    }

    /// Update the sleek single-line top-center status pill right before executing
    /// a step—never rendering wide two-line banners or pre-flight canvas clutter.
    pub fn show_preview(
        &self,
        rect: [i32; 4],
        badge: &str,
        purpose: &str,
        _point_norm: Option<[u16; 2]>,
        _stroke_norm: Option<&[[u16; 2]]>,
    ) {
        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        g.update_rect(rect);
        g.stroke_points.clear();
        let short_label = if purpose.trim().is_empty() {
            truncate_label(badge, 16)
        } else {
            truncate_label(purpose, 16)
        };
        g.active_note = Some((short_label.clone(), String::new()));
        if !target_status_pill_enabled() {
            return;
        }
        let accent = g.cursor_profile.accent.clone();

        let pill_pos = top_hud_pill_position(g.rect, &short_label, None);
        let marks = vec![status_pill_mark(
            "skydive_status",
            pill_pos,
            StatusPillVariant::Working,
            short_label,
            None,
            &accent,
        )];
        let _ = g.client.show(marks, GkSpace::Surface, None, None);
    }

    /// Consume a live real-time `TrajectoryEvent` from `dcc-cua-sdk` and render
    /// Skydive-aligned Agent pointer flight (`MagShowSystemCursor(FALSE)` while
    /// moving/clicking, zero meaningless text labels, 105 ms fading GPU comet
    /// trail/smear, damped `TapBurst` click ripples, and 480 ms settle hide).
    #[cfg(windows)]
    pub fn on_trajectory(&self, ev: TrajectoryEvent) {
        // Pure keyboard events should not hide the human cursor or spawn a phantom pointer.
        if matches!(ev.phase, TrajectoryPhase::KeyPress) {
            return;
        }
        let next_gen = {
            let Ok(mut g) = self.inner.lock() else {
                return;
            };
            let critical = matches!(
                ev.phase,
                TrajectoryPhase::PressDown | TrajectoryPhase::ReleaseUp | TrajectoryPhase::Scroll
            );
            if !critical && g.last_emit.elapsed() < MIN_STREAM_INTERVAL {
                return;
            }
            let now = Instant::now();
            g.last_emit = now;

            // Agent owns the pointer during active motion: hide native OS arrow cleanly.
            system_cursor::set_visible(false);
            let idle_gen = g.cursor_idle_gen.fetch_add(1, Ordering::AcqRel) + 1;

            let local = Point {
                x: (ev.x - g.rect[0]) as f32,
                y: (ev.y - g.rect[1]) as f32,
            };
            g.last_cursor = Some(local);
            remember_cursor_screen(ev.x, ev.y);
            let accent = g.cursor_profile.accent.clone();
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
                        radius: Some(28.0),
                        duration_ms: 380,
                        color: Some("#59DDB1".into()),
                    });
                }
                TrajectoryPhase::DragMove => {
                    if g.stroke_points
                        .last()
                        .is_none_or(|p| (p.x - local.x).hypot(p.y - local.y) >= 3.0)
                    {
                        g.stroke_points.push(local);
                    }
                }
                TrajectoryPhase::ReleaseUp => {
                    if g.stroke_points.len() < 2 {
                        g.ripple_seq = g.ripple_seq.saturating_add(1);
                        marks.push(Mark::Ripple {
                            id: format!("skydive_ripple_{}", g.ripple_seq),
                            anchor: None,
                            position: Some(local),
                            radius: Some(30.0),
                            duration_ms: 380,
                            color: Some(accent.clone()),
                        });
                    }
                    g.stroke_points.clear();
                }
                _ => {}
            }

            if target_status_pill_enabled()
                && let Some((ref label, _)) = g.active_note
            {
                let pill_pos = top_hud_pill_position(g.rect, label, None);
                marks.push(status_pill_mark(
                    "skydive_status",
                    pill_pos,
                    StatusPillVariant::Working,
                    label.clone(),
                    None,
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
            let skin_state = match ev.phase {
                TrajectoryPhase::PressDown => "click",
                TrajectoryPhase::ReleaseUp if in_click_pose => "click",
                TrajectoryPhase::DragMove => "drag",
                TrajectoryPhase::Scroll => "scroll",
                TrajectoryPhase::Approach => "app",
                TrajectoryPhase::ReleaseUp | TrajectoryPhase::Hover | TrajectoryPhase::KeyPress => {
                    "idle"
                }
            };
            marks.push(companion_pointer(
                local,
                ptr_state,
                button,
                &g.cursor_profile,
                skin_state,
            ));

            let _ = g.client.show(marks, GkSpace::Surface, None, None);
            matches!(
                ev.phase,
                TrajectoryPhase::ReleaseUp | TrajectoryPhase::Hover | TrajectoryPhase::Scroll
            )
            .then_some(idle_gen)
        };
        if let Some(idle_gen) = next_gen {
            self.arm_cursor_idle_restore(idle_gen);
        }
    }

    /// Clear all active GuideKit marks with an explicit lifecycle reason.
    #[allow(dead_code)]
    pub fn clear(&self, reason: CancelReason) {
        system_cursor::set_visible(true);
        if let Ok(mut g) = self.inner.lock() {
            g.cursor_idle_gen.fetch_add(1, Ordering::AcqRel);
            g.stroke_points.clear();
            g.active_note = None;
            let _ = g.client.clear(reason);
        }
    }

    /// Cleanly clear and stop the in-process DirectComposition overlay thread.
    pub fn stop(&self) {
        system_cursor::set_visible(true);
        if let Ok(mut g) = self.inner.lock() {
            g.cursor_idle_gen.fetch_add(1, Ordering::AcqRel);
            let _ = g.client.clear(CancelReason::Stop);
            let _ = g.overlay.clear();
        }
    }
}

impl Inner {
    fn status_pill_only_marks(&self) -> Vec<Mark> {
        if target_status_pill_enabled()
            && let Some((ref label, _)) = self.active_note
        {
            let pill_pos = top_hud_pill_position(self.rect, label, None);
            return vec![status_pill_mark(
                "skydive_status",
                pill_pos,
                StatusPillVariant::Working,
                label.clone(),
                None,
                &self.cursor_profile.accent,
            )];
        }
        Vec::new()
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
        self.cursor_idle_gen.fetch_add(1, Ordering::AcqRel);
        system_cursor::set_visible(true);
        let _ = self.client.clear(CancelReason::Stop);
        let _ = self.overlay.clear();
    }
}

fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> String {
    let trimmed = text.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_owned();
    }
    let ellipsis = '…';
    let budget = max_bytes.saturating_sub(ellipsis.len_utf8());
    let mut out = String::new();
    for ch in trimmed.chars() {
        if out.len() + ch.len_utf8() > budget {
            break;
        }
        out.push(ch);
    }
    out.push(ellipsis);
    out
}

fn status_pill_mark(
    id: &str,
    position: Point,
    variant: StatusPillVariant,
    title: impl Into<String>,
    detail: Option<String>,
    accent: &str,
) -> Mark {
    let raw_title = title.into();
    let safe_title = truncate_utf8_bytes(
        if raw_title.trim().is_empty() {
            "DCC Buddy"
        } else {
            raw_title.as_str()
        },
        60,
    );
    let safe_detail = detail
        .map(|d| truncate_utf8_bytes(&d, 148))
        .filter(|d| !d.trim().is_empty());
    Mark::StatusPill {
        id: id.into(),
        anchor: None,
        position: Some(position),
        variant,
        title: safe_title,
        detail: safe_detail,
        // GuideKit `validate_mark` requires countdown_ms in 200..=30_000.
        countdown_ms: 3000,
        color: Some(accent.to_owned()),
        dismissible: false,
    }
}

fn companion_pointer(
    position: Point,
    state: PointerState,
    button: Option<PointerButton>,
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
        // Never attach meaningless static role text ("小L·头像") to the agent pointer.
        label: None,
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

mod ink;
use ink::{build_handwriting_marks, build_underline_swoosh, push_ink_stroke};
pub(crate) use ink::{build_handwriting_strokes, wrap_reply_lines};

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

    #[test]
    fn status_pill_mark_passes_guidekit_schema_validation_with_long_cjk() {
        let pill = status_pill_mark(
            "skydive_status",
            top_hud_pill_position(
                [0, 0, 1080, 740],
                "这是一个非常长的中文标题用来测试字节上限", // i18n-allow
                None,
            ),
            StatusPillVariant::Working,
            "这是一个非常长的中文标题用来测试字节上限超过六十四字节的情况", // i18n-allow
            Some(
                "正在使用实时视觉伺服跟踪移动目标并在结束后点击对应位置，确保不超出字节限制。" // i18n-allow
                    .repeat(3),
            ),
            "#59DDB1",
        );
        let surf = surface("test-surface", 1080.0, 740.0, Theme::Dark, true);
        let mut client = GuideKitClient::to_writer("dcc-skydive-test", surf, Vec::<u8>::new());
        client.set_best_effort(false);
        let (frame, _) = client
            .show(vec![pill], GkSpace::Surface, None, None)
            .expect("StatusPill with long CJK text must pass guidekit validation");
        assert_eq!(frame.items.len(), 1);
    }

    #[test]
    fn agent_pointer_omits_meaningless_label_and_cleans_avatar_title() {
        assert_eq!(clean_agent_title("小L·头像"), "小L");
        assert_eq!(clean_agent_title("小L · 头像"), "小L");
        assert_eq!(clean_agent_title("DCC Buddy"), "DCC Buddy");
        assert_eq!(clean_agent_title(""), "DCC Buddy");

        let profile = crate::cursor_registry::ActiveCursorProfile::default();
        let mark = companion_pointer(
            Point { x: 100.0, y: 200.0 },
            PointerState::Hover,
            None,
            &profile,
            "idle",
        );
        match mark {
            Mark::Pointer {
                label,
                trail,
                smear,
                ..
            } => {
                assert!(
                    label.is_none(),
                    "agent pointer must not show meaningless text"
                );
                assert_eq!(trail, Some(true));
                assert_eq!(smear, Some(true));
            }
            other => panic!("expected Pointer mark, got {other:?}"),
        }
    }
}
