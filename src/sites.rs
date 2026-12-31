//! Everything that shows websites: the page inside the feed reader, the in-app browser windows and sign-in popups.
use crate::{
    app::{app, follow_theme, own_page},
    import,
    place::Place,
    web::{self, Web},
    win::{self, Item, item, item_if},
};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::HBRUSH,
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{HSTRING, Interface, Result, w},
};

const TOOLBAR: f64 = 40.0;

fn is_http(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

pub fn open_external(url: &str) {
    if is_http(url) {
        win::open(url);
    }
}

/// A hidden child window that a page is drawn in.
pub fn host_window(parent: HWND) -> HWND {
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("ReadRustHost"),
            None,
            WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            0,
            0,
            1,
            1,
            Some(parent),
            None,
            Some(win::instance()),
            None,
        )
    }
    .unwrap_or_default()
}

/// The original's window shortcuts: F11 full screen, Ctrl+W close, Ctrl+M minimize.
pub fn window_key(hwnd: HWND, key: VIRTUAL_KEY, ctrl: bool) -> bool {
    match (key, ctrl) {
        (VK_F11, false) => win::later(move || toggle_full(hwnd)),
        (VK_W, true) => drop(unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }),
        (VK_M, true) => drop(unsafe { ShowWindow(hwnd, SW_MINIMIZE) }),
        _ => return false,
    }
    true
}

fn toggle_full(hwnd: HWND) {
    let app = app();
    if hwnd == app.hwnd {
        app.place.toggle_full(hwnd);
    } else if let Some(place) = find(hwnd).and_then(|w| w.place.clone()) {
        place.toggle_full(hwnd);
    }
}

/// alert() and confirm() of the app's page, as normal message boxes.
pub fn dialogs(web: &Web) -> Result<()> {
    unsafe {
        web.wv.Settings()?.SetAreDefaultScriptDialogsEnabled(false)?;
        web.wv.add_ScriptDialogOpening(
            &ScriptDialogOpeningEventHandler::create(Box::new(|_, args| {
                let Some(args) = args else { return Ok(()) };
                let deferral = args.GetDeferral()?;
                win::later(move || {
                    let mut kind = COREWEBVIEW2_SCRIPT_DIALOG_KIND(0);
                    let _ = args.Kind(&mut kind);
                    let text = HSTRING::from(web::text(|p| args.Message(p)));
                    let style = if kind == COREWEBVIEW2_SCRIPT_DIALOG_KIND_CONFIRM {
                        MB_OKCANCEL | MB_ICONQUESTION
                    } else {
                        MB_OK | MB_ICONWARNING
                    };
                    if MessageBoxW(Some(app().hwnd), &text, w!("Read!"), style) == IDOK {
                        let _ = args.Accept();
                    }
                    let _ = deferral.Complete();
                });
                Ok(())
            })),
            &mut 0,
        )
    }
}

// ---- right-click menus ----

fn on_menu(web: &Web, f: impl Fn(&ICoreWebView2ContextMenuRequestedEventArgs, &ICoreWebView2ContextMenuTarget) -> Result<Vec<Item>> + 'static) {
    let hwnd = web.hwnd;
    let handler = ContextMenuRequestedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        unsafe {
            args.SetHandled(true)?;
            let items = f(&args, &args.ContextMenuTarget()?)?;
            if !items.is_empty() {
                let deferral = args.GetDeferral()?;
                win::later(move || {
                    win::popup_menu(GetAncestor(hwnd, GA_ROOT), items);
                    let _ = deferral.Complete();
                });
            }
        }
        Ok(())
    }));
    let _ = unsafe { web.wv.cast::<ICoreWebView2_11>().and_then(|w| w.add_ContextMenuRequested(&handler, &mut 0)) };
}

/// One of the engine's own commands, under our name for it.
fn native(args: &ICoreWebView2ContextMenuRequestedEventArgs, name: &str, label: &str) -> Result<Item> {
    unsafe {
        let items = args.MenuItems()?;
        let mut n = 0;
        items.Count(&mut n)?;
        for i in 0..n {
            let found = items.GetValueAtIndex(i)?;
            if web::text(|p| found.Name(p)) == name {
                let mut id = -1;
                found.CommandId(&mut id)?;
                let args = args.clone();
                return Ok(item_if(web::flag(|p| found.IsEnabled(p)), label, move || drop(args.SetSelectedCommandId(id))));
            }
        }
    }
    Ok(item_if(false, label, || {}))
}

