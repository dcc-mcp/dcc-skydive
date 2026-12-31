//! Only DCC Buddy's own windows. DCC-CUA owns all target I/O.
use std::{
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::Path,
    time::{Duration, Instant},
};
use tao::{platform::windows::WindowExtWindows, window::Window};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM, POINT, WAIT_TIMEOUT},
    Graphics::Gdi::{
        CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, RGN_OR, SetWindowRgn,
    },
    System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        QueryFullProcessImageNameW, WaitForSingleObject,
    },
    UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F4, VK_MENU},
    UI::WindowsAndMessaging::{
        EnumWindows, GA_ROOT, GA_ROOTOWNER, GW_OWNER, GWL_EXSTYLE, GetAncestor, GetClassNameW,
        GetCursorPos, GetForegroundWindow, GetPropW, GetWindow, GetWindowLongPtrW, GetWindowTextW,
        GetWindowThreadProcessId, HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOPMOST, PostMessageW,
        RemovePropW, SW_HIDE, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_SHOWWINDOW, SetPropW, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos,
        ShowWindow, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_CLOSE, WS_EX_APPWINDOW, WS_EX_LAYERED,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    },
};

/// Returns true when the given OS process ID is currently running.
pub fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: read-only process liveness probe; handle is closed before returning.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let alive = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
        CloseHandle(handle);
        alive
    }
}

fn process_is_voice_exe(pid: u32) -> bool {
    // SAFETY: read-only executable path query for `pid`; handle is closed before returning.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) != 0;
        CloseHandle(handle);
        if !ok || len == 0 {
            return false;
        }
        let path = OsString::from_wide(&buf[..len as usize]);
        Path::new(&path)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| {
                n.eq_ignore_ascii_case("dcc-skydive.exe")
                    || n.eq_ignore_ascii_case("dcc-buddy-voice.exe")
            })
    }
}

/// Win32 window property placed exclusively on standalone `dcc-skydive.exe`
/// instances so `--target` / `--desktop` / `--voice-files` sessions are never
/// retired when a new standalone window launches.
const STANDALONE_PROP: &str = "DCCBuddy.Voice.Standalone";
const RETIRE_PROP: &str = "DCCBuddy.Voice.Retire";

fn prop_utf16(name: &str) -> Vec<u16> {
    std::ffi::OsStr::new(name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn standalone_prop_utf16() -> Vec<u16> {
    prop_utf16(STANDALONE_PROP)
}

/// Tag this window as a standalone voice instance.
pub fn mark_standalone(win: &Window) {
    let prop = standalone_prop_utf16();
    let hwnd = win.hwnd() as _;
    // SAFETY: `win` owns `hwnd`, `prop` is NUL-terminated UTF-16 valid for the call.
    unsafe {
        SetPropW(hwnd, prop.as_ptr(), 1usize as _);
    }
}

/// Check and clear the cooperative retire flag placed by a newer standalone instance.
pub fn consume_retire_flag(win: &Window) -> bool {
    let prop = prop_utf16(RETIRE_PROP);
    let hwnd = win.hwnd() as _;
    // SAFETY: `win` owns `hwnd`, `prop` is NUL-terminated UTF-16 valid for both calls.
    unsafe {
        let marked = !GetPropW(hwnd, prop.as_ptr()).is_null();
        if marked {
            RemovePropW(hwnd, prop.as_ptr());
        }
        marked
    }
}

/// Returns true when Alt+F4 is currently held on the keyboard.
pub fn alt_f4_down() -> bool {
    // SAFETY: read-only OS keyboard state query.
    unsafe { GetAsyncKeyState(VK_MENU as i32) < 0 && GetAsyncKeyState(VK_F4 as i32) < 0 }
}

struct WindowCollector {
    expected_title: Vec<u16>,
    standalone_prop: Vec<u16>,
    self_pid: u32,
    matches: Vec<(HWND, u32)>,
}

unsafe extern "system" fn collect_voice_windows(hwnd: HWND, lparam: LPARAM) -> i32 {
    // SAFETY: `lparam` is a valid pointer to `WindowCollector` for the synchronous `EnumWindows` call.
    let collector = unsafe { &mut *(lparam as *mut WindowCollector) };
    let mut pid = 0u32;
    // SAFETY: Win32 read-only window PID and title queries on enumerated top-level HWND.
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    if pid == 0 || pid == collector.self_pid {
        return 1;
    }
    let mut title = [0u16; 128];
    // SAFETY: stack buffer of 128 UTF-16 code units.
    let len = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) };
    if len <= 0 || title[..len as usize] != collector.expected_title[..] {
        return 1;
    }
    // Only retire windows explicitly tagged as standalone instances; never touch
    // `--target`, `--desktop`, or `--voice-files` sessions sharing the same title.
    // SAFETY: `collector.standalone_prop` is NUL-terminated UTF-16; read-only property probe.
    let is_standalone = unsafe { !GetPropW(hwnd, collector.standalone_prop.as_ptr()).is_null() };
    if is_standalone && process_is_voice_exe(pid) {
        collector.matches.push((hwnd, pid));
    }
    1
}

