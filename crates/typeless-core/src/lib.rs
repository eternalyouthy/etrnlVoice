pub mod asr;
pub mod audio;
pub mod autostart;
mod backdrop;
pub mod cleanup;
pub mod config;
pub mod english_terms;
pub mod hotkey;
pub mod insert;
pub mod overlay;
pub mod single_instance;
pub mod state;
pub mod supervisor;
mod visual;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crossbeam_channel::unbounded;

use crate::asr::AsrWorker;
use crate::audio::{ActiveCapture, LEVEL_BANDS, SharedLevels, list_input_devices};
use crate::cleanup::CleanupClient;
use crate::config::RuntimeConfig;
use crate::hotkey::{Hotkey, HotkeyEvent, HotkeyListener, catch_up};
use crate::insert::{capture_foreground_target, insert_text};
use crate::overlay::{Accent, OverlayController, OverlayMode};
use crate::state::{
    AppSnapshot, AppState, CleanupCompute, CleanupServerStatus, DictationRecord, HotkeyChoice, HotkeyMode,
    LanguageSetting, OverlayPosition, UserSettings,
};
use crate::supervisor::LlamaSupervisor;

pub type SnapshotListener = Arc<dyn Fn(AppSnapshot) + Send + Sync>;
pub type LevelsListener = Arc<dyn Fn([f32; LEVEL_BANDS], f32) + Send + Sync>;

/// Returns `true` when Windows Apps theme is set to Light (`AppsUseLightTheme == 1`).
/// Falls back to `false` (dark) if the registry key cannot be read.
pub fn is_windows_light_theme() -> bool {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::core::PCWSTR;

    let key_w: Vec<u16> = OsStr::new("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let val_w: Vec<u16> = OsStr::new("AppsUseLightTheme")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let mut hkey = Default::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key_w.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let mut data: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let mut val_type = REG_VALUE_TYPE::default();
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut val_type),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        ok && data == 1
    }
}

struct MutableState {
    state: AppState,
    asr_ready: bool,
    cleanup_status: CleanupServerStatus,
    mic_test_active: bool,
    notice: Option<String>,
    settings: UserSettings,
    hotkey_choice: Option<Hotkey>,
    microphones: Vec<String>,
    default_microphone: Option<String>,
    last_dictation: Option<DictationRecord>,
}

pub struct TypelessEngine {
    cfg: RuntimeConfig,
    mutable: Arc<Mutex<MutableState>>,
    levels: SharedLevels,
    hotkey: Arc<Mutex<Option<HotkeyListener>>>,
    overlay: Arc<OverlayController>,
    asr: Arc<Mutex<Option<AsrWorker>>>,
    supervisor: Arc<LlamaSupervisor>,
    cleanup: Arc<CleanupClient>,
    capture: Arc<Mutex<Option<ActiveCapture>>>,
    mic_test_capture: Arc<Mutex<Option<ActiveCapture>>>,
    target_window: Arc<Mutex<(isize, String)>>,
    snapshot_cb: Arc<Mutex<Option<SnapshotListener>>>,
    levels_cb: Arc<Mutex<Option<LevelsListener>>>,
    /// Tells the running level pump, if any, to stop. Each pump has its own flag.
    level_pump: Mutex<Option<Arc<AtomicBool>>>,
    /// Held while settings are read, changed and saved, so that no change gets lost.
    changing_settings: Mutex<()>,
    models_found: bool,
    llama_found: bool,
}