/// The app's own pages have a menu only in text fields.
pub fn edit_menu(web: &Web) {
    on_menu(web, |args, target| {
        if !web::flag(|p| unsafe { target.IsEditable(p) }) {
            return Ok(Vec::new());
        }
        Ok(vec![
            native(args, "cut", "Cut")?,
            native(args, "copy", "Copy")?,
            native(args, "paste", "Paste")?,
            Item::Line,
            native(args, "selectAll", "Select All")?,
        ])
    });
}

fn site_menu(web: &Web) {
    let page = web.clone();
    on_menu(web, move |args, t| {
        let has = |f: &dyn Fn(*mut windows::core::BOOL) -> Result<()>| web::flag(f);
        let mut out = Vec::new();
        if has(&|p| unsafe { t.IsEditable(p) }) {
            out.extend([native(args, "cut", "Cut")?, native(args, "copy", "Copy")?, native(args, "paste", "Paste")?]);
        } else if has(&|p| unsafe { t.HasSelection(p) }) {
            out.push(native(args, "copy", "Copy")?);
        }
        if has(&|p| unsafe { t.HasLinkUri(p) }) {
            let link = web::text(|p| unsafe { t.LinkUri(p) });
            let copy = link.clone();
            out.push(item("Copy Link", move || win::copy_text(&copy)));
            out.push(item_if(is_http(&link), "Open Link in Browser", move || open_browser(&link)));
        }
        if !out.is_empty() {
            out.push(Item::Line);
        }
        let (back, forward) = page.can_go();
        let act = |name: &'static str| {
            let page = page.clone();
            move || act(&page, name)
        };
        let url = page.url();
        out.extend([
            item_if(back, "Back", act("back")),
            item_if(forward, "Forward", act("forward")),
            item("Reload", act("reload")),
            item("Copy Page URL", move || win::copy_text(&url)),
        ]);
        Ok(out)
    });
}

fn act(web: &Web, what: &str) {
    let _ = unsafe {
        match what {
            "back" => web.wv.GoBack(),
            "forward" => web.wv.GoForward(),
            _ => web.wv.Reload(),
        }
    };
}

// ---- what every website page needs ----

/// What a toolbar shows about a page.
#[derive(Default)]
struct Status {
    loading: Cell<bool>,
    /// The address that is loading, until the engine has it.
    next: RefCell<String>,
}

impl Status {
    fn url(&self, web: Option<&Web>) -> String {
        match web.map(Web::url) {
            Some(url) if !(url.is_empty() || url == "about:blank") => url,
            _ => self.next.borrow().clone(),
        }
    }

    fn json(&self, web: &Web) -> Value {
        let (back, forward) = web.can_go();
        json!({"url": self.url(Some(web)), "title": web.title(), "canGoBack": back, "canGoForward": forward, "loading": self.loading.get()})
    }
}