/// Cooperatively close any previous standalone `dcc-skydive.exe` window so
/// global hotkeys and the owned CueMesh service lock hand off cleanly across
/// upgrades or accidental double-launches.
pub fn retire_previous_standalone(title: &str) -> Vec<u32> {
    let mut collector = WindowCollector {
        expected_title: std::ffi::OsStr::new(title).encode_wide().collect(),
        standalone_prop: standalone_prop_utf16(),
        self_pid: std::process::id(),
        matches: Vec::new(),
    };
    // SAFETY: synchronous Win32 window enumeration with stack-owned collector pointer.
    unsafe {
        EnumWindows(Some(collect_voice_windows), (&raw mut collector) as LPARAM);
    }
    let retire_prop = prop_utf16(RETIRE_PROP);
    let mut pids = Vec::new();
    for (hwnd, pid) in collector.matches {
        if !pids.contains(&pid) {
            pids.push(pid);
        }
        // SAFETY: mark and send cooperative WM_CLOSE to a verified `dcc-skydive.exe` top-level window.
        unsafe {
            SetPropW(hwnd, retire_prop.as_ptr(), 1usize as _);
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    for &pid in &pids {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        // SAFETY: wait for the previous standalone instance to finish graceful shutdown.
        unsafe {
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if !handle.is_null() {
                WaitForSingleObject(handle, remaining.as_millis() as u32);
                CloseHandle(handle);
            }
        }
    }
    pids
}

/// Exclude a click-through overlay window from Windows screen capture
/// (DWM/DXGI/WGC) so observation frames never contain our own reticle.
pub fn exclude_from_capture(win: &Window) -> bool {
    set_capture_excluded(win, true)
}

/// Dynamically toggle Windows screen-capture exclusion (DWM/DXGI/WGC) on
/// our own floating window so the top-center execution island never appears
/// in target observation frames while normal chat/idle views remain recordable.
pub fn set_capture_excluded(win: &Window, excluded: bool) -> bool {
    let hwnd = win.hwnd() as _;
    let affinity = if excluded {
        WDA_EXCLUDEFROMCAPTURE
    } else {
        WDA_NONE
    };
    // SAFETY: `win` owns `hwnd` for the duration of this synchronous call.
    unsafe { SetWindowDisplayAffinity(hwnd, affinity) != 0 }
}

/// Strip the taskbar button from the floating HUD window (`WS_EX_TOOLWINDOW`
/// without `WS_EX_APPWINDOW`) while keeping full interactive input and
/// always-on-top behavior on the desktop HUD itself.
pub fn hide_from_taskbar(win: &Window) {
    let hwnd = win.hwnd() as _;
    // SAFETY: the owning event loop retains this hidden top-level HUD window.
    unsafe {
        let flags = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let next = (flags | WS_EX_TOOLWINDOW as isize) & !(WS_EX_APPWINDOW as isize);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
    }
}

pub fn configure_overlay(win: &Window) {
    let hwnd = win.hwnd() as _;
    // SAFETY: the owning event loop retains this exact WebView window during both calls.
    unsafe {
        let flags = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let next = (flags
            | (WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW) as isize)
            & !(WS_EX_APPWINDOW as isize);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
    }
    let _ = exclude_from_capture(win);
}
pub fn ensure_topmost(win: &Window) {
    let hwnd = win.hwnd() as _;
    let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
    // SAFETY: the owning event loop retains this live panel HWND.
    unsafe {
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
    }
}
pub fn rejoin_topmost(win: &Window) {
    let hwnd = win.hwnd() as _;
    let flags = SWP_NOACTIVATE
        | SWP_NOMOVE
        | SWP_NOSIZE
        | windows_sys::Win32::UI::WindowsAndMessaging::SWP_SHOWWINDOW;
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

fn hwnd_pid(hwnd: HWND) -> u32 {
    if hwnd.is_null() {
        return 0;
    }
    let mut pid = 0u32;
    // SAFETY: Win32 read-only PID query on a live HWND.
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    pid
}

/// Returns the raw Win32 HWND of the current foreground window, if any.
pub fn foreground_hwnd() -> Option<u64> {
    // SAFETY: Win32 read-only foreground query.
    let hwnd = unsafe { GetForegroundWindow() };
    (!hwnd.is_null()).then_some(hwnd as usize as u64)
}

fn process_is_webview2_child_of_self(hwnd: HWND) -> bool {
    let self_pid = std::process::id();
    // SAFETY: Win32 read-only ancestor/owner traversal on a live HWND.
    unsafe {
        for candidate in [
            hwnd,
            GetAncestor(hwnd, GA_ROOT),
            GetAncestor(hwnd, GA_ROOTOWNER),
            GetWindow(hwnd, GW_OWNER),
        ] {
            if hwnd_pid(candidate) == self_pid {
                return true;
            }
        }
    }
    false
}

/// Returns true when this process's own window — including an embedded WebView2
/// (`msedgewebview2.exe`) surface owned by our floating HUD — currently holds OS
/// focus. Never triggers when the user switches to another external application.
pub fn foreground_is_self() -> bool {
    // SAFETY: Win32 read-only foreground query on current desktop.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return false;
    }
    process_is_webview2_child_of_self(hwnd)
}

/// Returns true when Windows Desktop / Taskbar / Shell holds transient focus
/// (for instance right after clicking a tray/voice launcher or dismissing a
/// startup splash). Reclaiming the authorized target window from Shell never
/// steals focus from another user application.
pub fn foreground_is_shell() -> bool {
    // SAFETY: Win32 read-only foreground and class name query.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return true;
    }
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        return false;
    }
    let class = String::from_utf16_lossy(&buf[..len as usize]);
    matches!(
        class.as_str(),
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Progman"
            | "WorkerW"
            | "NotifyIconOverflowWindow"
    )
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
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags | SWP_SHOWWINDOW);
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
            // Strip TOPMOST and hide in one step so DWM immediately removes the
            // click-through overlay from dcc-cua's occlusion fence.
            SetWindowPos(
                hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_HIDEWINDOW,
            );
            ShowWindow(hwnd, SW_HIDE);
        }
    }
}
