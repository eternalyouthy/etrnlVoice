use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};

use typeless_core::TypelessEngine;
use typeless_core::insert::copy_to_clipboard_excluded;
use typeless_core::is_windows_light_theme;
use typeless_core::single_instance;
use typeless_core::state::{AppSnapshot, LanguageSetting, UserSettings};
use serde::Serialize;
use tauri::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::window::Color;
use tauri::{
    AppHandle, DeviceEventFilter, Emitter, LogicalSize, Manager, RunEvent, State, Theme, WebviewUrl,
    WebviewWindowBuilder, WindowEvent,
};

const TRAY_ID: &str = "main-tray";
const WINDOW_LABEL: &str = "main";
const DEFAULT_W: f64 = 780.0;
const DEFAULT_H: f64 = 450.0;
const MIN_W: f64 = 700.0;
const MIN_H: f64 = 420.0;
const MAX_W: f64 = 1040.0;
const MAX_H: f64 = 530.0;

/// Language, tray menu id, tray menu label.
const LANGUAGES: [(LanguageSetting, &str, &str); 7] = [
    (LanguageSetting::Auto, "lang_auto", "Auto"),
    (LanguageSetting::Ru, "lang_ru", "Russian (RU)"),
    (LanguageSetting::En, "lang_en", "English (EN)"),
    (LanguageSetting::De, "lang_de", "German (DE)"),
    (LanguageSetting::Fr, "lang_fr", "French (FR)"),
    (LanguageSetting::Es, "lang_es", "Spanish (ES)"),
    (LanguageSetting::Pl, "lang_pl", "Polish (PL · raw)"),
];

struct AppCtx {
    engine: Arc<TypelessEngine>,
    quitting: Arc<AtomicBool>,
}

#[derive(Clone, Serialize)]
struct LevelsPayload {
    bands: [f32; typeless_core::audio::LEVEL_BANDS],
    rms: f32,
}

#[tauri::command]
fn get_snapshot(ctx: State<'_, AppCtx>) -> AppSnapshot {
    ctx.engine.snapshot()
}

#[tauri::command]
fn update_settings(ctx: State<'_, AppCtx>, settings: UserSettings) -> Result<AppSnapshot, String> {
    ctx.engine.update_settings(settings)
}

#[tauri::command]
fn choose_hotkey(ctx: State<'_, AppCtx>, active: bool) {
    ctx.engine.choose_hotkey(active);
}

#[tauri::command]
fn refresh_microphones(ctx: State<'_, AppCtx>) -> AppSnapshot {
    ctx.engine.refresh_microphones()
}

#[tauri::command]
fn set_mic_test(ctx: State<'_, AppCtx>, active: bool) -> Result<AppSnapshot, String> {
    ctx.engine.set_mic_test(active)
}

#[tauri::command]
fn copy_text(text: String) -> bool {
    copy_to_clipboard_excluded(&text)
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
        .map_err(|e| format!("Failed opening {url}: {e}"))
}

fn theme_bg_color(light: bool) -> Color {
    if light {
        Color(255, 255, 255, 255)
    } else {
        Color(10, 10, 10, 255)
    }
}

fn open_or_focus_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(WINDOW_LABEL) {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        return;
    }

    let builder = WebviewWindowBuilder::new(app, WINDOW_LABEL, WebviewUrl::App("index.html".into()))
        .title("typeless")
        .decorations(false)
        .resizable(true)
        .maximizable(false)
        .inner_size(DEFAULT_W, DEFAULT_H)
        .min_inner_size(MIN_W, MIN_H)
        .max_inner_size(MAX_W, MAX_H)
        .background_color(theme_bg_color(is_windows_light_theme()))
        .center()
        .visible(true);

    if let Ok(win) = builder.build() {
        let _ = win.set_size(LogicalSize::new(DEFAULT_W, DEFAULT_H));
        let _ = win.set_focus();

        // Destroy the WebView window on close so background RAM drops to 0 MB,
        // and sync the native background color when Windows switches theme live.
        let win_clone = win.clone();
        let engine = Arc::clone(&app.state::<AppCtx>().engine);
        win.on_window_event(move |event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let _ = engine.set_mic_test(false);
                engine.choose_hotkey(false);
                let _ = win_clone.destroy();
            }
            WindowEvent::ThemeChanged(theme) => {
                let is_light = matches!(theme, Theme::Light);
                let _ = win_clone.set_background_color(Some(theme_bg_color(is_light)));
            }
            _ => {}
        });
    }
}

fn tray_tooltip(hotkey_keys: &[String]) -> String {
    format!("typeless — {} to dictate", hotkey_keys.join(" + "))
}