/// Connects a website page. `changed` runs when its address, title or loading state changes,
/// `full` when a video wants the whole screen.
fn wire(web: &Web, owner: HWND, profile: &'static str, status: Rc<Status>, changed: Rc<dyn Fn()>, full: impl Fn(bool) + 'static) -> Result<()> {
    web.base_settings(false)?;
    site_menu(web);
    web.on_key(move |key, ctrl| window_key(owner, key, ctrl));
    let wv = &web.wv;
    unsafe {
        wv.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |wv, args| {
                let (Some(wv), Some(args)) = (wv, args) else { return Ok(()) };
                args.SetHandled(true)?;
                let url = web::text(|p| args.Uri(p));
                if !is_http(&url) {
                    return Ok(());
                }
                let f = args.WindowFeatures()?;
                // window.open() with a size is a sign-in window: the page waits for its answer. Any other link opens here.
                if web::flag(|p| f.HasSize(p)) || web::flag(|p| f.HasPosition(p)) {
                    return popup(&args, &f, profile);
                }
                wv.Navigate(&HSTRING::from(url))
            })),
            &mut 0,
        )?;
        wv.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                let Some(args) = args else { return Ok(()) };
                args.cast::<ICoreWebView2PermissionRequestedEventArgs3>()?.SetSavesInProfile(false)?;
                args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)
            })),
            &mut 0,
        )?;
        wv.cast::<ICoreWebView2_18>()?.add_LaunchingExternalUriScheme(
            &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| args.map_or(Ok(()), |a| a.SetCancel(true)))),
            &mut 0,
        )?;
        let (s, c) = (status.clone(), changed.clone());
        wv.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let url = web::text(|p| args.Uri(p));
                if !is_http(&url) && url != "about:blank" {
                    return args.SetCancel(true);
                }
                s.loading.set(true);
                *s.next.borrow_mut() = url;
                c();
                Ok(())
            })),
            &mut 0,
        )?;
        let (s, c) = (status, changed.clone());
        wv.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |_, _| {
                s.loading.set(false);
                c();
                Ok(())
            })),
            &mut 0,
        )?;
        let c = changed.clone();
        wv.add_SourceChanged(
            &SourceChangedEventHandler::create(Box::new(move |_, _| {
                c();
                Ok(())
            })),
            &mut 0,
        )?;
        let c = changed.clone();
        wv.add_HistoryChanged(
            &HistoryChangedEventHandler::create(Box::new(move |_, _| {
                c();
                Ok(())
            })),
            &mut 0,
        )?;
        wv.add_DocumentTitleChanged(
            &DocumentTitleChangedEventHandler::create(Box::new(move |_, _| {
                changed();
                Ok(())
            })),
            &mut 0,
        )?;
        wv.add_ContainsFullScreenElementChanged(
            &ContainsFullScreenElementChangedEventHandler::create(Box::new(move |wv, _| {
                full(wv.is_some_and(|wv| web::flag(|p| wv.ContainsFullScreenElement(p))));
                Ok(())
            })),
            &mut 0,
        )
    }
}

/// Puts the imported cookies into a profile before its first page opens, then runs `ready`.
fn with_cookies(web: &Web, profile: &str, ready: impl FnOnce() + 'static) {
    let Some((file, cookies)) = import::waiting(&app().data, profile) else {
        return ready();
    };
    let web2 = web.clone();
    web.cdp("", "Network.setCookies", &json!({"cookies": cookies}), move |r| {
        if r.is_err() {
            // One that the engine refuses stops the whole list, so each goes alone.
            cookies
                .as_array()
                .into_iter()
                .flatten()
                .for_each(|c| web2.cdp("", "Network.setCookie", c, |_| {}));
        }
        let _ = std::fs::remove_file(file);
        ready();
    });
}

// ---- the page inside the feed reader ----

#[derive(Default)]
pub struct Embed {
    host: Cell<HWND>,
    web: RefCell<Option<Web>>,
    status: RefCell<Rc<Status>>,
    bounds: Cell<[f64; 4]>,
    visible: Cell<bool>,
    /// A video fills the window. Holds whether the window was full screen before.
    full: Cell<Option<bool>>,
}

impl Embed {
    pub fn url(&self) -> String {
        self.status.borrow().url(self.web.borrow().as_ref())
    }

    pub fn show(&self, url: &str) {
        if !is_http(url) {
            return;
        }
        let status = self.status.borrow().clone();
        *status.next.borrow_mut() = url.to_string();
        if let Some(web) = self.web.borrow().as_ref() {
            return web.go(url);
        }
        if !self.host.get().is_invalid() {
            return; // it is starting, and opens the latest address
        }
        let host = host_window(app().hwnd);
        self.host.set(host);
        self.layout();
        app().with_env(move |env| {
            web::create(env, host, "feedweb", [255; 4], move |web| {
                let app = app();
                let Ok(web) = web else { return };
                if app.embed.host.get() != host {
                    return web.close(); // left while it was starting
                }
                let changed: Rc<dyn Fn()> = Rc::new(|| {
                    let app = crate::app::app();
                    if let Some(web) = app.embed.web.borrow().as_ref() {
                        app.send("embed:state", app.embed.status.borrow().json(web));
                    }
                });
                if let Err(e) = wire(&web, app.hwnd, "feedweb", status, changed, |on| {
                    win::later(move || crate::app::app().embed.set_full(on))
                }) {
                    crate::errlog::write("FEED PAGE", &e.to_string());
                }
                *app.embed.web.borrow_mut() = Some(web.clone());
                app.embed.layout();
                with_cookies(&web.clone(), "feedweb", move || {
                    let url = crate::app::app().embed.status.borrow().next.borrow().clone();
                    web.go(&url);
                });
            });
        });
    }

