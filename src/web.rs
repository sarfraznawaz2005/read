//! WebView2: the browser engine, one control per page, and DevTools-protocol calls.
use crate::win;
use serde_json::Value;
use std::{cell::RefCell, path::Path, rc::Rc};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    Win32::{
        Foundation::{HWND, RECT},
        UI::{Input::KeyboardAndMouse::*, Shell::SHCreateMemStream},
    },
    core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, Result},
};

pub const APP_ORIGIN: &str = "https://app.readapp.invalid";
pub type Env = ICoreWebView2Environment13;

/// Reads a text property: `text(|p| unsafe { x.Uri(p) })`.
pub fn text(f: impl FnOnce(*mut PWSTR) -> Result<()>) -> String {
    let mut p = PWSTR::null();
    if f(&mut p).is_ok() { win::take(p) } else { String::new() }
}

pub fn flag(f: impl FnOnce(*mut BOOL) -> Result<()>) -> bool {
    let mut b = BOOL(0);
    f(&mut b).is_ok() && b.as_bool()
}

pub fn runtime_version() -> Option<String> {
    let v = text(|p| unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), p) });
    v.split(' ').next().filter(|v| !v.is_empty()).map(str::to_string)
}

pub fn create_env(folder: &Path, done: impl FnOnce(Result<Env>) + 'static) {
    let options = CoreWebView2EnvironmentOptions::default();
    unsafe {
        // Articles with http pictures show them, as in the original.
        options.set_additional_browser_arguments("--disable-features=AutoupgradeMixedContent".to_string());
        options.set_enable_tracking_prevention(false);
        let options: ICoreWebView2EnvironmentOptions = options.into();
        let done = Rc::new(RefCell::new(Some(done)));
        let done2 = done.clone();
        let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |status, env| {
            if let Some(done) = done2.take() {
                done(status.and_then(|()| env.ok_or_else(windows::core::Error::empty)).and_then(|e| e.cast()));
            }
            Ok(())
        }));
        if let Err(e) = CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &HSTRING::from(folder), &options, &handler)
            && let Some(done) = done.take()
        {
            done(Err(e));
        }
    }
}

/// One browser control, filling its host window.
#[derive(Clone)]
pub struct Web {
    pub env: Env,
    pub hwnd: HWND,
    pub ctl: ICoreWebView2Controller,
    pub wv: ICoreWebView2,
}

pub fn create(env: &Env, hwnd: HWND, profile: &str, background: [u8; 4], done: impl FnOnce(Result<Web>) + 'static) {
    let env2 = env.clone();
    let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |status, ctl| {
        done(status.and_then(|()| ctl.ok_or_else(windows::core::Error::empty)).and_then(|ctl| {
            let web = Web {
                env: env2,
                hwnd,
                wv: unsafe { ctl.CoreWebView2()? },
                ctl,
            };
            web.fit();
            Ok(web)
        }));
        Ok(())
    }));
    let start = || unsafe {
        let env10: ICoreWebView2Environment10 = env.cast()?;
        let options = env10.CreateCoreWebView2ControllerOptions()?;
        options.SetProfileName(&HSTRING::from(profile))?;
        let [a, r, g, b] = background;
        options
            .cast::<ICoreWebView2ControllerOptions3>()?
            .SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: a, R: r, G: g, B: b })?;
        env10.CreateCoreWebView2ControllerWithOptions(hwnd, &options, &handler)
    };
    if let Err(e) = start() {
        crate::errlog::write("PAGE NOT CREATED", &e.to_string());
    }
}

impl Web {
    pub fn fit(&self) {
        let (right, bottom) = win::client_size(self.hwnd);
        let _ = unsafe {
            self.ctl.SetBounds(RECT {
                left: 0,
                top: 0,
                right,
                bottom,
            })
        };
    }

    /// Tells the engine whether the page can be seen. It does not notice by itself that a hidden window opened.
    pub fn visible(&self, on: bool) {
        let _ = unsafe { self.ctl.SetIsVisible(on) };
    }

    pub fn url(&self) -> String {
        text(|p| unsafe { self.wv.Source(p) })
    }

    pub fn title(&self) -> String {
        text(|p| unsafe { self.wv.DocumentTitle(p) })
    }

    pub fn go(&self, url: &str) {
        if let Err(e) = unsafe { self.wv.Navigate(&HSTRING::from(url)) } {
            eprintln!("Could not open the address: {e}");
        }
    }

    pub fn can_go(&self) -> (bool, bool) {
        unsafe { (flag(|p| self.wv.CanGoBack(p)), flag(|p| self.wv.CanGoForward(p))) }
    }

