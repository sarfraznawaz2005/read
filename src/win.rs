//! Small helpers over the Windows API: work queue, timers, menus, dialogs, clipboard, pictures.
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicIsize, Ordering},
    },
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{Com::*, DataExchange::*, LibraryLoader::GetModuleHandleW, Memory::*},
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::*,
            Shell::{Common::COMDLG_FILTERSPEC, *},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, PCWSTR, PWSTR, Result, w},
};

type Task = Box<dyn FnOnce()>;

const WM_RUN: u32 = WM_APP + 1;
static HOST: AtomicIsize = AtomicIsize::new(0);
static FROM_THREADS: Mutex<Vec<Box<dyn FnOnce() + Send>>> = Mutex::new(Vec::new());

thread_local! {
    static QUEUE: RefCell<Vec<Task>> = const { RefCell::new(Vec::new()) };
    static TIMERS: RefCell<HashMap<usize, Task>> = RefCell::new(HashMap::new());
    static NEXT_TIMER: Cell<usize> = const { Cell::new(1) };
}

fn host() -> HWND {
    HWND(HOST.load(Ordering::Acquire) as *mut _)
}

pub fn instance() -> HINSTANCE {
    unsafe { GetModuleHandleW(None) }.map(Into::into).unwrap_or_default()
}

/// Makes the hidden window that runs queued work on this thread.
pub fn init_queue() -> Result<()> {
    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            WM_RUN => {
                let threads = std::mem::take(&mut *FROM_THREADS.lock().unwrap_or_else(|e| e.into_inner()));
                threads.into_iter().for_each(|f| f());
                QUEUE.take().into_iter().for_each(|f| f());
                LRESULT(0)
            }
            WM_TIMER => {
                let _ = unsafe { KillTimer(Some(hwnd), wp.0) };
                if let Some(f) = TIMERS.with_borrow_mut(|t| t.remove(&wp.0)) {
                    f();
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        }
    }
    register(w!("ReadRustQueue"), proc, HICON::default(), HBRUSH::default());
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("ReadRustQueue"),
            None,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance()),
            None,
        )?
    };
    HOST.store(hwnd.0 as isize, Ordering::Release);
    Ok(())
}

pub fn register(class: PCWSTR, proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT, icon: HICON, background: HBRUSH) {
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(proc),
        hInstance: instance(),
        hIcon: icon,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        hbrBackground: background,
        lpszClassName: class,
        hIconSm: icon,
        ..Default::default()
    };
    unsafe { RegisterClassExW(&wc) };
}

/// Runs `f` on this thread after the current event is finished. WebView2 does not allow a menu or dialog inside its events.
pub fn later(f: impl FnOnce() + 'static) {
    QUEUE.with_borrow_mut(|q| q.push(Box::new(f)));
    let _ = unsafe { PostMessageW(Some(host()), WM_RUN, WPARAM(0), LPARAM(0)) };
}

/// Runs `f` on the window thread, from any thread.
pub fn on_ui(f: impl FnOnce() + Send + 'static) {
    FROM_THREADS.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(f));
    let _ = unsafe { PostMessageW(Some(host()), WM_RUN, WPARAM(0), LPARAM(0)) };
}

pub fn after(ms: u32, f: impl FnOnce() + 'static) -> usize {
    let id = NEXT_TIMER.get();
    NEXT_TIMER.set(id + 1);
    TIMERS.with_borrow_mut(|t| t.insert(id, Box::new(f)));
    unsafe { SetTimer(Some(host()), id, ms, None) };
    id
}

pub fn cancel(id: usize) {
    if TIMERS.with_borrow_mut(|t| t.remove(&id)).is_some() {
        let _ = unsafe { KillTimer(Some(host()), id) };
    }
}

/// Runs `work` on a thread and `done` with its result here.
pub fn background<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + 'static) {
    thread_local!(static WAITING: RefCell<HashMap<usize, Box<dyn FnOnce(Box<dyn std::any::Any>)>>> = RefCell::new(HashMap::new()));
    let id = NEXT_TIMER.get();
    NEXT_TIMER.set(id + 1);
    WAITING.with_borrow_mut(|w| {
        w.insert(
            id,
            Box::new(move |v| {
                if let Ok(v) = v.downcast::<T>() {
                    done(*v)
                }
            }),
        )
    });
    std::thread::spawn(move || {
        let value = work();
        on_ui(move || {
            if let Some(f) = WAITING.with_borrow_mut(|w| w.remove(&id)) {
                f(Box::new(value));
            }
        });
    });
}

pub fn dpi_scale(hwnd: HWND) -> f64 {
    f64::from(unsafe { GetDpiForWindow(hwnd) }.max(96)) / 96.0
}

pub fn px(hwnd: HWND, n: f64) -> i32 {
    (n * dpi_scale(hwnd)).round() as i32
}

pub fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut r) };
    (r.right, r.bottom)
}

pub fn move_to(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    let _ = unsafe { SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE) };
}

pub fn to_top(hwnd: HWND) {
    let _ = unsafe { SetWindowPos(hwnd, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
}

pub fn show(hwnd: HWND, on: bool) {
    let _ = unsafe { ShowWindow(hwnd, if on { SW_SHOWNA } else { SW_HIDE }) };
}

/// Cursor position on the screen.
pub fn cursor() -> POINT {
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    p
}

pub fn key_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(i32::from(vk.0)) < 0 }
}

