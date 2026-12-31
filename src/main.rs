#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Read!: a read-later library, feed reader and article chat. A Rust port of the Electron app, on the WebView2 engine.
mod app;
mod chat;
mod embed;
mod errlog;
mod files;
mod import;
mod ipc;
mod net;
mod notes;
mod place;
mod scan;
mod sites;
mod web;
mod win;

use std::path::{Path, PathBuf};
use windows::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError, LPARAM, WPARAM},
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx},
            Console::{ATTACH_PARENT_PROCESS, AttachConsole},
            Ole::OleInitialize,
            Threading::{CreateMutexW, GetCurrentProcess, TerminateProcess},
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            Shell::SetCurrentProcessExplicitAppUserModelID,
            WindowsAndMessaging::{AllowSetForegroundWindow, FindWindowW, PostMessageW},
        },
    },
    core::{HSTRING, w},
};

/// The data folder: beside the project's Cargo.toml when built there, else beside the program.
fn data_folder(args: &[String]) -> PathBuf {
    if let Some(folder) = option(args, "--data") {
        return std::path::absolute(&folder).unwrap_or(folder.into());
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let beside = exe.parent().unwrap_or(Path::new("."));
    let project = beside.ancestors().take(4).find(|p| p.join("Cargo.toml").exists());
    project.unwrap_or(beside).join("data")
}

fn option(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let data = data_folder(&args);
    // One running copy per data folder. A second start shows the first one's window.
    let name: String = data
        .to_string_lossy()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    let mutex = unsafe { CreateMutexW(None, false, &HSTRING::from(format!("ReadRust-{name}"))) };
    let running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if let Some(what) = ["--import-from-electron", "--import-sites"].into_iter().find(|n| args.iter().any(|a| a == n)) {
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
        let from = option(&args, "--from").map_or_else(
            || PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("read-app"),
            PathBuf::from,
        );
        let done = match what {
            _ if running => Err("Close this app first.".into()),
            "--import-sites" => import::sites(&from, &data),
            _ => import::run(&from, &data),
        };
        if let Err(e) = done {
            println!("Import failed: {e}");
            std::process::exit(1);
        }
        return;
    }
    if running {
        unsafe {
            // The first copy may still be starting.
            let window = (0..100).find_map(|_| {
                let found = FindWindowW(w!("ReadRust"), None).ok();
                if found.is_none() {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                found
            });
            if let Some(hwnd) = window {
                let _ = AllowSetForegroundWindow(u32::MAX);
                let _ = PostMessageW(Some(hwnd), app::SHOW, WPARAM(0), LPARAM(0));
            }
        }
        return;
    }
    let _ = std::fs::create_dir_all(&data);
    errlog::init(&data);
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(notes::APP_ID));
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = OleInitialize(None);
    }
    let Some(engine) = web::runtime_version() else {
        win::message(
            None,
            "Read!",
            "The Microsoft Edge WebView2 Runtime is not installed. Get it from https://developer.microsoft.com/microsoft-edge/webview2 and start Read! again.",
        );
        return;
    };
    net::init(&engine);
    if let Err(e) = win::init_queue().map_err(|e| e.to_string()).and_then(|()| app::run(data)) {
        errlog::write("START", &e);
        win::message(None, "Read!", &format!("Read! could not start.\n\n{e}"));
    }
    drop(mutex);
    // Everything is saved and every page is closed. A normal exit can wait forever for the engine's own threads.
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), 0) };
}