    fn set_full(&self, on: bool) {
        let app = app();
        let is_full = app.place.is_full();
        let before = if on {
            self.full.replace(Some(is_full)).unwrap_or(is_full)
        } else {
            self.full.take().unwrap_or(is_full)
        };
        if is_full != (on || before) {
            app.place.toggle_full(app.hwnd);
        }
        self.layout();
    }

    pub fn set_bounds(&self, bounds: [f64; 4]) {
        self.bounds.set(bounds);
        self.layout();
    }

    pub fn set_visible(&self, on: bool) {
        self.visible.set(on);
        self.layout();
    }

    pub fn layout(&self) {
        let host = self.host.get();
        if host.is_invalid() {
            return;
        }
        let app = app();
        let on = self.visible.get();
        if self.full.get().is_some() {
            let (w, h) = win::client_size(app.hwnd);
            win::move_to(host, 0, 0, w, h);
        } else {
            let [x, y, w, h] = self.bounds.get().map(|n| win::px(app.hwnd, n));
            win::move_to(host, x, y, w, h);
        }
        win::show(host, on);
        if on {
            win::to_top(host);
        }
        if let Some(web) = self.web.borrow().as_ref() {
            web.fit();
            web.visible(on && unsafe { IsWindowVisible(app.hwnd).as_bool() });
        }
    }

    pub fn window_shown(&self, on: bool) {
        if let Some(web) = self.web.borrow().as_ref() {
            web.visible(on && self.visible.get());
        }
    }

    pub fn moved(&self) {
        if let Some(web) = self.web.borrow().as_ref() {
            let _ = unsafe { web.ctl.NotifyParentWindowPositionChanged() };
        }
    }

    pub fn act(&self, what: &str) {
        if let Some(web) = self.web.borrow().as_ref() {
            act(web, what);
        }
    }

    pub fn destroy(&self) {
        if self.full.get().is_some() {
            self.set_full(false);
        }
        if let Some(web) = self.web.take() {
            web.close();
        }
        self.status.take();
        let host = self.host.take();
        if !host.is_invalid() {
            let _ = unsafe { DestroyWindow(host) };
        }
    }
}

// ---- windows of their own ----

/// An in-app browser window, or a sign-in popup (no toolbar, no saved place).
struct Window {
    hwnd: HWND,
    host: HWND,
    bar_host: HWND,
    bar: RefCell<Option<Web>>,
    page: RefCell<Option<Web>>,
    status: Rc<Status>,
    place: Option<Rc<Place>>,
    full: Cell<Option<bool>>,
}

thread_local!(static OPEN: RefCell<Vec<Rc<Window>>> = const { RefCell::new(Vec::new()) });

fn find(hwnd: HWND) -> Option<Rc<Window>> {
    OPEN.with_borrow(|o| o.iter().find(|w| w.hwnd == hwnd).cloned())
}

pub fn close_all() {
    let all = OPEN.with_borrow(|o| o.iter().map(|w| w.hwnd).collect::<Vec<_>>());
    all.into_iter().for_each(|h| drop(unsafe { DestroyWindow(h) }));
}

