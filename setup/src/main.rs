#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Setup and uninstaller in one exe: with program files appended it installs them, without it removes.

mod payload;
mod system;

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use payload::Payload;
use serde::Serialize;
use system::{APP_EXE, UNINSTALL_EXE};
use tauri::utils::config::Color;
use tauri::{AppHandle, Emitter, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use windows::Win32::UI::WindowsAndMessaging::{IDOK, MB_ICONINFORMATION, MB_OKCANCEL, MessageBoxW};
use windows::core::w;

const FILE_LIST: &str = "installed-files.json";
const ERROR_SHARING_VIOLATION: i32 = 32;
const ERROR_DISK_FULL: i32 = 112;
/// Microsoft's permanent link to the small WebView2 installer.
const WEBVIEW2_URL: &str = "https://go.microsoft.com/fwlink/p/?LinkId=2124703";

struct Setup {
    payload: Option<Payload>,
    dir: PathBuf,
    busy: AtomicBool,
    uninstalled: AtomicBool,
    web_data: PathBuf,
    progress: Mutex<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Info {
    uninstall: bool,
    update: bool,
    startup: bool,
    size: u64,
}

fn env_dir(name: &str) -> PathBuf {
    std::env::var_os(name).map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

#[tauri::command]
fn info(setup: State<Setup>) -> Info {
    let update = system::installed_dir().is_some();
    Info {
        uninstall: setup.payload.is_none(),
        update,
        // An update keeps what the user has chosen in the program.
        startup: !update || system::starts_with_windows(),
        size: setup.payload.as_ref().map_or(0, Payload::total_size),
    }
}

/// Codes the page has a text for; anything else is shown as it is.
fn describe(e: io::Error) -> String {
    match e.raw_os_error() {
        Some(ERROR_DISK_FULL) => "disk-full".into(),
        Some(ERROR_SHARING_VIOLATION) => "in-use".into(),
        _ => e.to_string(),
    }
}

/// llama-server lets go of its files a moment after the program has quit.
fn patiently<T>(mut act: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..40 {
        match act() {
            Err(e) if matches!(e.raw_os_error(), Some(ERROR_SHARING_VIOLATION | 5)) => {
                std::thread::sleep(Duration::from_millis(100));
            }
            done => return done,
        }
    }
    act()
}

#[tauri::command(async)]
fn install(app: AppHandle, setup: State<Setup>, startup: bool) -> Result<(), String> {
    let payload = setup.payload.as_ref().ok_or("Nothing to install")?;
    if setup.busy.swap(true, Ordering::SeqCst) {
        return Err("Already installing".into());
    }
    let result = (|| {
        system::stop_app();
        let total = payload.total_size();
        *setup.progress.lock().unwrap() = 0;
        unpack_all(payload, &setup.dir, |n| {
            let mut done = setup.progress.lock().unwrap();
            let before = *done * 200 / total;
            *done += n;
            if *done * 200 / total != before {
                let _ = app.emit("progress", *done as f64 / total as f64);
            }
        })
        .map_err(describe)?;
        system::create_shortcuts(&setup.dir)?;
        system::register(&setup.dir, &app.package_info().version.to_string(), total).map_err(describe)?;
        system::set_startup(&setup.dir, startup).map_err(describe)
    })();
    setup.busy.store(false, Ordering::SeqCst);
    result
}

fn unpack_all(payload: &Payload, dir: &Path, mut wrote: impl FnMut(u64)) -> io::Result<()> {
    let mut exe = File::open(std::env::current_exe()?)?;
    fs::create_dir_all(dir)?;
    // Written first, so that even a half-finished install can be removed.
    let paths: Vec<&str> = payload.files.iter().map(|f| f.path.as_str()).collect();
    fs::write(dir.join(FILE_LIST), serde_json::to_vec(&paths)?)?;

    let mut uninstaller = patiently(|| File::create(dir.join(UNINSTALL_EXE)))?;
    io::copy(&mut io::Read::take(&exe, payload.exe_len), &mut uninstaller)?;

    for file in &payload.files {
        let path = dir.join(&file.path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = patiently(|| File::create(&path))?;
        file.unpack(&mut exe, &mut out, &mut wrote)?;
    }
    Ok(())
}

#[tauri::command(async)]
fn uninstall(setup: State<Setup>, delete_settings: bool) -> Result<(), String> {
    if setup.payload.is_some() || setup.busy.swap(true, Ordering::SeqCst) {
        return Err("Cannot uninstall now".into());
    }
    let result = (|| {
        system::stop_app();
        let list = fs::read(setup.dir.join(FILE_LIST))?;
        let paths: Vec<String> = serde_json::from_slice(&list)?;
        for path in &paths {
            match patiently(|| fs::remove_file(setup.dir.join(path))) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        // Only empty folders go: files the user has put there stay.
        for folder in ["bin", "models", "licenses"] {
            let _ = fs::remove_dir(setup.dir.join(folder));
        }
        let _ = fs::remove_file(setup.dir.join(FILE_LIST));
        system::remove_shortcuts();
        system::unregister();
        let _ = fs::remove_dir_all(env_dir("LOCALAPPDATA").join("com.saytype.app"));
        if delete_settings {
            let _ = fs::remove_dir_all(env_dir("APPDATA").join(system::APP_NAME));
        }
        Ok(())
    })()
    .map_err(describe);
    setup.uninstalled.store(result.is_ok(), Ordering::SeqCst);
    setup.busy.store(false, Ordering::SeqCst);
    result
}

#[tauri::command]
fn launch(app: AppHandle, setup: State<Setup>) -> Result<(), String> {
    std::process::Command::new(setup.dir.join(APP_EXE))
        .current_dir(&setup.dir)
        .spawn()
        .map_err(describe)?;
    app.exit(0);
    Ok(())
}

/// Windows 11 has WebView2; an old Windows 10 may not, and both setup and program need it.
fn ensure_webview2() -> bool {
    if tauri::webview_version().is_ok() {
        return true;
    }
    let agreed = unsafe {
        MessageBoxW(
            None,
            w!("sayType needs Microsoft Edge WebView2, a free Windows component.\nDownload and install it now?"),
            w!("sayType"),
            MB_OKCANCEL | MB_ICONINFORMATION,
        )
    } == IDOK;
    if !agreed {
        return false;
    }
    let file = std::env::temp_dir().join("sayType-WebView2Setup.exe");
    let downloaded = system::hidden("curl.exe").args(["-fsSL", "-o"]).arg(&file).arg(WEBVIEW2_URL).status();
    if downloaded.is_ok_and(|s| s.success()) {
        let _ = std::process::Command::new(&file).args(["/silent", "/install"]).status();
    }
    let _ = fs::remove_file(&file);
    let ready = tauri::webview_version().is_ok();
    if !ready {
        unsafe {
            MessageBoxW(
                None,
                w!("WebView2 could not be installed. Check the internet connection and start the setup again."),
                w!("sayType"),
                MB_ICONINFORMATION,
            );
        }
    }
    ready
}

fn main() {
    let exe = std::env::current_exe().expect("own path");
    let payload = File::open(&exe).and_then(|mut f| Payload::read(&mut f)).unwrap_or_else(|e| {
        let text = windows::core::HSTRING::from(format!("sayType: {e}\nPlease download it again."));
        unsafe { MessageBoxW(None, &text, w!("sayType"), MB_ICONINFORMATION) };
        std::process::exit(1);
    });
    let own_dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let dir = match payload {
        Some(_) => system::installed_dir()
            .unwrap_or_else(|| env_dir("LOCALAPPDATA").join("Programs").join(system::APP_NAME)),
        None => own_dir,
    };
    if !ensure_webview2() {
        return;
    }

    let web_data = std::env::temp_dir().join(format!("saytype-setup-{}", std::process::id()));
    let setup = Setup {
        payload,
        dir,
        busy: AtomicBool::new(false),
        uninstalled: AtomicBool::new(false),
        web_data: web_data.clone(),
        progress: Mutex::new(0),
    };

    tauri::Builder::default()
        .manage(setup)
        .invoke_handler(tauri::generate_handler![info, install, uninstall, launch])
        .setup(move |app| {
            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("setup.html".into()))
                .title("sayType")
                .decorations(false)
                .resizable(false)
                .maximizable(false)
                .inner_size(620.0, 400.0)
                .data_directory(web_data)
                .background_color(Color(10, 10, 10, 255))
                .center()
                // Shown by the page once it is drawn, so nothing flashes
                .visible(false)
                .on_page_load(|window, _| {
                    let _ = window.show();
                    let _ = window.set_focus();
                })
                .build()?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event
                && window.state::<Setup>().busy.load(Ordering::SeqCst)
            {
                api.prevent_close();
            }
        })
        .build(tauri::generate_context!())
        .expect("error building the setup")
        .run(|app, event| {
            if let RunEvent::Exit = event {
                let setup = app.state::<Setup>();
                let gone = setup.uninstalled.load(Ordering::SeqCst).then_some(setup.dir.as_path());
                system::clean_up_after_exit(&setup.web_data, gone);
            }
        });
}
