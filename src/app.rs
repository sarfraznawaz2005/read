//! The running app: shared state, the main window and the tray icon.
use crate::{
    chat::Chat,
    errlog, ipc, notes,
    place::Place,
    scan::Scan,
    sites::{self, Embed},
    web::{self, Env, Web},
    win,
};
use readapp::logic::{db, feeds, library, settings, vault::Vault};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    cell::{Cell, OnceCell, RefCell},
    path::PathBuf,
    rc::Rc,
    result::Result,
};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
        UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::{BOOL, HSTRING, w},
};

const TRAY: u32 = WM_APP + 10;
pub const SHOW: u32 = WM_APP + 11;

thread_local!(static APP: OnceCell<Rc<App>> = const { OnceCell::new() });

pub fn app() -> Rc<App> {
    APP.with(|a| a.get().expect("the app is set up before anything else runs").clone())
}

fn try_app() -> Option<Rc<App>> {
    APP.try_with(|a| a.get().cloned()).ok().flatten()
}

type WithEnv = Box<dyn FnOnce(&Env)>;

pub struct App {
    pub data: PathBuf,
    pub db: Connection,
    pub db_file: PathBuf,
    pub vault: Vault,
    pub hwnd: HWND,
    pub place: Place,
    pub embed: Embed,
    pub chat: Chat,
    pub scan: Scan,
    pub jobs: ipc::Jobs,
    env: OnceCell<Env>,
    waiting_env: RefCell<Vec<WithEnv>>,
    shell_host: HWND,
    shell: RefCell<Option<Web>>,
    shell_started: Cell<bool>,
    shell_ready: Cell<bool>,
    /// Events from before the page was ready.
    early: RefCell<Vec<Value>>,
    shown_before: Cell<bool>,
    focus: Cell<HWND>,
    tray_icons: [HICON; 2],
    tray_on: Cell<bool>,
    quitting: Cell<bool>,
}

impl App {
    pub fn setting(&self, key: &str) -> Value {
        settings::get(&self.db).map(|s| s[key].clone()).unwrap_or_default()
    }

    /// Sends an event to the app's page.
    pub fn send(&self, event: &str, value: Value) {
        let message = json!({"event": event, "value": value});
        match self.shell.borrow().as_ref().filter(|_| self.shell_ready.get()) {
            Some(shell) => shell.post(&message),
            // Only this one matters to a page that opens later: it loads the rest itself.
            None if event == "app:openFeeds" => self.early.borrow_mut().push(message),
            None => {}
        }
    }

    // ---- browser engine ----

    /// The engine starts when a page is first needed, so an app that waits in the tray takes almost no memory.
    pub fn with_env(&self, f: impl FnOnce(&Env) + 'static) {
        if let Some(env) = self.env.get() {
            return f(env);
        }
        self.waiting_env.borrow_mut().push(Box::new(f));
        if self.waiting_env.borrow().len() > 1 {
            return;
        }
        web::create_env(&self.data.join("WebView2"), |env| {
            let app = app();
            match env {
                Ok(env) => {
                    let handler = BrowserProcessExitedEventHandler::create(Box::new(|_, args| {
                        let mut kind = COREWEBVIEW2_BROWSER_PROCESS_EXIT_KIND(0);
                        if args.is_some_and(|a| unsafe { a.BrowserProcessExitKind(&mut kind) }.is_ok()) && kind == COREWEBVIEW2_BROWSER_PROCESS_EXIT_KIND_FAILED
                        {
                            win::later(|| crate::app::app().engine_gone());
                        }
                        Ok(())
                    }));
                    let _ = unsafe { env.add_BrowserProcessExited(&handler, &mut 0) };
                    let _ = app.env.set(env.clone());
                    app.waiting_env.take().into_iter().for_each(|f| f(&env));
                }
                Err(e) => {
                    errlog::write("BROWSER ENGINE", &e.to_string());
                    win::message(None, "Read!", &format!("The browser engine could not start.\n\n{e}"));
                }
            }
        });
    }