impl TypelessEngine {
    pub fn start() -> Result<Arc<Self>, String> {
        let cfg = RuntimeConfig::load();
        let settings = cfg.load_user_settings();
        let (mics, default_mic) = list_input_devices();
        let models_found = cfg.models_present();
        let llama_found = cfg.llama_present();
        let levels = SharedLevels::new();
        let overlay = Arc::new(OverlayController::start(
            levels.clone(),
            settings.overlay_position,
        )?);
        overlay.set_accent(Accent::from(&settings));
        overlay.set_style(settings.overlay_style);

        let snapshot_cb: Arc<Mutex<Option<SnapshotListener>>> = Arc::new(Mutex::new(None));
        let levels_cb: Arc<Mutex<Option<LevelsListener>>> = Arc::new(Mutex::new(None));

        let mutable = Arc::new(Mutex::new(MutableState {
            state: AppState::Idle,
            asr_ready: false,
            cleanup_status: if settings.cleanup_enabled {
                CleanupServerStatus::Starting
            } else {
                CleanupServerStatus::Disabled
            },
            mic_test_active: false,
            notice: if models_found {
                None
            } else {
                Some("Models not found. Run scripts/download-models.ps1".to_string())
            },
            settings: settings.clone(),
            hotkey_choice: None,
            microphones: mics,
            default_microphone: default_mic,
            last_dictation: None,
        }));

        let mutable_status = Arc::clone(&mutable);
        let mutable_sup = Arc::clone(&mutable);
        let snap_cb_sup = Arc::clone(&snapshot_cb);
        let cfg_clone = cfg.clone();
        let supervisor = Arc::new(LlamaSupervisor::new(
            &cfg,
            move |status| {
                if let Ok(mut g) = mutable_status.lock() {
                    g.cleanup_status = status;
                }
            },
            move || emit_snapshot(&mutable_sup, &snap_cb_sup, &cfg_clone, models_found, llama_found),
        ));

        let engine = Arc::new(Self {
            cfg: cfg.clone(),
            mutable,
            levels,
            hotkey: Arc::new(Mutex::new(None)),
            overlay,
            asr: Arc::new(Mutex::new(None)),
            supervisor,
            cleanup: Arc::new(CleanupClient::new(cfg.cleanup_timeout_ms)),
            capture: Arc::new(Mutex::new(None)),
            mic_test_capture: Arc::new(Mutex::new(None)),
            target_window: Arc::new(Mutex::new((0, String::new()))),
            snapshot_cb,
            levels_cb,
            level_pump: Mutex::new(None),
            changing_settings: Mutex::new(()),
            models_found,
            llama_found,
        });

        // Load TinyASR asynchronously so the app/tray appears instantaneously.
        if models_found {
            let eng = Arc::clone(&engine);
            let worker = AsrWorker::spawn(
                &cfg.asr_model_path,
                &cfg.vad_model_path,
                &cfg.lid_model_path,
                cfg.asr_threads,
                cfg.custom_words.clone(),
                move |res| {
                    if let Ok(mut g) = eng.mutable.lock() {
                        match res {
                            Ok(()) => g.asr_ready = true,
                            Err(err) => {
                                g.asr_ready = false;
                                g.notice = Some(err);
                            }
                        }
                    }
                    eng.notify_snapshot();
                },
            );
            if let Ok(mut a) = engine.asr.lock() {
                *a = Some(worker);
            }
        }

        // Only launch llama-server when cleanup is enabled (0 MB RAM/VRAM when disabled).
        if settings.cleanup_enabled {
            engine
                .supervisor
                .apply(true, settings.cleanup_compute);
        }

        // Global keyboard hook thread.
        let (hk_tx, hk_rx) = unbounded::<HotkeyEvent>();
        let listener = HotkeyListener::start(hk_tx, settings.hotkey_mode, settings.hotkey)?;
        if let Ok(mut hk) = engine.hotkey.lock() {
            *hk = Some(listener);
        }

        let eng_ev = Arc::clone(&engine);
        thread::Builder::new()
            .name("typeless-events".into())
            .spawn(move || {
                while let Ok(ev) = hk_rx.recv() {
                    eng_ev.handle_event(ev);
                    if ev == HotkeyEvent::Stop {
                        // Finishing takes a while, and the hotkey may have been pressed meanwhile.
                        let mode = eng_ev.snapshot().settings.hotkey_mode;
                        for ev in catch_up(hk_rx.try_iter(), mode) {
                            eng_ev.handle_event(ev);
                        }
                    }
                }
            })
            .map_err(|e| format!("Failed spawning event loop thread: {e}"))?;

        Ok(engine)
    }

    fn handle_event(&self, ev: HotkeyEvent) {
        match ev {
            HotkeyEvent::Start => self.handle_start(),
            HotkeyEvent::Stop => self.handle_stop(),
            HotkeyEvent::Cancel => self.handle_cancel(),
            HotkeyEvent::Choosing(keys) => self.show_hotkey_choice(Some(keys)),
            HotkeyEvent::Chosen(keys) => {
                self.show_hotkey_choice(Some(keys));
                if let Err(e) = self.change_settings(|s| s.hotkey = keys) {
                    eprintln!("Failed saving hotkey: {e}");
                }
                self.show_hotkey_choice(None);
            }
            HotkeyEvent::ChoiceCancelled => self.show_hotkey_choice(None),
        }
    }