    pub fn focus(&self) {
        let _ = unsafe { self.ctl.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) };
    }

    /// A DevTools-protocol call. `session` is "" for the page itself, else an embedded frame's session.
    pub fn cdp(&self, session: &str, method: &str, params: &Value, done: impl FnOnce(std::result::Result<Value, String>) + 'static) {
        let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, result| {
            let value: Value = serde_json::from_str(&result).unwrap_or_default();
            done(match (status, &value["error"]) {
                (Ok(()), Value::Null) => Ok(value),
                (_, error) if !error.is_null() => Err(error["message"].as_str().unwrap_or("error").to_string()),
                (Err(e), _) => Err(e.to_string()),
                (Ok(()), _) => Ok(value),
            });
            Ok(())
        }));
        let _ = unsafe {
            self.wv.cast::<ICoreWebView2_11>().and_then(|w| {
                w.CallDevToolsProtocolMethodForSession(&HSTRING::from(session), &HSTRING::from(method), &HSTRING::from(params.to_string()), &handler)
            })
        };
    }

    /// Settings shared by every page.
    pub fn base_settings(&self, own_page: bool) -> Result<()> {
        unsafe {
            let s: ICoreWebView2Settings9 = self.wv.Settings()?.cast()?;
            s.SetIsStatusBarEnabled(false)?;
            s.SetIsBuiltInErrorPageEnabled(!own_page)?;
            s.SetIsZoomControlEnabled(false)?;
            s.SetAreBrowserAcceleratorKeysEnabled(false)?;
            s.SetAreHostObjectsAllowed(false)?;
            s.SetIsWebMessageEnabled(own_page)?;
            s.SetIsPinchZoomEnabled(!own_page)?;
            s.SetIsGeneralAutofillEnabled(false)?;
            s.SetIsPasswordAutosaveEnabled(false)?;
            s.SetIsSwipeNavigationEnabled(false)?;
            s.SetIsReputationCheckingRequired(false)?;
            Ok(())
        }
    }

    /// Calls `f` with the key and whether Ctrl is down. True: the key was used.
    pub fn on_key(&self, f: impl Fn(VIRTUAL_KEY, bool) -> bool + 'static) {
        let handler = AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let (mut kind, mut vk) = (COREWEBVIEW2_KEY_EVENT_KIND(0), 0);
                unsafe {
                    args.KeyEventKind(&mut kind)?;
                    args.VirtualKey(&mut vk)?;
                }
                if kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN && f(VIRTUAL_KEY(vk as u16), win::key_down(VK_CONTROL) && !win::key_down(VK_MENU)) {
                    unsafe { args.SetHandled(true)? };
                }
            }
            Ok(())
        }));
        let _ = unsafe { self.ctl.add_AcceleratorKeyPressed(&handler, &mut 0) };
    }

    /// A message to one of the app's own pages.
    pub fn post(&self, message: &Value) {
        let _ = unsafe { self.wv.PostWebMessageAsJson(&HSTRING::from(message.to_string())) };
    }

    /// Messages of the app's own pages.
    pub fn on_message(&self, f: impl Fn(Value) + 'static) {
        let handler = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args
                && text(|p| unsafe { args.Source(p) }).starts_with(APP_ORIGIN)
            {
                f(serde_json::from_str(&text(|p| unsafe { args.WebMessageAsJson(p) })).unwrap_or_default());
            }
            Ok(())
        }));
        let _ = unsafe { self.wv.add_WebMessageReceived(&handler, &mut 0) };
    }

    /// Less memory while nobody looks at the page.
    pub fn rest(&self, on: bool) {
        let level = if on {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
        } else {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
        };
        let _ = unsafe { self.wv.cast::<ICoreWebView2_19>().and_then(|w| w.SetMemoryUsageTargetLevel(level)) };
    }

    /// Answers requests for the app's own address with files built into the program. `f` gets the path and query.
    pub fn serve(&self, f: impl Fn(&str) -> Option<(std::borrow::Cow<'static, [u8]>, &'static str)> + 'static) -> Result<()> {
        let env = self.env.clone();
        unsafe {
            self.wv
                .AddWebResourceRequestedFilter(&HSTRING::from(format!("{APP_ORIGIN}/*")), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?
        };
        self.on_request(move |args, request| {
            let url = text(|p| unsafe { request.Uri(p) });
            let Some(path) = url.strip_prefix(APP_ORIGIN) else { return Ok(()) };
            let response = match f(path) {
                Some((body, mime)) => respond(&env, 200, &body, &format!("Content-Type: {mime}\nCache-Control: no-store"))?,
                None => respond(&env, 404, b"", "")?,
            };
            unsafe { args.SetResponse(&response) }
        })
    }

    pub fn on_request(&self, f: impl Fn(&ICoreWebView2WebResourceRequestedEventArgs, &ICoreWebView2WebResourceRequest) -> Result<()> + 'static) -> Result<()> {
        let handler = WebResourceRequestedEventHandler::create(Box::new(move |_, args| match args {
            Some(args) => {
                let request = unsafe { args.Request()? };
                f(&args, &request)
            }
            None => Ok(()),
        }));
        unsafe { self.wv.add_WebResourceRequested(&handler, &mut 0) }
    }

    pub fn close(&self) {
        let _ = unsafe { self.ctl.Close() };
    }
}

pub fn respond(env: &Env, status: i32, body: &[u8], headers: &str) -> Result<ICoreWebView2WebResourceResponse> {
    unsafe {
        let stream = SHCreateMemStream(Some(body));
        env.cast::<ICoreWebView2Environment>()?.CreateWebResourceResponse(
            stream.as_ref(),
            status,
            &HSTRING::from(if status == 200 { "OK" } else { "Blocked" }),
            &HSTRING::from(headers),
        )
    }
}