    /// The whole engine crashed. Every page is lost with it, so start again.
    fn engine_gone(&self) {
        if !self.quitting.get() {
            errlog::write("BROWSER ENGINE", "stopped unexpectedly");
            win::message(
                None,
                "Read!",
                "The browser engine stopped unexpectedly. Read! will close. Your articles are saved: please start it again.",
            );
            self.quit();
        }
    }

    fn open_shell(&self) {
        if self.shell_started.replace(true) {
            return;
        }
        let host = self.shell_host;
        self.with_env(move |env| {
            web::create(env, host, "app", [255; 4], |web| match web {
                Ok(web) => {
                    if let Err(e) = app().wire_shell(web) {
                        errlog::write("MAIN PAGE", &e.to_string());
                    }
                }
                Err(e) => win::message(None, "Read!", &format!("The window could not be created.\n\n{e}")),
            });
        });
    }

    fn wire_shell(&self, web: Web) -> windows::core::Result<()> {
        own_page(&web, |message| {
            let app = app();
            let id = message["id"].clone();
            ipc::handle(
                message["channel"].as_str().unwrap_or(""),
                message["args"].as_array().map_or(&[], Vec::as_slice),
                Box::new(move |r| {
                    if id.is_number() {
                        let (ok, value) = match r {
                            Ok(v) => (true, v),
                            Err(e) => (false, e.into()),
                        };
                        if let Some(shell) = app.shell.borrow().as_ref() {
                            shell.post(&json!({"id": id, "ok": ok, "value": value}));
                        }
                    }
                }),
            );
        })?;
        sites::dialogs(&web)?;
        sites::edit_menu(&web);
        web.on_key(|key, ctrl| sites::window_key(app().hwnd, key, ctrl));
        let state_file = self.data.join("ui-state.json");
        if let Ok(state) = std::fs::read_to_string(&state_file)
            && serde_json::from_str::<Value>(&state).is_ok()
        {
            let script = HSTRING::from(format!("window.__uiState = {state}"));
            unsafe {
                web.wv
                    .AddScriptToExecuteOnDocumentCreated(&script, &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(()))))?
            };
        }
        unsafe {
            web.wv.add_NewWindowRequested(
                &NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                    if let Some(args) = args {
                        args.SetHandled(true)?;
                        let url = web::text(|p| args.Uri(p));
                        win::later(move || sites::open_browser(&url));
                    }
                    Ok(())
                })),
                &mut 0,
            )?;
            web.wv.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(|_, args| match args {
                    Some(args) if !web::text(|p| args.Uri(p)).starts_with(web::APP_ORIGIN) => args.SetCancel(true),
                    _ => Ok(()),
                })),
                &mut 0,
            )?;
            web.wv.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_, _| {
                    let app = app();
                    app.shell_ready.set(true);
                    let _ = std::fs::remove_file(&state_file);
                    if let Some(shell) = app.shell.borrow().as_ref() {
                        app.early.take().iter().for_each(|m| shell.post(m));
                    }
                    Ok(())
                })),
                &mut 0,
            )?;
        }
        web.visible(self.is_visible());
        web.go(&format!("{}/index.html", web::APP_ORIGIN));
        web.focus();
        *self.shell.borrow_mut() = Some(web);
        Ok(())
    }

    // ---- window ----

    fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() }
    }

    pub fn show_window(&self) {
        self.open_shell();
        unsafe {
            if !self.shown_before.replace(true) {
                self.place.show_first(self.hwnd);
            } else {
                let _ = ShowWindow(self.hwnd, if IsIconic(self.hwnd).as_bool() { SW_RESTORE } else { SW_SHOW });
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    /// The engine does not notice by itself that a window is hidden or shown again.
    fn window_shown(&self) {
        let on = self.is_visible();
        if let Some(shell) = self.shell.borrow().as_ref() {
            shell.visible(on);
            shell.rest(!on);
        }
        self.embed.window_shown(on);
    }

    fn resized(&self) {
        let (w, h) = win::client_size(self.hwnd);
        if w == 0 || h == 0 {
            return;
        }
        win::move_to(self.shell_host, 0, 0, w, h);
        if let Some(shell) = self.shell.borrow().as_ref() {
            shell.fit();
        }
        self.embed.layout();
        self.place.changed(self.hwnd);
    }

    fn hide_to_tray(&self) {
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        self.add_tray();
    }

    pub fn quit(&self) {
        if self.quitting.replace(true) {
            return;
        }
        self.place.save();
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        self.chat.stop_all();
        self.embed.destroy();
        sites::close_all();
        if let Err(e) = settings::back_up(&self.db, &settings::foreign_backups(&self.data)) {
            errlog::write("BACKUP", &e);
            win::message(None, "Read!", &e);
        }
        if self.tray_on.get() {
            self.tray(NIM_DELETE);
        }
        if let Some(shell) = self.shell.take() {
            shell.close();
        }
        errlog::clean_exit();
        unsafe { PostQuitMessage(0) };
    }

    // ---- tray ----

    fn tray(&self, action: NOTIFY_ICON_MESSAGE) -> bool {
        let unread = feeds::unread_total(&self.db) > 0;
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: TRAY,
            hIcon: self.tray_icons[usize::from(unread)],
            ..Default::default()
        };
        let tip = if unread { "Read! - unread feed items" } else { "Read!" };
        data.szTip.iter_mut().zip(tip.encode_utf16()).for_each(|(to, c)| *to = c);
        unsafe { Shell_NotifyIconW(action, &data) }.as_bool()
    }

    fn add_tray(&self) {
        if !self.tray_on.get() {
            self.tray_on.set(self.tray(NIM_ADD));
        }
    }

    /// The red dot follows the number of unread feed entries.
    pub fn refresh_tray(&self) {
        if self.tray_on.get() {
            self.tray(NIM_MODIFY);
        }
    }

    fn tray_event(&self, event: u32) {
        match event {
            WM_LBUTTONUP if self.is_visible() => drop(unsafe { ShowWindow(self.hwnd, SW_HIDE) }),
            WM_LBUTTONUP => self.show_window(),
            WM_RBUTTONUP => {
                let items = vec![win::item("Open Read!", || app().show_window()), win::item("Quit", || app().quit())];
                win::later(|| win::popup_menu(app().hwnd, items));
            }
            _ => {}
        }
    }
}

/// Prepares a page of the app itself: its files and its messages.
pub fn own_page(web: &Web, f: impl Fn(Value) + 'static) -> windows::core::Result<()> {
    web.base_settings(true)?;
    web.serve(crate::files::get)?;
    let f = Rc::new(f);
    // After the event: a request may open a dialog or close a page.
    web.on_message(move |m| {
        let f = f.clone();
        win::later(move || f(m));
    });
    Ok(())
}

/// A title bar in the colors Windows uses for apps.
pub fn follow_theme(hwnd: HWND) {
    let (mut light, mut size) = (1u32, 4u32);
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut light).cast()),
            Some(&mut size),
        );
        let dark = BOOL::from(light == 0);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const dark).cast(), size_of::<BOOL>() as u32);
    }
}

