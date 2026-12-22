use crate::session::TargetWindow;

#[cfg(windows)]
mod platform {
    use super::TargetWindow;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows_sys::core::BOOL;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GetClassNameW, GetWindow, GetWindowLongPtrW, GetWindowRect,
        GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, GWL_EXSTYLE,
        HWND_TOPMOST, IsIconic, IsWindow, IsWindowVisible, SW_HIDE, SW_SHOWNOACTIVATE,
        SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    };

    struct EnumState {
        exclude_hwnds: Vec<u64>,
        results: Vec<TargetWindow>,
    }

    fn read_window_text(hwnd: HWND) -> String {
        unsafe {
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if copied <= 0 {
                return String::new();
            }
            String::from_utf16_lossy(&buf[..copied as usize])
        }
    }

    fn read_class_name(hwnd: HWND) -> String {
        unsafe {
            let mut buf = vec![0u16; 256];
            let copied = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if copied <= 0 {
                return String::new();
            }
            String::from_utf16_lossy(&buf[..copied as usize])
        }
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = unsafe { &mut *(lparam as *mut EnumState) };
        let raw = hwnd as usize as u64;
        if state.exclude_hwnds.contains(&raw) {
            return 1;
        }
        unsafe {
            if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                return 1;
            }
            if !GetWindow(hwnd, GW_OWNER).is_null() {
                return 1;
            }
            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as usize;
            if (ex_style & WS_EX_TOOLWINDOW as usize) != 0 {
                return 1;
            }
            let title = read_window_text(hwnd);
            let title_trimmed = title.trim();
            if title_trimmed.is_empty() {
                return 1;
            }
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetWindowRect(hwnd, &mut rect) == 0 {
                return 1;
            }
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            if width < 160 || height < 100 {
                return 1;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            let class_name = read_class_name(hwnd);
            // Only own disposable sandbox targets are eligible for auto-selection.
            let disposable = title_trimmed.contains("Skydive Disposable Target");
            state.results.push(TargetWindow {
                hwnd: raw,
                pid,
                title: title_trimmed.to_string(),
                class_name,
                rect: [rect.left, rect.top, width, height],
                disposable,
            });
        }
        1
    }

    /// Enumerate candidate targets, excluding every window owned by this process.
    pub fn list_targets(exclude_hwnds: &[u64]) -> Vec<TargetWindow> {
        let mut state = EnumState {
            exclude_hwnds: exclude_hwnds.to_vec(),
            results: Vec::new(),
        };
        unsafe {
            EnumWindows(Some(enum_proc), (&mut state as *mut EnumState) as LPARAM);
        }
        state
            .results
            .retain(|t| !exclude_hwnds.contains(&t.hwnd));
        state
            .results
            .sort_by_key(|t| (!t.disposable, t.title.to_ascii_lowercase()));
        state.results
    }

    /// Enumerate only this process's disposable sandbox targets.
    pub fn list_own_disposable_targets(own_hwnds: &[u64]) -> Vec<TargetWindow> {
        let all = list_targets(&[]);
        all.into_iter()
            .filter(|t| t.disposable && own_hwnds.contains(&t.hwnd))
            .collect()
    }

    pub fn query_target_rect(hwnd_raw: u64) -> Option<[i32; 4]> {
        if hwnd_raw == 0 {
            return None;
        }
        let hwnd = hwnd_raw as usize as HWND;
        unsafe {
            if IsWindow(hwnd) == 0 || IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                return None;
            }
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetWindowRect(hwnd, &mut rect) == 0 {
                return None;
            }
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            if width <= 0 || height <= 0 {
                return None;
            }
            Some([rect.left, rect.top, width, height])
        }
    }

    pub fn make_overlay_click_through(hwnd_raw: u64) {
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = hwnd_raw as usize as HWND;
        unsafe {
            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let next_style = ex_style
                | WS_EX_LAYERED as isize
                | WS_EX_TRANSPARENT as isize
                | WS_EX_NOACTIVATE as isize
                | WS_EX_TOPMOST as isize
                | WS_EX_TOOLWINDOW as isize;
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next_style);
        }
    }

    pub fn make_hud_no_taskbar_topmost(hwnd_raw: u64) {
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = hwnd_raw as usize as HWND;
        unsafe {
            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let next_style = ex_style | WS_EX_TOPMOST as isize;
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next_style);
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | 0x0001 | 0x0002, // SWP_NOSIZE | SWP_NOMOVE
            );
        }
    }

    pub fn place_overlay_window(hwnd_raw: u64, rect: [i32; 4], visible: bool) {
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = hwnd_raw as usize as HWND;
        unsafe {
            if !visible {
                ShowWindow(hwnd, SW_HIDE);
                return;
            }
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                rect[0],
                rect[1],
                rect[2],
                rect[3],
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::TargetWindow;

    pub fn list_targets(_exclude_hwnds: &[u64]) -> Vec<TargetWindow> {
        Vec::new()
    }

    pub fn list_own_disposable_targets(_own_hwnds: &[u64]) -> Vec<TargetWindow> {
        Vec::new()
    }

    pub fn query_target_rect(_hwnd_raw: u64) -> Option<[i32; 4]> {
        None
    }

    pub fn make_overlay_click_through(_hwnd_raw: u64) {}

    pub fn make_hud_no_taskbar_topmost(_hwnd_raw: u64) {}

    pub fn place_overlay_window(_hwnd_raw: u64, _rect: [i32; 4], _visible: bool) {}
}

pub use platform::{
    list_own_disposable_targets, make_hud_no_taskbar_topmost, make_overlay_click_through,
    place_overlay_window, query_target_rect,
};
