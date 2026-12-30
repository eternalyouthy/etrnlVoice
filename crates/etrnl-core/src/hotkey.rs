use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_ESCAPE, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RMENU,
    VK_RSHIFT, VK_RWIN, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG,
    PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::state::HotkeyMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyEvent {
    Start,
    Stop,
    Cancel,
}

struct HookShared {
    tx: Sender<HotkeyEvent>,
    mode: AtomicU8,
    recording_active: AtomicBool,
    ctrl_left: AtomicBool,
    ctrl_right: AtomicBool,
    space_swallowed: AtomicBool,
    space_held_for_chord: AtomicBool,
    combo_active: AtomicBool,
}

impl HookShared {
    fn current_mode(&self) -> HotkeyMode {
        if self.mode.load(Ordering::Relaxed) == 1 {
            HotkeyMode::Toggle
        } else {
            HotkeyMode::Hold
        }
    }

    fn ctrl_down(&self) -> bool {
        self.ctrl_left.load(Ordering::Relaxed) || self.ctrl_right.load(Ordering::Relaxed)
    }
}

static HOOK_STATE: OnceLock<Mutex<Option<Arc<HookShared>>>> = OnceLock::new();

fn global_slot() -> &'static Mutex<Option<Arc<HookShared>>> {
    HOOK_STATE.get_or_init(|| Mutex::new(None))
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 {
        return unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) };
    }

    let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    // Ignore synthetic events from SendInput so our own Ctrl+V never loops back.
    if (kb.flags.0 & LLKHF_INJECTED.0) != 0 {
        return unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) };
    }

    let msg = wparam.0 as u32;
    let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
    let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
    let vk = kb.vkCode as u16;

    let shared = {
        let guard = match global_slot().try_lock() {
            Ok(g) => g,
            Err(_) => return unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) },
        };
        match guard.as_ref() {
            Some(s) => Arc::clone(s),
            None => return unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) },
        }
    };

    if vk == VK_LCONTROL.0 {
        if is_down {
            shared.ctrl_left.store(true, Ordering::Relaxed);
        } else if is_up {
            shared.ctrl_left.store(false, Ordering::Relaxed);
            if shared.current_mode() == HotkeyMode::Hold
                && shared.combo_active.load(Ordering::Relaxed)
                && !shared.ctrl_down()
            {
                shared.combo_active.store(false, Ordering::Relaxed);
                let _ = shared.tx.try_send(HotkeyEvent::Stop);
            }
        }
        return unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) };
    }

    if vk == VK_RCONTROL.0 {
        if is_down {
            shared.ctrl_right.store(true, Ordering::Relaxed);
        } else if is_up {
            shared.ctrl_right.store(false, Ordering::Relaxed);
            if shared.current_mode() == HotkeyMode::Hold
                && shared.combo_active.load(Ordering::Relaxed)
                && !shared.ctrl_down()
            {
                shared.combo_active.store(false, Ordering::Relaxed);
                let _ = shared.tx.try_send(HotkeyEvent::Stop);
            }
        }
        return unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) };
    }

    if vk == VK_SPACE.0 {
        if is_down {
            // Suppress auto-repeat while the chord is swallowed.
            if shared.space_swallowed.load(Ordering::Relaxed) {
                return LRESULT(1);
            }
            if shared.ctrl_down() {
                shared.space_swallowed.store(true, Ordering::Relaxed);
                match shared.current_mode() {
                    HotkeyMode::Hold => {
                        if !shared.combo_active.swap(true, Ordering::Relaxed) {
                            shared.space_held_for_chord.store(true, Ordering::Relaxed);
                            let _ = shared.tx.try_send(HotkeyEvent::Start);
                        }
                    }
                    HotkeyMode::Toggle => {
                        if shared.recording_active.load(Ordering::Relaxed) {
                            let _ = shared.tx.try_send(HotkeyEvent::Stop);
                        } else {
                            let _ = shared.tx.try_send(HotkeyEvent::Start);
                        }
                    }
                }
                return LRESULT(1);
            }
        } else if is_up {
            if shared.space_swallowed.swap(false, Ordering::Relaxed) {
                if shared.current_mode() == HotkeyMode::Hold
                    && shared.space_held_for_chord.swap(false, Ordering::Relaxed)
                    && shared.combo_active.swap(false, Ordering::Relaxed)
                {
                    let _ = shared.tx.try_send(HotkeyEvent::Stop);
                }
                return LRESULT(1);
            }
        }
        return unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) };
    }

    if vk == VK_ESCAPE.0 && is_down && shared.recording_active.load(Ordering::Relaxed) {
        shared.combo_active.store(false, Ordering::Relaxed);
        shared.space_held_for_chord.store(false, Ordering::Relaxed);
        let _ = shared.tx.try_send(HotkeyEvent::Cancel);
        return LRESULT(1);
    }

    unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) }
}

