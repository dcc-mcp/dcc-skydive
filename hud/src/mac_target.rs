//! macOS only touches this application's own native windows.
use tao::{
    dpi::{PhysicalPosition, PhysicalSize},
    window::Window,
};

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
pub fn show_without_activation(window: &Window) {
    window.set_visible(true);
}
pub fn shortcuts(_callback: impl Fn(bool) + Send + 'static) -> (bool, bool) {
    (false, false)
}