    pub fn set_snapshot_listener(&self, cb: SnapshotListener) {
        if let Ok(mut g) = self.snapshot_cb.lock() {
            *g = Some(cb);
        }
    }

    pub fn set_levels_listener(&self, cb: Option<LevelsListener>) {
        if let Ok(mut g) = self.levels_cb.lock() {
            *g = cb;
        }
    }

    pub fn snapshot(&self) -> AppSnapshot {
        build_snapshot(
            &self.mutable,
            &self.cfg,
            self.models_found,
            self.llama_found,
        )
    }

    fn notify_snapshot(&self) {
        emit_snapshot(
            &self.mutable,
            &self.snapshot_cb,
            &self.cfg,
            self.models_found,
            self.llama_found,
        );
    }

    fn show_hotkey_choice(&self, keys: Option<Hotkey>) {
        if let Ok(mut g) = self.mutable.lock() {
            g.hotkey_choice = keys;
        }
        self.notify_snapshot();
    }

    /// While active, the keys the user presses become the new hotkey instead of being typed.
    pub fn choose_hotkey(&self, active: bool) {
        let busy = self.mutable.lock().map(|g| g.state != AppState::Idle).unwrap_or(true);
        let active = active && !busy;
        if let Ok(hk) = self.hotkey.lock() {
            if let Some(ref l) = *hk {
                l.set_choosing(active);
            }
        }
        self.show_hotkey_choice(active.then_some(Hotkey { mods: 0, key: 0 }));
    }

    fn set_state(&self, state: AppState) {
        if let Ok(mut g) = self.mutable.lock() {
            g.state = state;
        }
        if let Ok(hk) = self.hotkey.lock() {
            if let Some(ref l) = *hk {
                l.set_recording_active(state == AppState::Recording);
            }
        }
        self.notify_snapshot();
    }

