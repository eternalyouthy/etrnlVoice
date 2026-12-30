use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, SendInput,
    VK_CONTROL, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
    HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
};
use windows::core::PCWSTR;

use crate::hotkey::wait_modifiers_released;

const CF_TEXT: u32 = 1;
const CF_BITMAP: u32 = 2;
const CF_METAFILEPICT: u32 = 3;
const CF_OEMTEXT: u32 = 7;
const CF_DIB: u32 = 8;
const CF_PALETTE: u32 = 9;
const CF_UNICODETEXT: u32 = 13;
const CF_ENHMETAFILE: u32 = 14;
const CF_DIBV5: u32 = 17;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertOutcome {
    Pasted,
    CopiedFocusChanged,
    CopiedAdminWindow,
    TypedUnicode,
    /// Dictated into typeless's own window, which already shows the transcript.
    ShownInApp,
    Empty,
}

impl InsertOutcome {
    pub fn notice(self) -> Option<&'static str> {
        match self {
            Self::CopiedFocusChanged => Some("Copied to clipboard"),
            Self::CopiedAdminWindow => Some("Copied (admin window)"),
            _ => None,
        }
    }
}

pub fn capture_foreground_target() -> (isize, String) {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return (0, String::new());
        }
        let mut buf = [0u16; 256];
        let len = GetWindowTextW(hwnd, &mut buf);
        let title = if len > 0 {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        };
        (hwnd.0 as isize, title)
    }
}

fn is_window_elevated(hwnd: HWND) -> bool {
    unsafe {
        let mut pid: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        let Ok(proc_h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut token = HANDLE::default();
        let elevated = if OpenProcessToken(proc_h, TOKEN_QUERY, &mut token).is_ok() {
            let mut info = TOKEN_ELEVATION::default();
            let mut ret_len = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                Some(&mut info as *mut _ as *mut std::ffi::c_void),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            )
            .is_ok();
            let _ = CloseHandle(token);
            ok && info.TokenIsElevated != 0
        } else {
            false
        };
        let _ = CloseHandle(proc_h);
        elevated
    }
}

struct ClipboardSession {
    hwnd: HWND,
}

impl ClipboardSession {
    /// Opens the Win32 clipboard with a valid message-only owner window.
    /// Calling `EmptyClipboard()` after `OpenClipboard(NULL)` clears the owner to NULL,
    /// which causes `SetClipboardData()` to fail on Windows.
    fn open(max_ms: u64) -> Option<Self> {
        let class_w = wide_null("STATIC");
        let hinst = unsafe { GetModuleHandleW(None) }.ok()?;
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_w.as_ptr()),
                PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinst.into()),
                None,
            )
        }
        .ok()?;

        let deadline = Instant::now() + Duration::from_millis(max_ms);
        while Instant::now() < deadline {
            if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
                return Some(Self { hwnd });
            }
            thread::sleep(Duration::from_millis(8));
        }

        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        None
    }
}

impl Drop for ClipboardSession {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

unsafe fn set_global_bytes(format: u32, bytes: &[u8]) -> bool {
    let Ok(hmem) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }) else {
        return false;
    };
    let ptr = unsafe { GlobalLock(hmem) } as *mut u8;
    if ptr.is_null() {
        let _ = unsafe { GlobalFree(Some(hmem)) };
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(hmem);
        if SetClipboardData(format, Some(HANDLE(hmem.0))).is_err() {
            let _ = GlobalFree(Some(hmem));
            return false;
        }
    }
    true
}

unsafe fn mark_excluded_from_clipboard_history() {
    let exclude_fmt = registered_format("ExcludeClipboardContentFromMonitorProcessing");
    if exclude_fmt != 0 {
        let _ = unsafe { set_global_bytes(exclude_fmt, &1u32.to_le_bytes()) };
    }

    let history_fmt = registered_format("CanIncludeInClipboardHistory");
    if history_fmt != 0 {
        let _ = unsafe { set_global_bytes(history_fmt, &0u32.to_le_bytes()) };
    }
}

/// What was on the clipboard: each format and its bytes.
type Saved = Vec<(u32, Vec<u8>)>;

/// The clipboard as it was before a dictation was put there for pasting.
struct Borrowed {
    generation: u64,
    saved: Saved,
}

static BORROWED: Mutex<Option<Borrowed>> = Mutex::new(None);

fn registered_format(name: &str) -> u32 {
    let name = wide_null(name);
    unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) }
}

/// Goes with a borrowed clipboard: once it is gone, someone has copied something else.
fn borrowed_format() -> u32 {
    registered_format("typeless-voice Borrowed")
}

