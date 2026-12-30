use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_ESCAPE, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RMENU,
    VK_RSHIFT, VK_RWIN, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG,
    PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::state::HotkeyMode;

const CTRL: u8 = 1;
const ALT: u8 = 2;
const SHIFT: u8 = 4;
const WIN: u8 = 8;

const MODIFIERS: [(u16, u8); 8] = [
    (VK_LCONTROL.0, CTRL),
    (VK_RCONTROL.0, CTRL),
    (VK_LMENU.0, ALT),
    (VK_RMENU.0, ALT),
    (VK_LSHIFT.0, SHIFT),
    (VK_RSHIFT.0, SHIFT),
    (VK_LWIN.0, WIN),
    (VK_RWIN.0, WIN),
];

fn modifier_bit(vk: u16) -> Option<u8> {
    MODIFIERS.iter().find(|m| m.0 == vk).map(|m| m.1)
}

/// Modifiers plus one key. While one is being chosen, `key` is 0 until it is pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hotkey {
    pub mods: u8,
    /// Windows virtual-key code: the same key in every keyboard layout.
    pub key: u16,
}

impl Default for Hotkey {
    fn default() -> Self {
        Self { mods: CTRL, key: VK_SPACE.0 }
    }
}

impl Hotkey {
    /// A plain letter would make typing impossible, so only F-keys and the like work alone.
    pub fn is_valid(self) -> bool {
        let alone = matches!(self.key, 0x70..=0x87 | 0x13 | 0x91 | 0x5D);
        let locks_windows = self.mods & WIN != 0 && self.key == b'L' as u16;
        self.key != 0
            && self.key != VK_ESCAPE.0
            && modifier_bit(self.key).is_none()
            && !locks_windows
            && (alone || self.mods & (CTRL | ALT | WIN) != 0)
    }

    pub fn labels(self) -> Vec<String> {
        let mut out: Vec<String> = [(CTRL, "Ctrl"), (ALT, "Alt"), (SHIFT, "Shift"), (WIN, "Win")]
            .iter()
            .filter(|m| self.mods & m.0 != 0)
            .map(|m| m.1.to_string())
            .collect();
        if self.key != 0 {
            out.push(key_name(self.key));
        }
        out
    }
}

