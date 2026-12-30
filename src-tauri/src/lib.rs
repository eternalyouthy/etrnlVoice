use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use etrnl_core::EtrnlEngine;
use etrnl_core::insert::copy_to_clipboard_excluded;
use etrnl_core::state::{AppSnapshot, LanguageSetting, UserSettings};
use serde::Serialize;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder,
    WindowEvent,
};

const WINDOW_LABEL: &str = "main";
const DEFAULT_W: f64 = 780.0;
const DEFAULT_H: f64 = 410.0;
const MIN_W: f64 = 700.0;
const MIN_H: f64 = 370.0;
const MAX_W: f64 = 1180.0;
const MAX_H: f64 = 490.0;

struct AppCtx {
    engine: Arc<EtrnlEngine>,
    quitting: Arc<AtomicBool>,
}

#[derive(Clone, Serialize)]
struct LevelsPayload {
    bands: [f32; etrnl_core::audio::LEVEL_BANDS],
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

fn open_or_focus_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(WINDOW_LABEL) {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        return;
    }

    let builder = WebviewWindowBuilder::new(app, WINDOW_LABEL, WebviewUrl::App("index.html".into()))
        .title("etrnlVoice")
        .decorations(false)
        .resizable(true)
        .inner_size(DEFAULT_W, DEFAULT_H)
        .min_inner_size(MIN_W, MIN_H)
        .max_inner_size(MAX_W, MAX_H)
        .center()
        .visible(true);

    if let Ok(win) = builder.build() {
        let _ = win.set_size(LogicalSize::new(DEFAULT_W, DEFAULT_H));
        let _ = win.set_focus();

        // Destroy the WebView window on close so background RAM drops to 0 MB.
        let win_clone = win.clone();
        let engine = Arc::clone(&app.state::<AppCtx>().engine);
        win.on_window_event(move |event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = engine.set_mic_test(false);
                let _ = win_clone.destroy();
            }
        });
    }
}

fn build_tray(
    app: &AppHandle,
    engine: &Arc<EtrnlEngine>,
    quitting: &Arc<AtomicBool>,
) -> tauri::Result<(
    CheckMenuItem<tauri::Wry>,
    CheckMenuItem<tauri::Wry>,
    CheckMenuItem<tauri::Wry>,
    CheckMenuItem<tauri::Wry>,
    CheckMenuItem<tauri::Wry>,
)> {
    let snap = engine.snapshot();
    let open_item = MenuItem::with_id(app, "open", "Open etrnlVoice", true, None::<&str>)?;
    let cleanup_item = CheckMenuItem::with_id(
        app,
        "cleanup",
        "Speech Cleanup",
        true,
        snap.settings.cleanup_enabled,
        None::<&str>,
    )?;

    let lang_auto = CheckMenuItem::with_id(
        app,
        "lang_auto",
        "Auto",
        true,
        snap.settings.language == LanguageSetting::Auto,
        None::<&str>,
    )?;
    let lang_ru = CheckMenuItem::with_id(
        app,
        "lang_ru",
        "Russian (RU)",
        true,
        snap.settings.language == LanguageSetting::Ru,
        None::<&str>,
    )?;
    let lang_en = CheckMenuItem::with_id(
        app,
        "lang_en",
        "English (EN)",
        true,
        snap.settings.language == LanguageSetting::En,
        None::<&str>,
    )?;
    let lang_uk = CheckMenuItem::with_id(
        app,
        "lang_uk",
        "Ukrainian (UK · raw)",
        true,
        snap.settings.language == LanguageSetting::Uk,
        None::<&str>,
    )?;
    let lang_menu = Submenu::with_items(
        app,
        "Language",
        true,
        &[&lang_auto, &lang_ru, &lang_en, &lang_uk],
    )?;

    let quit_item = MenuItem::with_id(app, "quit", "Quit etrnlVoice", true, None::<&str>)?;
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

    TrayIconBuilder::with_id("main-tray")
        .icon(icon)
        .tooltip("etrnlVoice — Ctrl + Space to dictate")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "open" => open_or_focus_window(app),
            "cleanup" => {
                let enabled = eng_menu.snapshot().settings.cleanup_enabled;
                eng_menu.set_cleanup_enabled(!enabled);
            }
            "lang_auto" => eng_menu.set_language(LanguageSetting::Auto),
            "lang_ru" => eng_menu.set_language(LanguageSetting::Ru),
            "lang_en" => eng_menu.set_language(LanguageSetting::En),
            "lang_uk" => eng_menu.set_language(LanguageSetting::Uk),
            "quit" => {
                quit_flag.store(true, Ordering::SeqCst);
                eng_menu.shutdown();
                app.exit(0);
            }
            _ => {}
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

    Ok((cleanup_item, lang_auto, lang_ru, lang_en, lang_uk))
}

pub fn run() {
    let start_minimized = std::env::args().any(|a| a == "--minimized");
    let engine = match EtrnlEngine::start() {
        Ok(e) => e,
        Err(err) => {
            eprintln!("Failed starting etrnlVoice engine: {err}");
            std::process::exit(1);
        }
    };
    let quitting = Arc::new(AtomicBool::new(false));
    let ctx = AppCtx {
        engine: Arc::clone(&engine),
        quitting: Arc::clone(&quitting),
    };

    let app = tauri::Builder::default()
        .manage(ctx)
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            update_settings,
            refresh_microphones,
            set_mic_test,
            copy_text
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            let (cleanup_item, lang_auto, lang_ru, lang_en, lang_uk) =
                build_tray(&handle, &engine, &quitting)?;

            let h_snap = handle.clone();
            engine.set_snapshot_listener(Arc::new(move |snap| {
                let _ = cleanup_item.set_checked(snap.settings.cleanup_enabled);
                let _ = lang_auto.set_checked(snap.settings.language == LanguageSetting::Auto);
                let _ = lang_ru.set_checked(snap.settings.language == LanguageSetting::Ru);
                let _ = lang_en.set_checked(snap.settings.language == LanguageSetting::En);
                let _ = lang_uk.set_checked(snap.settings.language == LanguageSetting::Uk);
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
        .expect("error building etrnlVoice");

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