// ---- menus ----

pub enum Item {
    Line,
    Do { label: String, enabled: bool, checked: bool, run: Task },
}

pub fn item(label: impl Into<String>, run: impl FnOnce() + 'static) -> Item {
    item_if(true, label, run)
}

pub fn item_if(enabled: bool, label: impl Into<String>, run: impl FnOnce() + 'static) -> Item {
    Item::Do {
        label: label.into(),
        enabled,
        checked: false,
        run: Box::new(run),
    }
}

/// Shows a menu at the mouse and runs the chosen item.
pub fn popup_menu(owner: HWND, items: Vec<Item>) {
    let chosen = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (i, item) in items.iter().enumerate() {
            let _ = match item {
                Item::Line => AppendMenuW(menu, MF_SEPARATOR, 0, None),
                Item::Do { label, enabled, checked, .. } => {
                    let flags = MF_STRING | if *enabled { MF_ENABLED } else { MF_GRAYED } | if *checked { MF_CHECKED } else { MF_UNCHECKED };
                    AppendMenuW(menu, flags, i + 1, &HSTRING::from(label.replace('&', "&&")))
                }
            };
        }
        let p = cursor();
        let _ = SetForegroundWindow(owner);
        let chosen = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, p.x, p.y, owner, None);
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        chosen.0 as usize
    };
    if let Some(Item::Do { run, .. }) = items.into_iter().nth(chosen.wrapping_sub(1)) {
        run();
    }
}

// ---- dialogs ----

pub fn message(owner: Option<HWND>, title: &str, text: &str) {
    unsafe { MessageBoxW(owner, &HSTRING::from(text), &HSTRING::from(title), MB_OK | MB_ICONERROR) };
}

pub enum Pick<'a> {
    Open,
    /// The name it starts with.
    Save(&'a str),
    Folder,
}

/// A file or folder chosen by the user. `kinds`: (label, "*.a;*.b"). None: cancelled.
pub fn pick(owner: HWND, title: &str, what: Pick, kinds: &[(&str, &str)]) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileDialog = match what {
            Pick::Save(_) => CoCreateInstance::<_, IFileSaveDialog>(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?.into(),
            _ => CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?.into(),
        };
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        let texts: Vec<(HSTRING, HSTRING)> = kinds.iter().map(|(a, b)| (HSTRING::from(*a), HSTRING::from(*b))).collect();
        let types: Vec<COMDLG_FILTERSPEC> = texts
            .iter()
            .map(|(a, b)| COMDLG_FILTERSPEC {
                pszName: PCWSTR(a.as_ptr()),
                pszSpec: PCWSTR(b.as_ptr()),
            })
            .collect();
        if !types.is_empty() {
            dialog.SetFileTypes(&types).ok()?;
        }
        match what {
            Pick::Save(name) => {
                dialog.SetFileName(&HSTRING::from(name)).ok()?;
                dialog.SetDefaultExtension(&HSTRING::from(name.rsplit('.').next().unwrap_or(""))).ok()?;
            }
            Pick::Folder => dialog.SetOptions(dialog.GetOptions().ok()? | FOS_PICKFOLDERS).ok()?,
            Pick::Open => {}
        }
        dialog.Show(Some(owner)).ok()?;
        Some(PathBuf::from(take(dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?)))
    }
}

/// Text from memory the callee allocated, which is freed here.
pub fn take(p: PWSTR) -> String {
    webview2_com::CoTaskMemPWSTR::from(p).to_string()
}

/// Opens an address or file with the app Windows uses for it.
pub fn open(target: &str) {
    if !target.is_empty() {
        unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL) };
    }
}

// ---- clipboard ----

fn set_clipboard(items: &[(u32, Vec<u8>)]) -> bool {
    unsafe {
        if OpenClipboard(Some(host())).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let mut ok = true;
        for (format, bytes) in items {
            ok &= (|| {
                let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).ok()?;
                let to = GlobalLock(memory);
                if to.is_null() {
                    return None;
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), to.cast(), bytes.len());
                let _ = GlobalUnlock(memory);
                SetClipboardData(*format, Some(HANDLE(memory.0))).ok()
            })()
            .is_some();
        }
        let _ = CloseClipboard();
        ok
    }
}

const CF_UNICODETEXT: u32 = 13;
pub fn copy_text(text: &str) {
    let bytes = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    set_clipboard(&[(CF_UNICODETEXT, bytes)]);
}

/// An icon from pixels (red, green, blue, alpha). The caller keeps it for the app's lifetime.
pub fn icon(rgba: &image::RgbaImage) -> HICON {
    let (w, h) = (rgba.width() as i32, rgba.height() as i32);
    let bgra: Vec<u8> = rgba.pixels().flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
    let mask = vec![0u8; ((w + 15) / 16 * 2 * h) as usize];
    unsafe {
        let info = ICONINFO {
            fIcon: true.into(),
            hbmMask: CreateBitmap(w, h, 1, 1, Some(mask.as_ptr().cast())),
            hbmColor: CreateBitmap(w, h, 1, 32, Some(bgra.as_ptr().cast())),
            ..Default::default()
        };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(info.hbmMask.into());
        let _ = DeleteObject(info.hbmColor.into());
        icon
    }
}