unsafe fn read_format(format: u32) -> Option<Vec<u8>> {
    let h = unsafe { GetClipboardData(format) }.ok()?;
    let hglob = HGLOBAL(h.0);
    let size = unsafe { GlobalSize(hglob) };
    if size == 0 {
        return None;
    }
    let ptr = unsafe { GlobalLock(hglob) } as *const u8;
    if ptr.is_null() {
        return None;
    }
    let data = unsafe { std::slice::from_raw_parts(ptr, size).to_vec() };
    let _ = unsafe { GlobalUnlock(hglob) };
    Some(data)
}

/// Copies everything on the open clipboard that is plain memory: text, pictures, files, formatting.
unsafe fn save_clipboard() -> Saved {
    // Apps may produce a format only when asked for it, so the list is cut short if that is slow.
    let deadline = Instant::now() + Duration::from_millis(150);
    // Pointers into the app that copied, useless once its data has been replaced.
    let skipped = [registered_format("DataObject"), registered_format("Ole Private Data")];

    let mut saved: Saved = Vec::new();
    if let Some(text) = unsafe { read_format(CF_UNICODETEXT) } {
        saved.push((CF_UNICODETEXT, text));
    }
    let mut format = 0;
    while Instant::now() < deadline {
        format = unsafe { EnumClipboardFormats(format) };
        let done = |f: u32| saved.iter().any(|s| s.0 == f);
        let wanted = match format {
            0 => break,
            CF_UNICODETEXT => false,
            // Windows makes these from the Unicode text and from the other kind of picture.
            CF_TEXT | CF_OEMTEXT => !done(CF_UNICODETEXT),
            CF_DIB => !done(CF_DIBV5),
            CF_DIBV5 => !done(CF_DIB),
            // Handles of drawing objects, and formats private to one window.
            CF_BITMAP | CF_METAFILEPICT | CF_PALETTE | CF_ENHMETAFILE | 0x80..=0x3FF => false,
            f => !skipped.contains(&f),
        };
        if wanted && let Some(data) = unsafe { read_format(format) } {
            saved.push((format, data));
        }
    }
    saved
}

/// Fills the open, just emptied clipboard with what was saved. It is in the history already.
unsafe fn put_back(saved: &Saved) {
    for (format, data) in saved {
        let _ = unsafe { set_global_bytes(*format, data) };
    }
    if !saved.is_empty() {
        unsafe { mark_excluded_from_clipboard_history() };
    }
}

/// Replaces what is on the open clipboard, keeping the text out of the clipboard history.
unsafe fn write_text(text: &str) -> bool {
    let wide = wide_null(text);
    let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    unsafe {
        if EmptyClipboard().is_err() || !set_global_bytes(CF_UNICODETEXT, bytes) {
            return false;
        }
        mark_excluded_from_clipboard_history();
    }
    true
}

pub fn copy_to_clipboard_excluded(text: &str) -> bool {
    let Some(_clip) = ClipboardSession::open(120) else {
        return false;
    };
    unsafe { write_text(text) }
}

unsafe fn borrowed_generation() -> Option<u64> {
    let data = unsafe { read_format(borrowed_format()) }?;
    Some(u64::from_le_bytes(data.get(..8)?.try_into().ok()?))
}

/// Puts the text on the clipboard for one paste; give it back with `return_clipboard`.
fn borrow_clipboard(text: &str) -> Option<u64> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let _clip = ClipboardSession::open(120)?;
    let mut borrowed = BORROWED.lock().ok()?;
    unsafe {
        let saved = match borrowed.take() {
            // The last dictation is still there; what counts is what was there before it.
            Some(b) if borrowed_generation() == Some(b.generation) => b.saved,
            _ => save_clipboard(),
        };
        if !write_text(text) {
            put_back(&saved);
            return None;
        }
        let generation = NEXT.fetch_add(1, Ordering::Relaxed);
        let _ = set_global_bytes(borrowed_format(), &generation.to_le_bytes());
        *borrowed = Some(Borrowed { generation, saved });
        Some(generation)
    }
}

/// Brings back what the user had on the clipboard, unless something was copied since.
fn return_clipboard(generation: u64) {
    let Some(_clip) = ClipboardSession::open(500) else {
        return;
    };
    let Ok(mut borrowed) = BORROWED.lock() else {
        return;
    };
    let Some(b) = borrowed.take_if(|b| b.generation == generation) else {
        return;
    };
    unsafe {
        if borrowed_generation() == Some(generation) && EmptyClipboard().is_ok() {
            put_back(&b.saved);
        }
    }
}