    fn start_level_pump(&self) {
        let stop = Arc::new(AtomicBool::new(false));
        self.replace_level_pump(Some(Arc::clone(&stop)));
        let levels = self.levels.clone();
        let cb_slot = Arc::clone(&self.levels_cb);
        let _ = thread::Builder::new()
            .name("typeless-levels".into())
            .spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    if let Ok(g) = cb_slot.lock() {
                        if let Some(ref cb) = *g {
                            cb(levels.snapshot(), levels.rms());
                        } else {
                            break;
                        }
                    }
                    thread::sleep(Duration::from_millis(33));
                }
            });
    }

    fn stop_level_pump(&self) {
        self.replace_level_pump(None);
    }

    fn replace_level_pump(&self, next: Option<Arc<AtomicBool>>) {
        if let Ok(mut pump) = self.level_pump.lock() {
            if let Some(stop) = std::mem::replace(&mut *pump, next) {
                stop.store(true, Ordering::Release);
            }
        }
    }

    pub fn refresh_microphones(&self) -> AppSnapshot {
        let (mics, default_mic) = list_input_devices();
        if let Ok(mut g) = self.mutable.lock() {
            g.microphones = mics;
            g.default_microphone = default_mic;
        }
        self.notify_snapshot();
        self.snapshot()
    }

    pub fn set_mic_test(&self, active: bool) -> Result<AppSnapshot, String> {
        if !active {
            if let Ok(mut g) = self.mic_test_capture.lock() {
                if let Some(cap) = g.take() {
                    cap.stop();
                }
            }
            if let Ok(mut g) = self.mutable.lock() {
                g.mic_test_active = false;
            }
            self.stop_level_pump();
            self.notify_snapshot();
            return Ok(self.snapshot());
        }

        let (busy, preferred_mic) = {
            let g = self.mutable.lock().map_err(|_| "State poisoned")?;
            (g.state != AppState::Idle || g.mic_test_active, g.settings.microphone.clone())
        };
        if busy {
            return Ok(self.snapshot());
        }

        let cap = match ActiveCapture::start(preferred_mic.as_deref(), self.levels.clone(), |_| {}) {
            Ok(cap) => cap,
            Err(e) => {
                self.set_notice(Some(e));
                self.notify_snapshot();
                return Ok(self.snapshot());
            }
        };
        if let Ok(mut g) = self.mic_test_capture.lock() {
            *g = Some(cap);
        }
        if let Ok(mut g) = self.mutable.lock() {
            g.mic_test_active = true;
        }
        self.set_notice(None);
        self.start_level_pump();
        self.notify_snapshot();
        Ok(self.snapshot())
    }

    /// Shows a problem in the window. Until recognition works, only what keeps it from working
    /// is shown there.
    fn set_notice(&self, notice: Option<String>) {
        if let Ok(mut g) = self.mutable.lock() {
            if g.asr_ready {
                g.notice = notice;
            }
        }
    }

    pub fn update_settings(&self, next: UserSettings) -> Result<AppSnapshot, String> {
        self.change_settings(|s| *s = next)
    }

    fn change_settings(&self, change: impl FnOnce(&mut UserSettings)) -> Result<AppSnapshot, String> {
        let changing = self.changing_settings.lock().map_err(|_| "Settings lock poisoned")?;
        let prev = self
            .mutable
            .lock()
            .map_err(|_| "State poisoned")?
            .settings
            .clone();
        let mut next = prev.clone();
        change(&mut next);

        if next.launch_on_startup != prev.launch_on_startup {
            autostart::set_enabled(next.launch_on_startup)?;
            next.launch_on_startup = autostart::is_enabled();
        }

        // Off is easy to forget after dictating in a language that did not need it. Polish is one:
        // cleanup does not support it, so the server would only take up memory.
        if next.language != prev.language && next.language != LanguageSetting::Pl {
            next.cleanup_enabled = true;
        }

        if !next.hotkey.is_valid() {
            next.hotkey = prev.hotkey;
        }
        if (next.hotkey_mode, next.hotkey) != (prev.hotkey_mode, prev.hotkey) {
            if let Ok(hk) = self.hotkey.lock() {
                if let Some(ref l) = *hk {
                    l.configure(next.hotkey_mode, next.hotkey);
                }
            }
        }

        if next.overlay_position != prev.overlay_position {
            self.overlay.set_position(next.overlay_position);
        }
        next.accent_hue %= 360;
        next.accent_hue2 %= 360;
        self.overlay.set_accent(Accent::from(&next));
        self.overlay.set_style(next.overlay_style);

        let restart_llama = next.cleanup_enabled != prev.cleanup_enabled
            || next.cleanup_compute != prev.cleanup_compute;

        self.cfg.save_user_settings(&next)?;
        let mut testing_mic = false;
        if let Ok(mut g) = self.mutable.lock() {
            g.settings = next.clone();
            testing_mic = g.mic_test_active;
        }
        // Listeners may wait for the main thread, which may be waiting to change a setting.
        drop(changing);

        if restart_llama {
            self.supervisor
                .apply(next.cleanup_enabled, next.cleanup_compute);
        }
        if testing_mic && next.microphone != prev.microphone {
            self.set_mic_test(false)?;
            self.set_mic_test(true)?;
        }

        self.notify_snapshot();
        Ok(self.snapshot())
    }

    pub fn set_language(&self, lang: LanguageSetting) {
        let _ = self.change_settings(|s| s.language = lang);
    }

    pub fn set_cleanup_enabled(&self, enabled: bool) {
        let _ = self.change_settings(|s| s.cleanup_enabled = enabled);
    }

    pub fn set_cleanup_compute(&self, compute: CleanupCompute) {
        let _ = self.change_settings(|s| s.cleanup_compute = compute);
    }

    pub fn set_hotkey_mode(&self, mode: HotkeyMode) {
        let _ = self.change_settings(|s| s.hotkey_mode = mode);
    }

    pub fn set_overlay_position(&self, pos: OverlayPosition) {
        let _ = self.change_settings(|s| s.overlay_position = pos);
    }

    fn handle_start(&self) {
        let (state, asr_ready, failed, settings) = match self.mutable.lock() {
            Ok(g) => (g.state, g.asr_ready, g.notice.is_some(), g.settings.clone()),
            Err(_) => return,
        };
        if state != AppState::Idle {
            return;
        }
        if !asr_ready {

            let text = if failed { "Speech model error" } else { "Model loading..." };
            self.overlay.set_mode(OverlayMode::Notice(text.to_string()));
            return;
        }

        // Stop mic test if it was running so recording gets exclusive access.
        if let Ok(mut mt) = self.mic_test_capture.lock() {
            if let Some(cap) = mt.take() {
                cap.stop();
            }
        }
        if let Ok(mut g) = self.mutable.lock() {
            g.mic_test_active = false;
            g.notice = None;
        }

        let (hwnd, title) = capture_foreground_target();
        if let Ok(mut tw) = self.target_window.lock() {
            *tw = (hwnd, title.clone());
        }
        self.overlay.set_target_hwnd(hwnd);

        // Start streaming ASR session before opening the mic stream.
        if let Ok(a) = self.asr.lock() {
            if let Some(ref worker) = *a {
                worker.start_session(settings.language, title);
            }
        }

        let asr_clone = Arc::clone(&self.asr);
        let cap_res = ActiveCapture::start(
            settings.microphone.as_deref(),
            self.levels.clone(),
            move |chunk| {
                if let Ok(a) = asr_clone.lock() {
                    if let Some(ref worker) = *a {
                        worker.push_chunk(chunk);
                    }
                }
            },
        );

        match cap_res {
            Ok(cap) => {
                if let Ok(mut g) = self.capture.lock() {
                    *g = Some(cap);
                }
                self.overlay.set_mode(OverlayMode::Recording);
                self.start_level_pump();
                self.set_state(AppState::Recording);
            }
            Err(_) => {
                if let Ok(a) = self.asr.lock() {
                    if let Some(ref worker) = *a {
                        worker.cancel();
                    }
                }
                self.set_notice(Some("No microphone available".to_string()));
                self.overlay
                    .set_mode(OverlayMode::Notice("No microphone".to_string()));
                self.notify_snapshot();
            }
        }
    }

    fn handle_cancel(&self) {
        let was_recording = self
            .mutable
            .lock()
            .map(|g| g.state == AppState::Recording)
            .unwrap_or(false);
        if !was_recording {
            return;
        }

        if let Ok(mut g) = self.capture.lock() {
            if let Some(cap) = g.take() {
                cap.stop();
            }
        }
        if let Ok(a) = self.asr.lock() {
            if let Some(ref worker) = *a {
                worker.cancel();
            }
        }
        self.stop_level_pump();
        self.overlay
            .set_mode(OverlayMode::Notice("Cancelled".to_string()));
        self.set_state(AppState::Idle);
    }

    fn handle_stop(&self) {
        let settings = match self.mutable.lock() {
            Ok(g) => {
                if g.state != AppState::Recording {
                    return;
                }
                g.settings.clone()
            }
            Err(_) => return,
        };

        let disconnected = if let Ok(mut g) = self.capture.lock() {
            if let Some(cap) = g.take() {
                let disc = cap.was_disconnected();
                cap.stop();
                disc
            } else {
                false
            }
        } else {
            false
        };
        self.stop_level_pump();

        self.set_state(AppState::Recognizing);
        self.overlay.set_mode(OverlayMode::Processing);

        let reply_rx = {
            let guard = match self.asr.lock() {
                Ok(g) => g,
                Err(_) => {
                    self.overlay.set_mode(OverlayMode::Hidden);
                    self.set_state(AppState::Idle);
                    return;
                }
            };
            match guard.as_ref() {
                Some(worker) => worker.finish(),
                None => {
                    self.overlay.set_mode(OverlayMode::Hidden);
                    self.set_state(AppState::Idle);
                    return;
                }
            }
        };

        let asr_res = match reply_rx.recv() {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                if let Ok(mut g) = self.mutable.lock() {
                    g.notice = Some(e);
                }
                self.overlay
                    .set_mode(OverlayMode::Notice("Recognition error".to_string()));
                self.set_state(AppState::Idle);
                return;
            }
            Err(_) => {
                self.overlay.set_mode(OverlayMode::Hidden);
                self.set_state(AppState::Idle);
                return;
            }
        };

        if asr_res.text.trim().is_empty() {
            if disconnected {
                self.overlay
                    .set_mode(OverlayMode::Notice("No microphone".to_string()));
            } else {
                self.overlay.set_mode(OverlayMode::Hidden);
            }
            self.set_state(AppState::Idle);
            return;
        }

        // Restore high-confidence English terms inside RU/UK speech before and after LLM cleanup.
        let pre_restored = english_terms::restore_english(&asr_res.text, &asr_res.language);

        // Cleanup step (skipped if disabled, Ukrainian or Polish).
        let (final_text, cleaned_text, cleanup_applied, cleanup_note, cleanup_ms) =
            if settings.cleanup_enabled {
                self.set_state(AppState::Cleaning);
                let ep = self.supervisor.endpoint();
                let outcome = self
                    .cleanup
                    .clean(&pre_restored, &asr_res.language, ep.as_ref());
                if ep.is_some() && !outcome.applied {
                    self.supervisor.check_health_and_maybe_restart();
                }
                let post_restored =
                    english_terms::restore_english(&outcome.text, &asr_res.language);
                (
                    post_restored.clone(),
                    post_restored,
                    outcome.applied,
                    outcome.note,
                    outcome.elapsed_ms,
                )
            } else {
                (pre_restored.clone(), pre_restored, false, None, 0)
            };

        // Insert into the original foreground window.
        self.set_state(AppState::Inserting);
        let target_hwnd = self.target_window.lock().map(|g| g.0).unwrap_or(0);
        let (outcome, insert_ms) = insert_text(target_hwnd, &final_text);
        let insert_note = outcome.notice().map(str::to_string);

        if let Some(msg) = outcome.notice() {
            self.overlay
                .set_mode(OverlayMode::Notice(msg.to_string()));
        } else if matches!(
            outcome,
            crate::insert::InsertOutcome::Pasted | crate::insert::InsertOutcome::TypedUnicode
        ) {
            self.overlay.set_mode(OverlayMode::Done);
        } else {
            self.overlay.set_mode(OverlayMode::Hidden);
        }

        let record = DictationRecord {
            raw: asr_res.text,
            cleaned: cleaned_text,
            final_text,
            language: asr_res.language,
            cleanup_applied,
            cleanup_note,
            insert_note,
            audio_ms: asr_res.audio_ms,
            lid_ms: asr_res.lid_ms,
            asr_ms: asr_res.asr_ms,
            cleanup_ms,
            insert_ms,
        };

        if let Ok(mut g) = self.mutable.lock() {
            g.last_dictation = Some(record);
            g.notice = None;
        }
        self.set_state(AppState::Idle);
    }

    pub fn shutdown(&self) {
        self.overlay.set_mode(OverlayMode::Hidden);
        self.stop_level_pump();
        if let Ok(mut g) = self.capture.lock() {
            if let Some(cap) = g.take() {
                cap.stop();
            }
        }
        if let Ok(mut g) = self.mic_test_capture.lock() {
            if let Some(cap) = g.take() {
                cap.stop();
            }
        }
        if let Ok(mut hk) = self.hotkey.lock() {
            let _ = hk.take();
        }
        if let Ok(mut a) = self.asr.lock() {
            let _ = a.take();
        }
        self.supervisor.shutdown();
    }
}