fn key_name(vk: u16) -> String {
    let name = match vk {
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0D => "Enter",
        0x13 => "Pause",
        0x14 => "Caps Lock",
        0x20 => "Space",
        0x21 => "Page Up",
        0x22 => "Page Down",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "←",
        0x26 => "↑",
        0x27 => "→",
        0x28 => "↓",
        0x2C => "Print Screen",
        0x2D => "Insert",
        0x2E => "Delete",
        0x5D => "Menu",
        0x6A => "Num *",
        0x6B => "Num +",
        0x6D => "Num -",
        0x6E => "Num .",
        0x6F => "Num /",
        0x90 => "Num Lock",
        0x91 => "Scroll Lock",
        0xBA => ";",
        0xBB => "=",
        0xBC => ",",
        0xBD => "-",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "`",
        0xDB => "[",
        0xDC => "\\",
        0xDD => "]",
        0xDE => "'",
        0xE2 => "<",
        0x30..=0x39 | 0x41..=0x5A => return (vk as u8 as char).to_string(),
        0x60..=0x69 => return format!("Num {}", vk - 0x60),
        0x70..=0x87 => return format!("F{}", vk - 0x6F),
        _ => return format!("Key {vk}"),
    };
    name.to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyEvent {
    Start,
    Stop,
    Cancel,
    /// Keys held so far while a new hotkey is being chosen.
    Choosing(Hotkey),
    Chosen(Hotkey),
    ChoiceCancelled,
}

/// What the hook does with one key event.
#[derive(Debug, Default, PartialEq, Eq)]
struct Verdict {
    swallow: bool,
    event: Option<HotkeyEvent>,
    /// The other apps saw Alt or Win but not the key: without another key in between, its
    /// release would open a menu or Start.
    mask_modifier: bool,
}

struct KeyLogic {
    hotkey: Hotkey,
    mode: HotkeyMode,
    recording: bool,
    combo_active: bool,
    /// Keys whose press was hidden from other apps; their repeats and release are hidden too.
    swallowed: Vec<u16>,
    /// Set while a new hotkey is being chosen: when it gives up, and the modifiers held.
    choosing: Option<(Instant, Vec<u16>)>,
}

/// The whole keyboard is swallowed while choosing, so it must never last if the window hangs.
const CHOOSE_TIMEOUT: Duration = Duration::from_secs(15);

impl KeyLogic {
    /// `mods` are the modifiers physically held, not counting `vk` itself.
    fn on_key(&mut self, vk: u16, down: bool, mods: u8, now: Instant) -> Verdict {
        let pass = Verdict::default();
        let hide = |event| Verdict { swallow: true, event, mask_modifier: false };

        if self.choosing.as_ref().is_some_and(|c| now > c.0) {
            self.choosing = None;
            return Verdict { event: Some(HotkeyEvent::ChoiceCancelled), ..pass };
        }
        if let Some((_, held)) = &mut self.choosing {
            let held_mods = |held: &[u16]| held.iter().filter_map(|&k| modifier_bit(k)).fold(0, |a, b| a | b);
            if !down {
                let Some(i) = self.swallowed.iter().position(|&k| k == vk) else { return pass };
                self.swallowed.swap_remove(i);
                let was_modifier = held.contains(&vk);
                held.retain(|&k| k != vk);
                let left = Hotkey { mods: held_mods(held), key: 0 };
                return hide(was_modifier.then_some(HotkeyEvent::Choosing(left)));
            }
            if self.swallowed.contains(&vk) {
                return hide(None);
            }
            self.swallowed.push(vk);
            if vk == VK_ESCAPE.0 {
                self.choosing = None;
                return hide(Some(HotkeyEvent::ChoiceCancelled));
            }
            if modifier_bit(vk).is_some() {
                held.push(vk);
                return hide(Some(HotkeyEvent::Choosing(Hotkey { mods: held_mods(held), key: 0 })));
            }
            let picked = Hotkey { mods: held_mods(held), key: vk };
            if !picked.is_valid() {
                return hide(Some(HotkeyEvent::Choosing(picked)));
            }
            self.choosing = None;
            return hide(Some(HotkeyEvent::Chosen(picked)));
        }

        if !down {
            let was_swallowed = self.swallowed.iter().position(|&k| k == vk);
            if let Some(i) = was_swallowed {
                self.swallowed.swap_remove(i);
            }
            let released = vk == self.hotkey.key
                || modifier_bit(vk).is_some_and(|bit| self.hotkey.mods & bit & !mods != 0);
            let stop = released && self.mode == HotkeyMode::Hold && self.combo_active;
            if stop {
                self.combo_active = false;
            }
            return Verdict {
                swallow: was_swallowed.is_some(),
                event: stop.then_some(HotkeyEvent::Stop),
                mask_modifier: false,
            };
        }

        if self.swallowed.contains(&vk) {
            return hide(None);
        }
        if vk == VK_ESCAPE.0 && self.recording {
            self.combo_active = false;
            self.swallowed.push(vk);
            return hide(Some(HotkeyEvent::Cancel));
        }
        if vk != self.hotkey.key || mods != self.hotkey.mods {
            return pass;
        }
        self.swallowed.push(vk);
        let event = match self.mode {
            HotkeyMode::Hold if self.combo_active => None,
            HotkeyMode::Hold => {
                self.combo_active = true;
                Some(HotkeyEvent::Start)
            }
            HotkeyMode::Toggle if self.recording => Some(HotkeyEvent::Stop),
            HotkeyMode::Toggle => Some(HotkeyEvent::Start),
        };
        Verdict { swallow: true, event, mask_modifier: mods & (ALT | WIN) != 0 }
    }
}

struct HookShared {
    tx: Sender<HotkeyEvent>,
    logic: Mutex<KeyLogic>,
}

static HOOK_STATE: OnceLock<Mutex<Option<Arc<HookShared>>>> = OnceLock::new();

fn global_slot() -> &'static Mutex<Option<Arc<HookShared>>> {
    HOOK_STATE.get_or_init(|| Mutex::new(None))
}

fn is_down(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

/// A press of an unassigned key.
fn send_mask_key() {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0xE8), dwFlags: flags, ..Default::default() },
        },
    };
    let inputs = [key(Default::default()), key(KEYEVENTF_KEYUP)];
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
}

/// Returns whether other apps must not see this event.
fn handle_key(vk: u16, down: bool) -> bool {
    let Some(shared) = global_slot().try_lock().ok().and_then(|g| g.clone()) else {
        return false;
    };
    let mods = MODIFIERS
        .iter()
        .filter(|m| m.0 != vk && is_down(m.0))
        .fold(0, |acc, m| acc | m.1);
    let Ok(verdict) = shared.logic.lock().map(|mut l| l.on_key(vk, down, mods, Instant::now()))
    else {
        return false;
    };
    if verdict.mask_modifier {
        send_mask_key();
    }
    if let Some(event) = verdict.event {
        let _ = shared.tx.try_send(event);
    }
    verdict.swallow
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let up = matches!(wparam.0 as u32, WM_KEYUP | WM_SYSKEYUP);
        // Synthetic events from SendInput are skipped so our own Ctrl+V never loops back.
        let injected = (kb.flags.0 & LLKHF_INJECTED.0) != 0;
        if (down || up) && !injected && handle_key(kb.vkCode as u16, down) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) }
}

