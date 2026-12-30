#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Setup and uninstaller in one exe: with program files appended it installs them and downloads the
//! models, without it removes.

mod fetch;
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
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_SHARING_VIOLATION: i32 = 32;
const ERROR_DISK_FULL: i32 = 112;
/// Microsoft's permanent link to the small WebView2 installer.
const WEBVIEW2_URL: &str = "https://go.microsoft.com/fwlink/p/?LinkId=2124703";

impl Setup {
    fn dir(&self) -> PathBuf {
        self.dir.lock().unwrap().clone()
    }
}

struct Setup {
    payload: Option<Payload>,
    dir: Mutex<PathBuf>,
    busy: AtomicBool,
    /// The window was closed during the download.
    cancelled: AtomicBool,
    installed: AtomicBool,
    uninstalled: AtomicBool,
    web_data: PathBuf,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Info {
    uninstall: bool,
    update: bool,
    startup: bool,
    size: u64,
    place: Place,
}

/// Where the program goes, how many bytes are free there and how many have to be downloaded.
#[derive(Serialize)]
struct Place {
    dir: String,
    free: Option<u64>,
    download: u64,
}

#[derive(Clone, Serialize)]
struct Progress {
    done: u64,
    total: u64,
    downloading: bool,
}

impl Place {
    fn of(dir: &Path) -> Self {
        Self { dir: dir.display().to_string(), free: system::free_space(dir), download: fetch::download_size(dir) }
    }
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
        size: setup.payload.as_ref().map_or(0, |p| p.total_size() + fetch::total_size()),
        place: Place::of(&setup.dir()),
    }
}

/// A folder and the folders in it, for the folder screen. An empty path stands for the list of disks.
#[derive(Serialize)]
struct Folder {
    path: String,
    parent: Option<String>,
    folders: Vec<String>,
}

#[tauri::command(async)]
fn list_folder(path: String) -> Result<Folder, String> {
    if path.is_empty() {
        return Ok(Folder { path, parent: None, folders: system::disks() });
    }
    // A folder that does not exist yet shows the closest one that does.
    let dir = absolute(&path)?.ancestors().find(|p| p.is_dir()).ok_or("bad-path")?.to_path_buf();
    let mut folders = system::folders_in(&dir).map_err(describe)?;
    folders.sort_by_key(|name| name.to_lowercase());
    let parent = dir.parent().map(|p| p.display().to_string()).unwrap_or_default();
    Ok(Folder { path: dir.display().to_string(), parent: Some(parent), folders })
}

fn absolute(path: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(path.trim());
    let plain = path.components().all(|c| !matches!(c, std::path::Component::ParentDir));
    if path.is_absolute() && plain { Ok(path) } else { Err("bad-path".into()) }
}

#[tauri::command(async)]
fn set_dir(setup: State<Setup>, path: String) -> Result<Place, String> {
    let picked = absolute(&path)?;
    if !picked.ancestors().any(Path::is_dir) {
        return Err("bad-path".into());
    }
    // The program gets a folder of its own, not mixed with what is already in the picked one.
    let own = picked.file_name().is_some_and(|n| n.eq_ignore_ascii_case(system::APP_ID));
    let dir = if own { picked } else { picked.join(system::APP_ID) };
    if setup.payload.is_none() || setup.busy.load(Ordering::SeqCst) {
        return Err("Cannot change the folder now".into());
    }
    let place = Place::of(&dir);
    let before = std::mem::replace(&mut *setup.dir.lock().unwrap(), dir);
    if before != setup.dir() {
        fetch::discard(&before);
    }
    Ok(place)
}

/// Codes the page has a text for; anything else is shown as it is.
fn describe(e: io::Error) -> String {
    match e.raw_os_error() {
        Some(ERROR_DISK_FULL) => "disk-full".into(),
        Some(ERROR_SHARING_VIOLATION) => "in-use".into(),
        Some(ERROR_ACCESS_DENIED) => "no-access".into(),
        _ => e.to_string(),
    }
}