fn build_snapshot(
    mutable: &Arc<Mutex<MutableState>>,
    cfg: &RuntimeConfig,
    models_found: bool,
    llama_found: bool,
) -> AppSnapshot {
    let g = mutable.lock().expect("state mutex poisoned");
    AppSnapshot {
        state: g.state,
        asr_ready: g.asr_ready,
        cleanup_status: g.cleanup_status,
        mic_test_active: g.mic_test_active,
        notice: g.notice.clone(),
        settings: g.settings.clone(),
        hotkey_keys: g.settings.hotkey.labels(),
        hotkey_choice: g.hotkey_choice.map(|h| HotkeyChoice {
            keys: h.labels(),
            refused: h.key != 0 && !h.is_valid(),
        }),
        microphones: g.microphones.clone(),
        default_microphone: g.default_microphone.clone(),
        last_dictation: g.last_dictation.clone(),
        asr_threads: cfg.asr_threads,
        models_found,
        llama_found,
    }
}

fn emit_snapshot(
    mutable: &Arc<Mutex<MutableState>>,
    cb_slot: &Arc<Mutex<Option<SnapshotListener>>>,
    cfg: &RuntimeConfig,
    models_found: bool,
    llama_found: bool,
) {
    let snap = build_snapshot(mutable, cfg, models_found, llama_found);
    // Not called under the lock: updating the tray waits for the main thread, which may be about
    // to emit a snapshot itself.
    let cb = cb_slot.lock().ok().and_then(|g| g.clone());
    if let Some(cb) = cb {
        cb(snap);
    }
}