pub struct HotkeyListener {
    shared: Arc<HookShared>,
    thread_id: Arc<AtomicU32>,
    handle: Option<JoinHandle<()>>,
}

impl HotkeyListener {
    pub fn start(tx: Sender<HotkeyEvent>, initial_mode: HotkeyMode) -> Result<Self, String> {
        let shared = Arc::new(HookShared {
            tx,
            mode: AtomicU8::new(if initial_mode == HotkeyMode::Toggle { 1 } else { 0 }),
            recording_active: AtomicBool::new(false),
            ctrl_left: AtomicBool::new(false),
            ctrl_right: AtomicBool::new(false),
            space_swallowed: AtomicBool::new(false),
            space_held_for_chord: AtomicBool::new(false),
            combo_active: AtomicBool::new(false),
        });

        *global_slot()
            .lock()
            .map_err(|_| "Hotkey state mutex poisoned".to_string())? = Some(Arc::clone(&shared));

        let thread_id = Arc::new(AtomicU32::new(0));
        let tid_clone = Arc::clone(&thread_id);
        let (ready_tx, ready_rx) = crossbeam_channel::bounded::<Result<(), String>>(1);

        let handle = thread::Builder::new()
            .name("etrnl-hotkey".into())
            .spawn(move || unsafe {
                tid_clone.store(GetCurrentThreadId(), Ordering::Release);
                let hmod = GetModuleHandleW(None).ok().map(Into::into);
                let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), hmod, 0) {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("SetWindowsHookExW failed: {e}")));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                let _ = UnhookWindowsHookEx(hook);
            })
            .map_err(|e| format!("Failed spawning hotkey thread: {e}"))?;

        ready_rx
            .recv()
            .map_err(|_| "Hotkey thread exited before initialization".to_string())??;

        Ok(Self {
            shared,
            thread_id,
            handle: Some(handle),
        })
    }

    pub fn set_mode(&self, mode: HotkeyMode) {
        self.shared.mode.store(
            if mode == HotkeyMode::Toggle { 1 } else { 0 },
            Ordering::Relaxed,
        );
        self.shared.combo_active.store(false, Ordering::Relaxed);
        self.shared
            .space_held_for_chord
            .store(false, Ordering::Relaxed);
    }

    pub fn set_recording_active(&self, active: bool) {
        self.shared.recording_active.store(active, Ordering::Relaxed);
        if !active {
            self.shared.combo_active.store(false, Ordering::Relaxed);
            self.shared
                .space_held_for_chord
                .store(false, Ordering::Relaxed);
        }
    }
}

impl Drop for HotkeyListener {
    fn drop(&mut self) {
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        if let Ok(mut g) = global_slot().lock() {
            *g = None;
        }
    }
}

pub fn wait_modifiers_released(max_ms: u64) {
    const KEYS: [u16; 8] = [
        VK_LCONTROL.0,
        VK_RCONTROL.0,
        VK_LMENU.0,
        VK_RMENU.0,
        VK_LSHIFT.0,
        VK_RSHIFT.0,
        VK_LWIN.0,
        VK_RWIN.0,
    ];
    let deadline = Instant::now() + Duration::from_millis(max_ms);
    while Instant::now() < deadline {
        let any_down = KEYS
            .iter()
            .any(|&vk| unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 });
        if !any_down {
            return;
        }
        thread::sleep(Duration::from_millis(8));
    }
}
