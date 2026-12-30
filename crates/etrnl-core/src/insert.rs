use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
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

const CF_UNICODETEXT: u32 = 13;
static CLIPBOARD_GEN: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertOutcome {
    Pasted,
    CopiedFocusChanged,
    CopiedAdminWindow,
    TypedUnicode,
    /// Dictated into etrnlVoice's own window, which already shows the transcript.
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
    let exclude_name = wide_null("ExcludeClipboardContentFromMonitorProcessing");
    let exclude_fmt = unsafe { RegisterClipboardFormatW(PCWSTR(exclude_name.as_ptr())) };
    if exclude_fmt != 0 {
        let _ = unsafe { set_global_bytes(exclude_fmt, &1u32.to_le_bytes()) };
    }

    let history_name = wide_null("CanIncludeInClipboardHistory");
    let history_fmt = unsafe { RegisterClipboardFormatW(PCWSTR(history_name.as_ptr())) };
    if history_fmt != 0 {
        let _ = unsafe { set_global_bytes(history_fmt, &0u32.to_le_bytes()) };
    }
}

unsafe fn read_current_unicode_clipboard() -> Option<Vec<u8>> {
    let h = unsafe { GetClipboardData(CF_UNICODETEXT) }.ok()?;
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

pub fn copy_to_clipboard_excluded(text: &str) -> bool {
    let Some(_clip) = ClipboardSession::open(120) else {
        return false;
    };
    let wide = wide_null(text);
    let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    unsafe {
        if EmptyClipboard().is_err() {
            return false;
        }
        let set_ok = set_global_bytes(CF_UNICODETEXT, bytes);
        if set_ok {
            mark_excluded_from_clipboard_history();
        }
        set_ok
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

    let generation = CLIPBOARD_GEN.fetch_add(1, Ordering::SeqCst) + 1;

    let (previous_unicode, wrote) = {
        let Some(_clip) = ClipboardSession::open(120) else {
            send_unicode_fallback(text);
            return (
                InsertOutcome::TypedUnicode,
                t0.elapsed().as_millis() as u64,
            );
        };

        let previous_unicode = unsafe { read_current_unicode_clipboard() };
        let wide = wide_null(text);
        let bytes =
            unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
        let wrote = unsafe {
            if EmptyClipboard().is_err() {
                false
            } else {
                let ok = set_global_bytes(CF_UNICODETEXT, bytes);
                if ok {
                    mark_excluded_from_clipboard_history();
                }
                ok
            }
        };
        (previous_unicode, wrote)
    };

    if !wrote {
        send_unicode_fallback(text);
        return (
            InsertOutcome::TypedUnicode,
            t0.elapsed().as_millis() as u64,
        );
    }

    send_ctrl_v();

    // Restore the user's previous clipboard after the target app reads Ctrl+V,
    // guarded by a generation counter so rapid back-to-back dictations never collide.
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(260));
        if CLIPBOARD_GEN.load(Ordering::SeqCst) != generation {
            return;
        }
        let Some(_clip) = ClipboardSession::open(100) else {
            return;
        };
        if CLIPBOARD_GEN.load(Ordering::SeqCst) != generation {
            return;
        }
        unsafe {
            if EmptyClipboard().is_ok() {
                if let Some(prev) = previous_unicode {
                    let _ = set_global_bytes(CF_UNICODETEXT, &prev);
                }
            }
        }
    });

    (InsertOutcome::Pasted, t0.elapsed().as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_roundtrip_preserves_unicode() {
        let sample = "Смотря какой fabric, смотря сколько details — Привіт!";

        let saved = {
            let Some(_clip) = ClipboardSession::open(250) else {
                panic!("failed opening clipboard for backup");
            };
            unsafe { read_current_unicode_clipboard() }
        };

        assert!(
            copy_to_clipboard_excluded(sample),
            "copy_to_clipboard_excluded must succeed with HWND_MESSAGE owner"
        );

        let read_back = {
            let Some(_clip) = ClipboardSession::open(250) else {
                panic!("failed opening clipboard for verification");
            };
            let bytes = unsafe { read_current_unicode_clipboard() }
                .expect("CF_UNICODETEXT missing after write");
            let u16s: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&u| u != 0)
                .collect();
            String::from_utf16(&u16s).expect("valid UTF-16")
        };

        // Restore original clipboard before asserting so tests leave it clean.
        if let Some(_clip) = ClipboardSession::open(250) {
            unsafe {
                if EmptyClipboard().is_ok() {
                    if let Some(prev) = saved {
                        let _ = set_global_bytes(CF_UNICODETEXT, &prev);
                    }
                }
            }
        }

        assert_eq!(read_back, sample);
    }
}