pub fn register_classes(icon: HICON, white: HBRUSH) {
    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        let Some(window) = find(hwnd) else {
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        };
        match msg {
            WM_SIZE => {
                window.layout();
                if let Some(place) = &window.place {
                    place.changed(hwnd);
                }
            }
            WM_MOVE => {
                if let Some(place) = &window.place {
                    place.changed(hwnd);
                }
                for web in [&window.bar, &window.page] {
                    if let Some(web) = web.borrow().as_ref() {
                        let _ = unsafe { web.ctl.NotifyParentWindowPositionChanged() };
                    }
                }
            }
            WM_SETFOCUS => {
                if let Some(web) = window.page.borrow().as_ref() {
                    web.focus();
                }
            }
            WM_DPICHANGED => {
                let r = unsafe { &*(lp.0 as *const RECT) };
                win::move_to(hwnd, r.left, r.top, r.right - r.left, r.bottom - r.top);
            }
            WM_DESTROY => {
                if let Some(place) = &window.place {
                    place.save();
                }
                OPEN.with_borrow_mut(|o| o.retain(|w| w.hwnd != hwnd));
                // Without this the page would go on in the background, with its sound.
                [&window.bar, &window.page].into_iter().filter_map(|w| w.take()).for_each(|w| w.close());
            }
            _ => {}
        }
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }
    unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }
    win::register(w!("ReadRustSite"), proc, icon, white);
    win::register(w!("ReadRustHost"), host_proc, HICON::default(), white);
}

impl Window {
    /// `owner`: the main window for the in-app browser, which stays above it.
    fn new(place: Option<Place>, owner: Option<HWND>, [x, y, w, h]: [i32; 4]) -> Option<Rc<Self>> {
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("ReadRustSite"),
                w!("Read!"),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                x,
                y,
                w,
                h,
                owner,
                None,
                Some(win::instance()),
                None,
            )
        }
        .ok()?;
        follow_theme(hwnd);
        let window = Rc::new(Self {
            hwnd,
            host: host_window(hwnd),
            bar_host: host_window(hwnd),
            bar: RefCell::default(),
            page: RefCell::default(),
            status: Rc::default(),
            place: place.map(Rc::new),
            full: Cell::default(),
        });
        OPEN.with_borrow_mut(|o| o.push(window.clone()));
        window.layout();
        match &window.place {
            Some(place) => place.show_first(hwnd),
            None => win::show(hwnd, true),
        }
        let _ = unsafe { SetForegroundWindow(hwnd) };
        Some(window)
    }

    fn layout(&self) {
        let (w, h) = win::client_size(self.hwnd);
        if w == 0 || h == 0 {
            return;
        }
        let bar = if self.place.is_some() && self.full.get().is_none() {
            win::px(self.hwnd, TOOLBAR)
        } else {
            0
        };
        win::move_to(self.bar_host, 0, 0, w, bar);
        win::show(self.bar_host, bar > 0);
        win::move_to(self.host, 0, bar, w, (h - bar).max(0));
        win::show(self.host, true);
        [&self.bar, &self.page].into_iter().for_each(|web| {
            if let Some(web) = web.borrow().as_ref() {
                web.fit();
            }
        });
    }

    fn set_full(&self, on: bool) {
        if let Some(place) = &self.place {
            let is_full = place.is_full();
            let before = if on {
                self.full.replace(Some(is_full)).unwrap_or(is_full)
            } else {
                self.full.take().unwrap_or(is_full)
            };
            if is_full != (on || before) {
                place.toggle_full(self.hwnd);
            }
            self.layout();
        }
    }

    fn changed(&self) {
        let Some(page) = self.page.borrow().clone() else { return };
        let title = page.title();
        let _ = unsafe { SetWindowTextW(self.hwnd, &HSTRING::from(if title.is_empty() { "Read!" } else { &title })) };
        if let Some(bar) = self.bar.borrow().as_ref() {
            bar.post(&json!({"event": "browser-chrome:state", "value": self.status.json(&page)}));
        }
    }

    /// Opens the page part. `ready` gets it before it goes anywhere.
    fn open_page(&self, env: &web::Env, profile: &'static str, ready: impl FnOnce(Web) + 'static) {
        let (hwnd, host, status) = (self.hwnd, self.host, self.status.clone());
        web::create(env, host, profile, [255; 4], move |web| {
            let Ok(web) = web else { return };
            let Some(window) = find(hwnd) else { return web.close() };
            let changed: Rc<dyn Fn()> = Rc::new(move || {
                if let Some(w) = find(hwnd) {
                    w.changed()
                }
            });
            let full = move |on| {
                win::later(move || {
                    if let Some(w) = find(hwnd) {
                        w.set_full(on)
                    }
                })
            };
            if let Err(e) = wire(&web, hwnd, profile, status, changed, full) {
                crate::errlog::write("BROWSER PAGE", &e.to_string());
            }
            *window.page.borrow_mut() = Some(web.clone());
            window.layout();
            web.focus();
            ready(web);
        });
    }

    fn command(&self, message: &Value) {
        let arg = message["args"][0].as_str().unwrap_or("").trim().to_string();
        let page = self.page.borrow().clone();
        match message["channel"].as_str().unwrap_or("").trim_start_matches("browser-chrome:") {
            "close" => drop(unsafe { PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }),
            "copyLink" if !arg.is_empty() => win::copy_text(&arg),
            "openExternal" => open_external(&arg),
            "navigate" if !arg.is_empty() => {
                let url = if arg.contains("://") { arg } else { format!("https://{arg}") };
                if let Some(page) = page.filter(|_| is_http(&url)) {
                    page.go(&url);
                }
            }
            what @ ("back" | "forward" | "reload") => {
                if let Some(page) = page {
                    act(&page, what);
                }
            }
            _ => {}
        }
    }
}

