//! Where a window was: the same file and numbers as the original (sizes at 100% display scale).
use crate::win;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT},
        Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
        UI::{HiDpi::GetDpiForSystem, WindowsAndMessaging::*},
    },
    core::BOOL,
};

fn scale() -> f64 {
    f64::from(unsafe { GetDpiForSystem() }) / 96.0
}

fn work_areas() -> Vec<RECT> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            if GetMonitorInfoW(m, &mut info).as_bool() {
                let out = &mut *(out.0 as *mut Vec<RECT>);
                // The main screen first.
                let at = if info.dwFlags & 1 == 1 { 0 } else { out.len() };
                out.insert(at, info.rcWork);
            }
        }
        true.into()
    }
    let mut out: Vec<RECT> = Vec::new();
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(each), LPARAM(&raw mut out as isize)) };
    out
}

pub struct Place {
    file: PathBuf,
    state: RefCell<Value>,
    timer: Cell<usize>,
    before_full: Cell<Option<WINDOWPLACEMENT>>,
}

impl Place {
    /// Reads the file. Also gives the window's first rectangle: x, y, width, height.
    pub fn load(file: PathBuf, width: i32, height: i32) -> (Self, [i32; 4]) {
        let saved: Value = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let s = scale();
        let n = |key: &str| saved[key].as_i64().map(|n| (n as f64 * s).round() as i32);
        let (w, h) = match (n("width"), n("height")) {
            (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
            _ => ((f64::from(width) * s) as i32, (f64::from(height) * s) as i32),
        };
        let areas = work_areas();
        // Enough of the title bar must be on a screen to drag the window.
        let reachable = |x: i32, y: i32| {
            areas
                .iter()
                .any(|a| (x + w).min(a.right) - x.max(a.left) >= 100 && y >= a.top - 16 && y <= a.bottom - 30)
        };
        let rect = match (n("x"), n("y")) {
            (Some(x), Some(y)) if reachable(x, y) => [x, y, w, h],
            _ => {
                let a = areas.first().copied().unwrap_or(RECT {
                    left: 0,
                    top: 0,
                    right: 1280,
                    bottom: 720,
                });
                let (w, h) = (w.min(a.right - a.left), h.min(a.bottom - a.top));
                [a.left + (a.right - a.left - w) / 2, a.top + (a.bottom - a.top - h) / 2, w, h]
            }
        };
        (
            Self {
                file,
                state: RefCell::new(saved),
                timer: Cell::default(),
                before_full: Cell::default(),
            },
            rect,
        )
    }

    /// Shows the window the way it was: maximized or full screen.
    pub fn show_first(&self, hwnd: HWND) {
        let on = |key: &str| self.state.borrow()[key] == true;
        let (max, full) = (on("isMaximized"), on("isFullScreen"));
        let _ = unsafe { ShowWindow(hwnd, if max { SW_SHOWMAXIMIZED } else { SW_SHOWNORMAL }) };
        if full {
            self.toggle_full(hwnd);
        }
    }

    pub fn is_full(&self) -> bool {
        let old = self.before_full.take();
        self.before_full.set(old);
        old.is_some()
    }

    pub fn toggle_full(&self, hwnd: HWND) {
        unsafe {
            let style = WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32);
            if let Some(old) = self.before_full.take() {
                SetWindowLongW(hwnd, GWL_STYLE, (style | WS_OVERLAPPEDWINDOW).0 as i32);
                let _ = SetWindowPlacement(hwnd, &old);
                let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
            } else {
                let mut old = WINDOWPLACEMENT {
                    length: size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                };
                let mut info = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let _ = GetWindowPlacement(hwnd, &mut old);
                let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info);
                self.before_full.set(Some(old));
                SetWindowLongW(hwnd, GWL_STYLE, (style & !WS_OVERLAPPEDWINDOW).0 as i32);
                let r = info.rcMonitor;
                let _ = SetWindowPos(hwnd, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_FRAMECHANGED);
            }
        }
        self.changed(hwnd);
    }

    /// The window moved or changed size.
    pub fn changed(&self, hwnd: HWND) {
        // Hidden and minimized windows report places the user never chose.
        if unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() } {
            return;
        }
        let max = unsafe { IsZoomed(hwnd).as_bool() };
        let full = self.before_full.get();
        let mut r = RECT::default();
        if max || full.is_some() {
            let mut p = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            let _ = unsafe { GetWindowPlacement(hwnd, &mut p) };
            r = full.unwrap_or(p).rcNormalPosition;
        } else {
            let _ = unsafe { GetWindowRect(hwnd, &mut r) };
        }
        let s = scale();
        let n = |v: i32| (f64::from(v) / s).round() as i64;
        *self.state.borrow_mut() = json!({"x": n(r.left), "y": n(r.top), "width": n(r.right - r.left), "height": n(r.bottom - r.top), "isMaximized": max || full.is_some_and(|p| p.showCmd == SW_SHOWMAXIMIZED.0 as u32), "isFullScreen": full.is_some()});
        win::cancel(self.timer.get());
        let (file, text) = (self.file.clone(), self.state.borrow().to_string());
        self.timer.set(win::after(300, move || drop(std::fs::write(file, text))));
    }

    /// Writes at once, when the window closes.
    pub fn save(&self) {
        if self.timer.replace(0) != 0 {
            let _ = std::fs::write(&self.file, self.state.borrow().to_string());
        }
    }
}