pub struct HotkeyListener {
    shared: Arc<HookShared>,
    thread_id: Arc<AtomicU32>,
    handle: Option<JoinHandle<()>>,
}

impl HotkeyListener {
    pub fn start(
        tx: Sender<HotkeyEvent>,
        mode: HotkeyMode,
        hotkey: Hotkey,
    ) -> Result<Self, String> {
        let shared = Arc::new(HookShared {
            tx,
            logic: Mutex::new(KeyLogic {
                hotkey,
                mode,
                recording: false,
                combo_active: false,
                swallowed: Vec::new(),
                choosing: None,
            }),
        });

        *global_slot()
            .lock()
            .map_err(|_| "Hotkey state mutex poisoned".to_string())? = Some(Arc::clone(&shared));

        let thread_id = Arc::new(AtomicU32::new(0));
        let tid_clone = Arc::clone(&thread_id);
        let (ready_tx, ready_rx) = crossbeam_channel::bounded::<Result<(), String>>(1);

        let handle = thread::Builder::new()
            .name("typeless-hotkey".into())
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

    fn with_logic(&self, change: impl FnOnce(&mut KeyLogic)) {
        if let Ok(mut logic) = self.shared.logic.lock() {
            change(&mut logic);
        }
    }

    pub fn configure(&self, mode: HotkeyMode, hotkey: Hotkey) {
        self.with_logic(|l| {
            l.mode = mode;
            l.hotkey = hotkey;
            l.combo_active = false;
        });
    }

    pub fn set_choosing(&self, active: bool) {
        self.with_logic(|l| {
            l.choosing = active.then(|| (Instant::now() + CHOOSE_TIMEOUT, Vec::new()));
        });
    }

    pub fn set_recording_active(&self, active: bool) {
        // `combo_active` stays: the keys may be held for the next dictation already, and their
        // release has to be reported.
        self.with_logic(|l| l.recording = active);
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

/// What is left to do with the events that came while a dictation was being finished: a recording
/// starts only if the keys are still held (Hold) or were pressed an odd number of times (Toggle).
pub fn catch_up(events: impl Iterator<Item = HotkeyEvent>, mode: HotkeyMode) -> Vec<HotkeyEvent> {
    let mut left = Vec::new();
    let mut wanted = false;
    for event in events {
        match event {
            HotkeyEvent::Start => wanted = mode == HotkeyMode::Hold || !wanted,
            HotkeyEvent::Stop | HotkeyEvent::Cancel => wanted = false,
            other => left.push(other),
        }
    }
    left.extend(wanted.then_some(HotkeyEvent::Start));
    left
}

pub fn wait_modifiers_released(max_ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(max_ms);
    while Instant::now() < deadline && MODIFIERS.iter().any(|m| is_down(m.0)) {
        thread::sleep(Duration::from_millis(8));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LCTRL: u16 = VK_LCONTROL.0;
    const SPACE: u16 = VK_SPACE.0;
    const A: u16 = b'A' as u16;

    /// Presses keys the way Windows reports them, tracking what stays held.
    struct Keyboard {
        logic: KeyLogic,
        held: Vec<u16>,
    }

    impl Keyboard {
        fn new(mode: HotkeyMode, hotkey: Hotkey) -> Self {
            let logic = KeyLogic {
                hotkey,
                mode,
                recording: false,
                combo_active: false,
                swallowed: Vec::new(),
                choosing: None,
            };
            Self { logic, held: Vec::new() }
        }

        fn key(&mut self, vk: u16, down: bool) -> Verdict {
            self.held.retain(|&k| k != vk);
            let mods = self.held.iter().filter_map(|&k| modifier_bit(k)).fold(0, |a, b| a | b);
            let verdict = self.logic.on_key(vk, down, mods, Instant::now());
            if down && !verdict.swallow {
                self.held.push(vk);
            }
            verdict
        }

        fn events(&mut self, keys: &[(u16, bool)]) -> Vec<HotkeyEvent> {
            keys.iter().filter_map(|&(vk, down)| self.key(vk, down).event).collect()
        }

        fn choose(&mut self) {
            self.logic.choosing = Some((Instant::now() + CHOOSE_TIMEOUT, Vec::new()));
        }
    }

    #[test]
    fn hold_records_from_press_to_the_first_release() {
        use HotkeyEvent::{Start, Stop};
        for first_up in [SPACE, LCTRL] {
            let last_up = if first_up == SPACE { LCTRL } else { SPACE };
            let mut kb = Keyboard::new(HotkeyMode::Hold, Hotkey::default());
            // The second Space press is auto-repeat.
            let keys = [(LCTRL, true), (SPACE, true), (SPACE, true), (first_up, false), (last_up, false)];
            assert_eq!(kb.events(&keys), [Start, Stop]);
            assert!(kb.logic.swallowed.is_empty());
        }
    }

    #[test]
    fn other_keys_reach_other_apps() {
        let mut kb = Keyboard::new(HotkeyMode::Hold, Hotkey::default());
        assert!(!kb.key(SPACE, true).swallow && !kb.key(SPACE, false).swallow);
        assert!(!kb.key(LCTRL, true).swallow && !kb.key(A, true).swallow);
        // Ctrl+Shift+Space is a different shortcut.
        assert!(!kb.key(VK_LSHIFT.0, true).swallow);
        assert_eq!(kb.key(SPACE, true), Verdict::default());
    }

    #[test]
    fn toggle_starts_and_stops_and_alt_does_not_open_menus() {
        let hotkey = Hotkey { mods: ALT, key: A };
        let mut kb = Keyboard::new(HotkeyMode::Toggle, hotkey);
        kb.key(VK_LMENU.0, true);
        let v = kb.key(A, true);
        assert_eq!(v, Verdict { swallow: true, event: Some(HotkeyEvent::Start), mask_modifier: true });
        assert_eq!(kb.key(A, false).event, None);
        kb.logic.recording = true;
        assert_eq!(kb.key(A, true).event, Some(HotkeyEvent::Stop));
    }

    #[test]
    fn choosing_shows_keys_as_they_are_pressed_and_hides_them_from_other_apps() {
        use HotkeyEvent::{Choosing, Chosen};
        let mut kb = Keyboard::new(HotkeyMode::Hold, Hotkey::default());
        kb.choose();
        let ctrl = Hotkey { mods: CTRL, key: 0 };
        let ctrl_a = Hotkey { mods: CTRL, key: A };
        for (vk, down, event) in [
            (A, true, Some(Choosing(Hotkey { mods: 0, key: A }))), // refused: needs a modifier
            (A, false, None),
            (LCTRL, true, Some(Choosing(ctrl))),
            (LCTRL, true, None),
            (A, true, Some(Chosen(ctrl_a))),
            (A, false, None),
            (LCTRL, false, None),
        ] {
            assert_eq!(kb.key(vk, down), Verdict { swallow: true, event, mask_modifier: false });
        }
        assert_eq!(ctrl_a.labels(), ["Ctrl", "A"]);

        // The new hotkey works right away and nothing stays stuck.
        kb.logic.hotkey = ctrl_a;
        assert_eq!(kb.events(&[(LCTRL, true), (A, true), (A, false)]), [HotkeyEvent::Start, HotkeyEvent::Stop]);
    }

    #[test]
    fn choosing_ends_with_esc_or_by_itself() {
        let mut kb = Keyboard::new(HotkeyMode::Hold, Hotkey::default());
        kb.choose();
        assert_eq!(kb.key(VK_ESCAPE.0, true).event, Some(HotkeyEvent::ChoiceCancelled));
        assert!(kb.key(VK_ESCAPE.0, false).swallow && !kb.key(A, true).swallow);
        kb.choose();
        let late = Instant::now() + CHOOSE_TIMEOUT + Duration::from_secs(1);
        let gave_up = Verdict { event: Some(HotkeyEvent::ChoiceCancelled), ..Verdict::default() };
        assert_eq!(kb.logic.on_key(A, true, 0, late), gave_up);
        assert_eq!(kb.logic.on_key(A, false, 0, late), Verdict::default());
    }

    #[test]
    fn keys_pressed_while_a_dictation_is_finished_start_nothing_by_themselves() {
        use HotkeyEvent::{ChoiceCancelled, Start, Stop};
        let left = |events: &[HotkeyEvent], mode| catch_up(events.iter().copied(), mode);
        assert_eq!(left(&[Start, Stop], HotkeyMode::Hold), []);
        assert_eq!(left(&[Start, Stop, Start], HotkeyMode::Hold), [Start]);
        assert_eq!(left(&[Start, Start], HotkeyMode::Toggle), []);
        assert_eq!(left(&[Start, ChoiceCancelled], HotkeyMode::Toggle), [ChoiceCancelled, Start]);
    }

    #[test]
    fn hotkeys_that_would_break_typing_are_refused() {
        let ok = |mods, key| Hotkey { mods, key }.is_valid();
        assert!(ok(CTRL, SPACE) && ok(CTRL | ALT, A) && ok(WIN, A) && ok(0, 0x78));
        assert!(!ok(0, A) && !ok(SHIFT, A) && !ok(CTRL, 0) && !ok(CTRL, VK_ESCAPE.0));
        assert!(!ok(WIN, b'L' as u16) && !ok(CTRL, VK_LSHIFT.0));
    }
}
