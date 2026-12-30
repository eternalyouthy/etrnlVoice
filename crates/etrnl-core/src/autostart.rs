use std::env;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::core::PCWSTR;

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE_NAME: &str = "etrnlVoice";

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn is_enabled() -> bool {
    let key_w = wide_null(RUN_KEY);
    let val_w = wide_null(VALUE_NAME);
    unsafe {
        let mut hkey = Default::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(key_w.as_ptr()), Some(0), KEY_READ, &mut hkey)
            .is_err()
        {
            return false;
        }
        let mut size: u32 = 0;
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            None,
            None,
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        ok && size > 0
    }
}

pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let key_w = wide_null(RUN_KEY);
    let val_w = wide_null(VALUE_NAME);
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
            let exe = env::current_exe().map_err(|e| format!("Failed resolving exe path: {e}"))?;
            let command = format!("\"{}\" --minimized", exe.display());
            let data = wide_null(&command);
            let bytes = std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2);
            RegSetValueExW(hkey, PCWSTR(val_w.as_ptr()), Some(0), REG_SZ, Some(bytes))
                .ok()
                .map_err(|e| format!("Failed writing startup registry value: {e}"))
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr()));
            Ok(())
        };

        let _ = RegCloseKey(hkey);
        res
    }
}
