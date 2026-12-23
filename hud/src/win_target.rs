//! Only DCC Buddy's own windows and shortcuts. DCC-CUA owns all target I/O.
use tao::{platform::windows::WindowExtWindows, window::Window};
use windows_sys::Win32::UI::{
    Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, VK_ESCAPE, VK_SPACE,
    },
    WindowsAndMessaging::{
        GWL_EXSTYLE, GetMessageW, GetWindowLongPtrW, HWND_TOPMOST, SW_HIDE, SWP_NOACTIVATE,
        SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_HOTKEY, WS_EX_LAYERED,
        WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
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
pub fn show_without_activation(win: &Window) {
    // SAFETY: the panel is still owned by this event loop.
    unsafe {
        ShowWindow(
            win.hwnd() as _,
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE,
        );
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

pub fn shortcuts(callback: impl Fn(bool) + Send + 'static) -> (bool, bool) {
    let (tx, rx) = std::sync::mpsc::channel();
    // SAFETY: register solely on this thread. Windows unregisters both on process exit.
    std::thread::spawn(move || unsafe {
        let flags = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
        let show = RegisterHotKey(std::ptr::null_mut(), 1, flags, VK_SPACE as u32) != 0;
        let stop = RegisterHotKey(std::ptr::null_mut(), 2, flags, VK_ESCAPE as u32) != 0;
        let _ = tx.send((show, stop));
        let mut msg = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), WM_HOTKEY, WM_HOTKEY) > 0 {
            callback(msg.wParam == 2)
        }
    });
    rx.recv().unwrap_or_default()
}
