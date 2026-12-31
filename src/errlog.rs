//! Error log: data/logs/errors.log. Local only. Never grows past 1 MB: the oldest entries go first.
use std::{fs, path::PathBuf, sync::OnceLock};

const MAX: usize = 1024 * 1024;
const KEEP: usize = 512 * 1024;
static DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn now_iso() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetSystemTime() };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

pub fn write(kind: &str, message: &str) {
    let Some(dir) = DIR.get() else { return };
    let path = dir.join("errors.log");
    let body = readapp::logic::js::head(message, 16 * 1024);
    let entry = format!("[{}] {kind} (v{})\n{body}\n\n", now_iso(), env!("CARGO_PKG_VERSION"));
    let mut log = fs::read(&path).unwrap_or_default();
    if log.len() + entry.len() > MAX {
        let start = log.len().saturating_sub(KEEP);
        let cut = log[start..].iter().position(|b| *b == b'\n').map_or(log.len(), |i| start + i + 1);
        log.drain(..cut);
    }
    log.extend(entry.as_bytes());
    let _ = fs::write(path, log);
}

/// A marker file exists while the app runs, so the next start can tell that this run crashed.
pub fn init(data: &std::path::Path) {
    let dir = data.join("logs");
    let _ = fs::create_dir_all(&dir);
    let marker = dir.join("running.marker");
    let _ = DIR.set(dir);
    if let Ok(started) = fs::read_to_string(&marker) {
        write(
            "PREVIOUS RUN ENDED UNEXPECTEDLY",
            &format!(
                "The app did not close normally (that run started {}).\nCause: a crash, the app was force-closed, or Windows shut down.",
                started.trim()
            ),
        );
    }
    let _ = fs::write(marker, now_iso());
    let old = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        write("PANIC", &info.to_string());
        old(info);
    }));
}

pub fn clean_exit() {
    if let Some(dir) = DIR.get() {
        let _ = fs::remove_file(dir.join("running.marker"));
    }
}