thread_local!(static TASKBAR_CREATED: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(app) = try_app() else {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    };
    unsafe {
        match msg {
            WM_SIZE => {
                if wp.0 as u32 != SIZE_MINIMIZED {
                    app.resized();
                } else if app.setting("minimizeToTray") == true {
                    win::later(|| crate::app::app().hide_to_tray());
                }
                win::later(|| crate::app::app().window_shown());
            }
            WM_SHOWWINDOW => win::later(|| crate::app::app().window_shown()),
            WM_MOVE => {
                app.place.changed(hwnd);
                if let Some(shell) = app.shell.borrow().as_ref() {
                    let _ = shell.ctl.NotifyParentWindowPositionChanged();
                }
                app.embed.moved();
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xffff) as u32 == WA_INACTIVE {
                    app.focus.set(GetFocus());
                } else {
                    // Back to the page the user was typing in.
                    win::later(|| {
                        let app = crate::app::app();
                        let old = app.focus.get();
                        if !old.is_invalid() && old != app.hwnd && IsWindow(Some(old)).as_bool() && IsWindowVisible(old).as_bool() {
                            let _ = SetFocus(Some(old));
                        } else if let Some(shell) = app.shell.borrow().as_ref() {
                            shell.focus();
                        }
                    });
                }
                return LRESULT(0);
            }
            WM_SETTINGCHANGE => follow_theme(hwnd),
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                win::move_to(hwnd, r.left, r.top, r.right - r.left, r.bottom - r.top);
            }
            WM_CLOSE => {
                win::later(|| {
                    let app = crate::app::app();
                    if app.setting("closeToTray") == true { app.hide_to_tray() } else { app.quit() }
                });
                return LRESULT(0);
            }
            WM_ENDSESSION if wp.0 != 0 => {
                app.place.save();
                errlog::clean_exit();
            }
            SHOW => app.show_window(),
            TRAY => app.tray_event(lp.0 as u32),
            // Windows Explorer restarted, and its tray icons are gone.
            m if m == TASKBAR_CREATED.with(|t| *t) && app.tray_on.replace(false) => app.add_tray(),
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// The app's icon, and the same with a red dot at the bottom right.
fn tray_icons(icon: &image::RgbaImage) -> [HICON; 2] {
    const SIZE: u32 = 32;
    const RADIUS: i32 = 9;
    let plain = image::imageops::resize(icon, SIZE, SIZE, image::imageops::FilterType::Lanczos3);
    let mut dot = plain.clone();
    let center = SIZE as i32 - RADIUS - 1;
    for (x, y, p) in dot.enumerate_pixels_mut() {
        if (x as i32 - center).pow(2) + (y as i32 - center).pow(2) <= RADIUS * RADIUS {
            *p = image::Rgba([220, 40, 40, 255]);
        }
    }
    [win::icon(&plain), win::icon(&dot)]
}

pub fn run(data: PathBuf) -> Result<(), String> {
    let text = |e: windows::core::Error| e.to_string();
    let db_file = data.join("read.db");
    let db = db::open(&db_file)?;
    library::fail_interrupted(&db)?;
    let picture = image::load_from_memory(include_bytes!("../assets/icon.png"))
        .map_err(|e| e.to_string())?
        .into_rgba8();
    let big = win::icon(&image::imageops::resize(&picture, 48, 48, image::imageops::FilterType::Lanczos3));
    let white = HBRUSH(unsafe { GetStockObject(WHITE_BRUSH) }.0);
    win::register(w!("ReadRust"), main_proc, big, white);
    sites::register_classes(big, white);
    let (place, [x, y, width, height]) = Place::load(data.join("window-state.json"), 1100, 720);
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("ReadRust"),
            w!("Read!"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(win::instance()),
            None,
        )
    }
    .map_err(text)?;
    follow_theme(hwnd);
    let shell_host = sites::host_window(hwnd);
    win::show(shell_host, true);
    let app = Rc::new(App {
        vault: Vault::new(&data),
        db,
        db_file,
        hwnd,
        place,
        embed: Embed::default(),
        chat: Chat::default(),
        scan: Scan::default(),
        jobs: ipc::Jobs::default(),
        env: OnceCell::new(),
        waiting_env: RefCell::default(),
        shell_host,
        shell: RefCell::default(),
        shell_started: Cell::new(false),
        shell_ready: Cell::new(false),
        early: RefCell::default(),
        shown_before: Cell::new(false),
        focus: Cell::default(),
        tray_icons: tray_icons(&picture),
        tray_on: Cell::new(false),
        quitting: Cell::new(false),
        data,
    });
    let _ = APP.with(|a| a.set(app.clone()));
    let toast_icon = app.data.join("app-icon.png");
    let _ = std::fs::write(&toast_icon, include_bytes!("../assets/icon.png"));
    notes::register(&toast_icon);
    app.scan.plan();
    if app.setting("startMinimized") == true {
        app.add_tray();
    } else {
        app.show_window();
    }
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}
