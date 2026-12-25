//! macOS and Linux only touch this application's own native windows.
use tao::{
    dpi::{PhysicalPosition, PhysicalSize},
    window::Window,
};

pub fn set_capture_excluded(_window: &Window, _excluded: bool) -> bool {
    false
}
pub fn configure_overlay(window: &Window) {
    window
        .set_ignore_cursor_events(true)
        .expect("click-through guidance is required");
    window.set_focusable(false);
}
pub fn overlay(window: &Window, rect: Option<[i32; 4]>) {
    if let Some([x, y, w, h]) = rect {
        window.set_outer_position(PhysicalPosition::new(x, y));
        window.set_inner_size(PhysicalSize::new(w as u32, h as u32));
    }
    window.set_visible(rect.is_some());
}
pub fn ensure_topmost(window: &Window) {
    window.set_always_on_top(true);
}
pub fn rejoin_topmost(window: &Window) {
    window.set_always_on_top(true);
}
pub fn show_without_activation(window: &Window) {
    window.set_visible(true);
    ensure_topmost(window);
}
pub fn cursor_position() -> Option<(i32, i32)> {
    None
}
pub fn process_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        pid != 0 && std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        false
    }
}
pub fn retire_previous_standalone(_title: &str) -> Vec<u32> {
    Vec::new()
}
pub fn consume_retire_flag(_window: &Window) -> bool {
    false
}
pub fn alt_f4_down() -> bool {
    false
}
pub fn foreground_hwnd() -> Option<u64> {
    None
}
pub fn foreground_is_self() -> bool {
    false
}
pub fn foreground_is_shell() -> bool {
    false
}
pub fn yield_pointer(window: &Window, active: bool) {
    window.set_always_on_top(!active);
}
pub fn shape(window: &Window, rects: &[[f64; 5]]) {
    // Keep the lower center fixed when a sheet expands above the launcher.
    // The WebView always measures its contents in logical pixels.
    let scale = window.scale_factor();
    let size = window.inner_size();
    let width = rects
        .iter()
        .map(|r| r[2])
        .fold(156.0_f64, f64::max)
        .clamp(156., super::WIDTH);
    let height = rects
        .iter()
        .map(|r| r[1])
        .fold(size.height as f64 / scale, f64::min);
    let height = (size.height as f64 / scale - height + 8.).clamp(144., super::OPEN);
    let new = PhysicalSize::new(
        (width * scale).round() as u32,
        (height * scale).round() as u32,
    );
    if size != new
        && let Ok(pos) = window.outer_position()
    {
        window.set_inner_size(new);
        window.set_outer_position(PhysicalPosition::new(
            pos.x + (size.width as i32 - new.width as i32) / 2,
            pos.y + size.height as i32 - new.height as i32,
        ));
    }
}
