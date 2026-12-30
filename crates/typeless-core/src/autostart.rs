use std::env;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_WRITE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegDeleteValueW, RegGetValueW,
    RegOpenKeyExW, RegSetValueExW,
};
use windows::core::PCWSTR;

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE_NAME: &str = "typeless-voice";

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn start_command() -> Result<String, String> {
    let exe = env::current_exe().map_err(|e| format!("Failed resolving exe path: {e}"))?;
    Ok(format!("\"{}\" --minimized", exe.display()))
}

/// Whether Windows starts this very exe; an entry left by a copy that has moved does not count.
pub fn is_enabled() -> bool {
    let key_w = wide_null(RUN_KEY);
    let val_w = wide_null(VALUE_NAME);
    let mut buf = [0u16; 1024];
    let mut size = std::mem::size_of_val(&buf) as u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key_w.as_ptr()),
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if read.is_err() {
        return false;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let saved = String::from_utf16_lossy(&buf[..len]);
    start_command().is_ok_and(|now| now.to_lowercase() == saved.to_lowercase())
}

pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let key_w = wide_null(RUN_KEY);
    let val_w = wide_null(VALUE_NAME);
    let data = wide_null(&start_command()?);
    unsafe {
        let mut hkey = Default::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key_w.as_ptr()),
            Some(0),
            KEY_WRITE,
            &mut hkey,
        )
        .is_err()
        {
            return Err("Failed to open HKCU Run registry key".into());
        }

        let res = if enabled {
            let bytes = std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2);
            RegSetValueExW(hkey, PCWSTR(val_w.as_ptr()), Some(0), REG_SZ, Some(bytes))
                .ok()
                .map_err(|e| format!("Failed writing startup registry value: {e}"))
        } else {
            match RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr())) {
                ERROR_FILE_NOT_FOUND => Ok(()),
                other => other.ok().map_err(|e| format!("Failed removing startup registry value: {e}")),
            }
        };

        let _ = RegCloseKey(hkey);
        res
    }
}