/// llama-server lets go of its files a moment after the program has quit.
pub fn patiently<T>(mut act: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..40 {
        match act() {
            Err(e) if matches!(e.raw_os_error(), Some(ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED)) => {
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
    setup.cancelled.store(false, Ordering::SeqCst);
    let dir = setup.dir();
    let result = (|| {
        let missing = fetch::missing(&dir);
        // An update writes over the old program files, so they need next to nothing.
        let program = if dir.join(APP_EXE).exists() { 0 } else { payload.total_size() };
        let needed = program + missing.iter().map(|m| m.size).sum::<u64>();
        if system::free_space(&dir).is_some_and(|free| free < needed) {
            return Err("disk-full".into());
        }
        let to_download: u64 = missing.iter().map(|m| m.download).sum();
        let total = to_download + payload.total_size();
        let report = |done: u64, downloading: bool| {
            let _ = app.emit("progress", Progress { done, total: if downloading { to_download } else { total }, downloading });
        };
        // The running program is left alone until everything is here.
        fetch::download(&missing, &dir, &setup.cancelled, |done| report(done, true))?;
        system::stop_app();
        system::stop_old_apps();
        let mut done = to_download;
        report(done, false);
        unpack_all(payload, &dir, |n| {
            done += n;
            report(done, false);
        })
        .map_err(describe)?;
        fetch::put_in_place(&dir).map_err(describe)?;
        system::create_shortcuts(&dir)?;
        system::register(&dir, &app.package_info().version.to_string(), payload.total_size() + fetch::total_size()).map_err(describe)?;
        system::set_startup(&dir, startup).map_err(describe)
    })();
    setup.installed.store(result.is_ok(), Ordering::SeqCst);
    setup.busy.store(false, Ordering::SeqCst);
    if result.as_ref().is_err_and(|e| e == fetch::CANCELLED) {
        app.exit(0);
    }
    result
}

fn unpack_all(payload: &Payload, dir: &Path, mut wrote: impl FnMut(u64)) -> io::Result<()> {
    let mut exe = File::open(std::env::current_exe()?)?;
    fs::create_dir_all(dir)?;
    // Written first, so that even a half-finished install can be removed.
    let paths: Vec<String> = payload.files.iter().map(|f| f.path.clone()).chain(fetch::all_paths()).collect();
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
    let dir = setup.dir();
    let result = (|| {
        system::stop_app();
        let list = fs::read(dir.join(FILE_LIST))?;
        let paths: Vec<String> = serde_json::from_slice(&list)?;
        for path in &paths {
            match patiently(|| fs::remove_file(dir.join(path))) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        // Only empty folders go: files the user has put there stay.
        for folder in ["bin", "models", "licenses"] {
            let _ = fs::remove_dir(dir.join(folder));
        }
        let _ = fs::remove_file(dir.join(FILE_LIST));
        system::remove_shortcuts();
        system::unregister();
        let _ = fs::remove_dir_all(env_dir("LOCALAPPDATA").join("com.typeless-voice.app"));
        if delete_settings {
            let _ = fs::remove_dir_all(env_dir("APPDATA").join(system::APP_ID));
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
    std::process::Command::new(setup.dir().join(APP_EXE))
        .current_dir(setup.dir())
        .spawn()
        .map_err(describe)?;
    app.exit(0);
    Ok(())
}

/// Opens one of the About links in the default browser. The page picks a name, never a URL.
#[tauri::command]
fn open_link(link: &str) -> Result<(), String> {
    let url = match link {
        "author" => "https://github.com/eternalyouthy",
        "repo" => "https://github.com/eternalyouthy/typeless",
        "releases" => "https://github.com/eternalyouthy/typeless/releases",
        _ => return Err(format!("Unknown link: {link}")),
    };
    std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn()
        .map(|_| ())
        .map_err(describe)
}

/// Windows 11 has WebView2; an old Windows 10 may not, and both setup and program need it.
fn ensure_webview2() -> bool {
    if tauri::webview_version().is_ok() {
        return true;
    }
    let agreed = unsafe {
        MessageBoxW(
            None,
            w!("typeless needs Microsoft Edge WebView2, a free Windows component.\nDownload and install it now?"),
            w!("typeless"),
            MB_OKCANCEL | MB_ICONINFORMATION,
        )
    } == IDOK;
    if !agreed {
        return false;
    }
    let file = std::env::temp_dir().join("typeless-WebView2Setup.exe");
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
                w!("typeless"),
                MB_ICONINFORMATION,
            );
        }
    }
    ready
}

fn main() {
    let exe = std::env::current_exe().expect("own path");
    let payload = File::open(&exe).and_then(|mut f| Payload::read(&mut f)).unwrap_or_else(|e| {
        let text = windows::core::HSTRING::from(format!("typeless: {e}\nPlease download it again."));
        unsafe { MessageBoxW(None, &text, w!("typeless"), MB_ICONINFORMATION) };
        std::process::exit(1);
    });
    let own_dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let dir = match payload {
        Some(_) => system::installed_dir()
            .unwrap_or_else(|| env_dir("LOCALAPPDATA").join("Programs").join(system::APP_ID)),
        None => own_dir,
    };
    if !ensure_webview2() {
        return;
    }

    let web_data = std::env::temp_dir().join(format!("typeless-setup-{}", std::process::id()));
    let setup = Setup {
        payload,
        dir: Mutex::new(dir),
        busy: AtomicBool::new(false),
        cancelled: AtomicBool::new(false),
        installed: AtomicBool::new(false),
        uninstalled: AtomicBool::new(false),
        web_data: web_data.clone(),
    };

    tauri::Builder::default()
        .manage(setup)
        .invoke_handler(tauri::generate_handler![info, list_folder, set_dir, install, uninstall, launch, open_link])
        .setup(move |app| {
            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("setup.html".into()))
                .title("typeless")
                .decorations(false)
                .resizable(false)
                .maximizable(false)
                .inner_size(620.0, 400.0)
                .data_directory(web_data)
                // Always the dark look of the program, also in a light Windows
                .theme(Some(tauri::Theme::Dark))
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
                // A download stops and then ends the setup; copying files takes a moment and is finished.
                window.state::<Setup>().cancelled.store(true, Ordering::SeqCst);
                api.prevent_close();
            }
        })
        .build(tauri::generate_context!())
        .expect("error building the setup")
        .run(|app, event| {
            if let RunEvent::Exit = event {
                let setup = app.state::<Setup>();
                if setup.payload.is_some() && !setup.installed.load(Ordering::SeqCst) {
                    fetch::discard(&setup.dir());
                }
                let gone = setup.uninstalled.load(Ordering::SeqCst).then(|| setup.dir());
                system::clean_up_after_exit(&setup.web_data, gone.as_deref());
            }
        });
}