/// Opens an address in a new in-app browser window.
pub fn open_browser(url: &str) {
    if !is_http(url) {
        return;
    }
    let app = app();
    let (place, rect) = Place::load(app.data.join("browser-window-state.json"), 1100, 750);
    let Some(window) = Window::new(Some(place), Some(app.hwnd), rect) else {
        return;
    };
    *window.status.next.borrow_mut() = url.to_string();
    let url = url.to_string();
    app.with_env(move |env| {
        window.open_page(env, "browser", move |web| with_cookies(&web.clone(), "browser", move || web.go(&url)));
        let (hwnd, bar_host) = (window.hwnd, window.bar_host);
        web::create(env, bar_host, "app", [255; 4], move |web| {
            let Ok(web) = web else { return };
            let Some(window) = find(hwnd) else { return web.close() };
            let _ = own_page(&web, move |m| {
                if let Some(w) = find(hwnd) {
                    w.command(&m)
                }
            });
            edit_menu(&web);
            web.on_key(move |key, ctrl| window_key(hwnd, key, ctrl));
            let loaded = NavigationCompletedEventHandler::create(Box::new(move |_, _| {
                if let Some(w) = find(hwnd) {
                    w.changed();
                }
                Ok(())
            }));
            let _ = unsafe { web.wv.add_NavigationCompleted(&loaded, &mut 0) };
            web.go(&format!("{}/browser-chrome.html", web::APP_ORIGIN));
            *window.bar.borrow_mut() = Some(web);
            window.layout();
        });
    });
}

/// A real window for window.open(): it keeps its connection with the page that opened it.
fn popup(args: &ICoreWebView2NewWindowRequestedEventArgs, f: &ICoreWebView2WindowFeatures, profile: &'static str) -> Result<()> {
    let app = app();
    let (mut w, mut h) = (0, 0);
    unsafe {
        f.Width(&mut w)?;
        f.Height(&mut h)?;
    }
    let size = |n: u32, or: f64, frame: f64| win::px(app.hwnd, if n == 0 { or } else { f64::from(n.clamp(200, 4000)) } + frame);
    let deferral = unsafe { args.GetDeferral()? };
    let args = args.clone();
    let Some(window) = Window::new(None, None, [CW_USEDEFAULT, CW_USEDEFAULT, size(w, 800.0, 16.0), size(h, 600.0, 39.0)]) else {
        return Ok(());
    };
    app.with_env(move |env| {
        let hwnd = window.hwnd;
        window.open_page(env, profile, move |web| unsafe {
            let handler = WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                win::later(move || drop(DestroyWindow(hwnd)));
                Ok(())
            }));
            let _ = web.wv.add_WindowCloseRequested(&handler, &mut 0);
            let _ = args.SetNewWindow(&web.wv);
            let _ = deferral.Complete();
        });
    });
    Ok(())
}
