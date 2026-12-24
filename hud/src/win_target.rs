//! Only DCC Buddy's own windows. DCC-CUA owns all target I/O.
use tao::{platform::windows::WindowExtWindows, window::Window};
use windows_sys::Win32::{
    Foundation::POINT,
    Graphics::Gdi::{
        CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, RGN_OR, SetWindowRgn,
    },
    UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW,
        GetWindowThreadProcessId, HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOPMOST, SW_HIDE,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos,
        ShowWindow, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
    },
};

pub fn configure_overlay(win: &Window) {
    let hwnd = win.hwnd() as _;
    // SAFETY: the owning event loop retains this exact WebView window during both calls.
    unsafe {
        let flags = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            flags | (WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT) as isize,
        );
    }
}
pub fn ensure_topmost(win: &Window) {
    let hwnd = win.hwnd() as _;
    let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
    // SAFETY: the owning event loop retains this live panel HWND.
    unsafe {
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
    }
}
pub fn show_without_activation(win: &Window) {
    // SAFETY: the panel is still owned by this event loop.
    unsafe {
        ShowWindow(
            win.hwnd() as _,
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE,
        );
    }
    ensure_topmost(win);
}

/// Read physical cursor coordinates so multi-step execution can immediately
/// pause if the human user takes over the mouse between agent steps.
pub fn cursor_position() -> Option<(i32, i32)> {
    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: Win32 read-only cursor query into stack-allocated POINT.
    unsafe { (GetCursorPos(&mut pt) != 0).then_some((pt.x, pt.y)) }
}

/// Returns true only when this process's own window currently holds OS focus.
/// Never triggers when the user switches to another external application.
pub fn foreground_is_self() -> bool {
    // SAFETY: Win32 read-only foreground query on current desktop.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        pid != 0 && pid == std::process::id()
    }
}

/// Keep capture and hotkeys alive while giving the authorized app a clear
/// physical input path. Only move our own panel, never the target window.
pub fn yield_pointer(win: &Window, active: bool) {
    let hwnd = win.hwnd() as _;
    let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
    // SAFETY: the event loop owns the live panel and uses no external HWND.
    unsafe {
        if active {
            // Strip WS_EX_TOPMOST (including owned WebView2 popups) before
            // moving to the bottom of Z-order so dcc-cua's occlusion fence
            // never sees our panel above the target window.
            SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
            SetWindowPos(hwnd, HWND_BOTTOM, 0, 0, 0, 0, flags);
        } else {
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
        }
    }
}

/// Keep one stable, recordable native window. Exclude the empty space above
/// the cat from OS hit testing, not merely from DOM pointer events.
pub fn shape(win: &Window, rects: &[[f64; 5]]) {
    let factor = win.scale_factor();
    let size = win.inner_size();
    let (dx, dy) = match (win.outer_position(), win.inner_position()) {
        (Ok(outer), Ok(inner)) => (inner.x - outer.x, inner.y - outer.y),
        _ => (0, 0),
    };
    if rects.is_empty() || rects.len() > 10 {
        return;
    }
    // SAFETY: native regions are created on the owning thread. Windows takes
    // ownership of the union only if SetWindowRgn succeeds.
    unsafe {
        let union = CreateRectRgn(0, 0, 0, 0);
        if union.is_null() {
            return;
        }
        let mut any = false;
        for &[x, y, w, h, r] in rects {
            let px = |n: f64| (n * factor).round() as i32;
            let right = px(x + w).min(size.width as i32);
            let bottom = px(y + h).min(size.height as i32);
            if right <= px(x) || bottom <= px(y) {
                continue;
            }
            let part = CreateRoundRectRgn(
                px(x).max(0) + dx,
                px(y).max(0) + dy,
                right + dx,
                bottom + dy,
                px(r * 2.),
                px(r * 2.),
            );
            if !part.is_null() {
                any |= CombineRgn(union, union, part, RGN_OR) > 0;
                DeleteObject(part);
            }
        }
        if !any || SetWindowRgn(win.hwnd() as _, union, 1) == 0 {
            DeleteObject(union);
        }
    }
}
pub fn overlay(win: &Window, rect: Option<[i32; 4]>) {
    let hwnd = win.hwnd() as _;
    // SAFETY: this handle belongs to the live click-through window and uses physical pixels.
    unsafe {
        if let Some([x, y, w, h]) = rect {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        } else {
            ShowWindow(hwnd, SW_HIDE);
        }
    }
}