fn send_ctrl_v() {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CONTROL,
                    wScan: 0,
                    dwFlags: Default::default(),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_V,
                    wScan: 0,
                    dwFlags: Default::default(),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_V,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CONTROL,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn send_unicode_fallback(text: &str) {
    let mut inputs = Vec::with_capacity(text.encode_utf16().count() * 2);
    for unit in text.encode_utf16() {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: Default::default(),
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: Default::default(),
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    if !inputs.is_empty() {
        unsafe {
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }
}

fn is_own_window(hwnd: HWND) -> bool {
    let mut pid: u32 = 0;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid != 0 && pid == std::process::id()
}

pub fn insert_text(target_hwnd_raw: isize, text: &str) -> (InsertOutcome, u64) {
    let t0 = Instant::now();
    if text.is_empty() {
        return (InsertOutcome::Empty, 0);
    }

    let fg = unsafe { GetForegroundWindow() };
    let fg_raw = fg.0 as isize;
    if target_hwnd_raw != 0 && fg_raw != target_hwnd_raw {
        let _ = copy_to_clipboard_excluded(text);
        return (
            InsertOutcome::CopiedFocusChanged,
            t0.elapsed().as_millis() as u64,
        );
    }

    if !fg.0.is_null() && is_own_window(fg) {
        return (InsertOutcome::ShownInApp, t0.elapsed().as_millis() as u64);
    }

    if !fg.0.is_null() && is_window_elevated(fg) {
        let _ = copy_to_clipboard_excluded(text);
        return (
            InsertOutcome::CopiedAdminWindow,
            t0.elapsed().as_millis() as u64,
        );
    }

    wait_modifiers_released(350);

    let Some(generation) = borrow_clipboard(text) else {
        send_unicode_fallback(text);
        return (
            InsertOutcome::TypedUnicode,
            t0.elapsed().as_millis() as u64,
        );
    };

    send_ctrl_v();

    // The target app reads the clipboard some time after Ctrl+V.
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(260));
        return_clipboard(generation);
    });

    (InsertOutcome::Pasted, t0.elapsed().as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> ClipboardSession {
        ClipboardSession::open(1000).expect("failed opening clipboard")
    }

    fn text_on_clipboard() -> Option<String> {
        let _clip = open();
        let bytes = unsafe { read_format(CF_UNICODETEXT) }?;
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&u| u != 0)
            .collect();
        String::from_utf16(&units).ok()
    }

    /// One test, because there is only one clipboard. It ends as the user left it.
    #[test]
    fn a_paste_only_borrows_the_clipboard() {
        let users = {
            let _clip = open();
            unsafe { save_clipboard() }
        };
        let result = std::panic::catch_unwind(|| {
            let sample = "Смотря какой fabric, смотря сколько details — Привіт!";
            assert!(copy_to_clipboard_excluded(sample));
            assert_eq!(text_on_clipboard().as_deref(), Some(sample));

            // A copied picture, with a format of its own next to it.
            let mut dib = vec![0u8; 40 + 4];
            dib[..16].copy_from_slice(&[40, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 32, 0]);
            dib[40..].copy_from_slice(&[1, 2, 3, 255]);
            let own = registered_format("typeless Test");
            {
                let _clip = open();
                unsafe {
                    EmptyClipboard().unwrap();
                    assert!(set_global_bytes(CF_DIB, &dib) && set_global_bytes(own, b"layers"));
                }
            }
            // Two dictations in a row: the first one is not what the user had.
            let first = borrow_clipboard("one").unwrap();
            let second = borrow_clipboard("two").unwrap();
            return_clipboard(first);
            assert_eq!(text_on_clipboard().as_deref(), Some("two"));
            return_clipboard(second);
            {
                let _clip = open();
                unsafe {
                    assert_eq!(read_format(CF_DIB).unwrap()[..44], dib);
                    assert_eq!(read_format(own).unwrap()[..6], *b"layers");
                    let history = registered_format("CanIncludeInClipboardHistory");
                    assert_eq!(read_format(history).unwrap()[..4], [0; 4]);
                    assert_eq!(read_format(CF_UNICODETEXT), None);
                }
            }

            // Whatever is copied right after the paste stays.
            let paste = borrow_clipboard("three").unwrap();
            assert!(copy_to_clipboard_excluded("copied by the user"));
            return_clipboard(paste);
            assert_eq!(text_on_clipboard().as_deref(), Some("copied by the user"));
        });
        {
            let _clip = open();
            unsafe {
                let _ = EmptyClipboard();
                put_back(&users);
            }
        }
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
}
