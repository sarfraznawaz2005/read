//! Windows notifications, and starting with Windows.
use std::{cell::RefCell, collections::VecDeque, path::Path};
use windows::{
    Data::Xml::Dom::XmlDocument,
    Foundation::TypedEventHandler,
    UI::Notifications::{ToastNotification, ToastNotificationManager},
    Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW},
    core::{HSTRING, IInspectable, Result},
};

pub const APP_ID: &str = "com.readapp.desktop.rust";

fn set(key: &str, name: &str, value: &str) {
    let value = HSTRING::from(value);
    let _ = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            &HSTRING::from(name),
            REG_SZ.0,
            Some(value.as_ptr().cast()),
            (value.len() as u32 + 1) * 2,
        )
    };
}

/// Windows shows this name and picture with the notifications.
pub fn register(icon: &Path) {
    let key = format!("Software\\Classes\\AppUserModelId\\{APP_ID}");
    set(&key, "DisplayName", "Read! (Rust)");
    set(&key, "IconUri", &icon.to_string_lossy());
}

/// Its own entry: the original app's entry stays as it is.
pub fn start_with_windows(on: bool) {
    const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    if on {
        set(RUN, APP_ID, &format!("\"{}\"", std::env::current_exe().unwrap_or_default().display()));
    } else {
        let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN), &HSTRING::from(APP_ID)) };
    }
}

pub fn show(title: &str, body: &str, clicked: fn()) {
    // Kept, or a later click would do nothing.
    thread_local!(static LIVE: RefCell<VecDeque<ToastNotification>> = const { RefCell::new(VecDeque::new()) });
    let make = || -> Result<ToastNotification> {
        let doc = XmlDocument::new()?;
        let esc = |t: &str| t.replace('&', "&amp;").replace('<', "&lt;");
        doc.LoadXml(&HSTRING::from(format!(
            r#"<toast><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual></toast>"#,
            esc(title),
            esc(body)
        )))?;
        let toast = ToastNotification::CreateToastNotification(&doc)?;
        toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(move |_, _| {
            crate::win::on_ui(clicked);
            Ok(())
        }))?;
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))?.Show(&toast)?;
        Ok(toast)
    };
    match make() {
        Ok(toast) => LIVE.with_borrow_mut(|l| {
            l.push_back(toast);
            if l.len() > 20 {
                l.pop_front();
            }
        }),
        Err(e) => crate::errlog::write("NOTIFICATION", &e.to_string()),
    }
}