fn build_tray(
    app: &AppHandle,
    engine: &Arc<TypelessEngine>,
    quitting: &Arc<AtomicBool>,
) -> tauri::Result<(
    CheckMenuItem<tauri::Wry>,
    Vec<CheckMenuItem<tauri::Wry>>,
)> {
    let snap = engine.snapshot();
    let open_item = MenuItem::with_id(app, "open", "Open typeless", true, None::<&str>)?;
    let cleanup_item = CheckMenuItem::with_id(
        app,
        "cleanup",
        "Speech Cleanup",
        true,
        snap.settings.cleanup_enabled,
        None::<&str>,
    )?;

    let lang_items = LANGUAGES
        .iter()
        .map(|&(lang, id, label)| {
            let checked = snap.settings.language == lang;
            CheckMenuItem::with_id(app, id, label, true, checked, None::<&str>)
        })
        .collect::<tauri::Result<Vec<_>>>()?;
    let lang_refs: Vec<&dyn IsMenuItem<tauri::Wry>> =
        lang_items.iter().map(|i| i as &dyn IsMenuItem<tauri::Wry>).collect();
    let lang_menu = Submenu::with_items(app, "Language", true, &lang_refs)?;

    let quit_item = MenuItem::with_id(app, "quit", "Quit typeless", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(
        app,
        &[&open_item, &sep1, &cleanup_item, &lang_menu, &sep2, &quit_item],
    )?;

    let icon = app
        .default_window_icon()
        .cloned()
        .expect("default icon missing");

    let eng_menu = Arc::clone(engine);
    let quit_flag = Arc::clone(quitting);

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip(tray_tooltip(&snap.hotkey_keys))
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "open" => open_or_focus_window(app),
            "cleanup" => {
                let enabled = eng_menu.snapshot().settings.cleanup_enabled;
                eng_menu.set_cleanup_enabled(!enabled);
            }
            "quit" => {
                quit_flag.store(true, Ordering::SeqCst);
                eng_menu.shutdown();
                app.exit(0);
            }
            id => {
                if let Some((lang, ..)) = LANGUAGES.iter().find(|l| l.1 == id) {
                    eng_menu.set_language(*lang);
                }
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                open_or_focus_window(tray.app_handle());
            }
        })
        .build(app)?;

    Ok((cleanup_item, lang_items))
}

pub fn run() {
    let start_minimized = std::env::args().any(|a| a == "--minimized");
    // Two copies would both answer the hotkey and paste everything twice.
    let Some(instance) = single_instance::take_over() else {
        eprintln!("Another copy of typeless is running and does not quit");
        std::process::exit(1);
    };
    let engine = match TypelessEngine::start() {
        Ok(e) => e,
        Err(err) => {
            eprintln!("Failed starting typeless engine: {err}");
            std::process::exit(1);
        }
    };
    let quitting = Arc::new(AtomicBool::new(false));
    let ctx = AppCtx {
        engine: Arc::clone(&engine),
        quitting: Arc::clone(&quitting),
    };

    let app = tauri::Builder::default()
        // tao subscribes to raw keyboard input while its window is focused, and Windows then
        // stops calling this process's WH_KEYBOARD_LL hook: Ctrl+Space died in our own window.
        .device_event_filter(DeviceEventFilter::Always)
        .manage(ctx)
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            update_settings,
            refresh_microphones,
            set_mic_test,
            copy_text,
            open_link,
            choose_hotkey
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            let (cleanup_item, lang_items) =
                build_tray(&handle, &engine, &quitting)?;

            let (app_quit, eng_quit, quit_flag) =
                (handle.clone(), Arc::clone(&engine), Arc::clone(&quitting));
            instance.on_replaced(move || {
                quit_flag.store(true, Ordering::SeqCst);
                eng_quit.shutdown();
                app_quit.exit(0);
            });

            let h_snap = handle.clone();
            let shown_hotkey = Mutex::new(engine.snapshot().hotkey_keys);
            engine.set_snapshot_listener(Arc::new(move |snap| {
                let _ = cleanup_item.set_checked(snap.settings.cleanup_enabled);
                for (item, (lang, ..)) in lang_items.iter().zip(LANGUAGES) {
                    let _ = item.set_checked(snap.settings.language == lang);
                }
                let new_hotkey = shown_hotkey.lock().is_ok_and(|mut shown| {
                    let changed = *shown != snap.hotkey_keys;
                    shown.clone_from(&snap.hotkey_keys);
                    changed
                });
                // Without the lock: this waits for the main thread, which may run this listener too.
                if new_hotkey && let Some(tray) = h_snap.tray_by_id(TRAY_ID) {
                    let _ = tray.set_tooltip(Some(tray_tooltip(&snap.hotkey_keys)));
                }
                if h_snap.get_webview_window(WINDOW_LABEL).is_some() {
                    let _ = h_snap.emit("engine-snapshot", &snap);
                }
            }));

            let h_lvl = handle.clone();
            engine.set_levels_listener(Some(Arc::new(move |bands, rms| {
                if h_lvl.get_webview_window(WINDOW_LABEL).is_some() {
                    let _ = h_lvl.emit("mic-levels", &LevelsPayload { bands, rms });
                }
            })));

            if !start_minimized {
                open_or_focus_window(&handle);
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error building typeless");

    app.run(|app_handle, event| {
        if let RunEvent::ExitRequested { api, .. } = event {
            let ctx = app_handle.state::<AppCtx>();
            if !ctx.quitting.load(Ordering::SeqCst) {
                // Keep running in the tray with zero WebView2 memory.
                api.prevent_exit();
            }
        }
    });
}
