//! What the setup changes in Windows besides the program files.

use std::io;
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, GetDiskFreeSpaceExW, GetLogicalDrives,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    IPersistFile,
};
use windows::Win32::System::Threading::{
    EVENT_MODIFY_STATE, OpenEventW, OpenMutexW, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE, SetEvent,
    WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink,
};
use windows::core::{GUID, HSTRING, Interface};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_WRITE};

pub const APP_NAME: &str = "typeless";
/// Names files, folders and registry entries. Another dictation program is called Typeless,
/// and sharing its folder or exe name would damage it.
pub const APP_ID: &str = "typeless-voice";
pub const APP_EXE: &str = "typeless-voice.exe";
pub const UNINSTALL_EXE: &str = "uninstall.exe";
/// What the program was called before, with the exe names of that time.
const OLD_NAMES: [(&str, &str); 2] = [("sayType", "saytype.exe"), ("etrnlVoice", "etrnl-voice.exe")];
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\typeless-voice";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn hidden(program: &str) -> Command {
    let mut command = Command::new(program);
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

pub fn stop_app() {
    stop(APP_ID, APP_EXE);
}

/// Copies under the earlier names would paste everything a second time.
pub fn stop_old_apps() {
    for (name, exe) in OLD_NAMES {
        stop(name, exe);
    }
}

/// Asks a running copy to quit, as a second copy of it would (see single_instance.rs).
fn stop(name: &str, exe: &str) {
    let object = |kind: &str| HSTRING::from(format!("Local\\{name}-{kind}-{exe}"));
    unsafe {
        let Ok(running) = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &object("running")) else {
            return;
        };
        if let Ok(quit) = OpenEventW(EVENT_MODIFY_STATE, false, &object("quit")) {
            let _ = SetEvent(quit);
            let _ = CloseHandle(quit);
        }
        if WaitForSingleObject(running, 5000) == WAIT_TIMEOUT {
            let _ = hidden("taskkill").args(["/f", "/im", exe]).status();
        } else {
            let _ = ReleaseMutex(running);
        }
        let _ = CloseHandle(running);
    }
}

pub fn installed_dir() -> Option<PathBuf> {
    let key = RegKey::predef(HKEY_CURRENT_USER).open_subkey(UNINSTALL_KEY).ok()?;
    let dir = PathBuf::from(key.get_value::<String, _>("InstallLocation").ok()?);
    dir.join(APP_EXE).is_file().then_some(dir)
}

pub fn starts_with_windows() -> bool {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(RUN_KEY)
        .is_ok_and(|key| key.get_value::<String, _>(APP_ID).is_ok())
}

/// The value must stay identical to `start_command` in typeless-core's autostart.rs:
/// the program shows any other value as "off".
pub fn set_startup(dir: &Path, on: bool) -> io::Result<()> {
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey_with_flags(RUN_KEY, KEY_WRITE)?;
    // Both running would paste everything twice.
    for (name, _) in OLD_NAMES {
        let _ = key.delete_value(name);
    }
    if on {
        key.set_value(APP_ID, &format!("\"{}\" --minimized", dir.join(APP_EXE).display()))
    } else {
        let _ = key.delete_value(APP_ID);
        Ok(())
    }
}

/// The entry in Windows' list of installed apps.
pub fn register(dir: &Path, version: &str, size: u64) -> io::Result<()> {
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(UNINSTALL_KEY)?;
    key.set_value("DisplayName", &APP_NAME)?;
    key.set_value("DisplayVersion", &version)?;
    key.set_value("Publisher", &APP_NAME)?;
    key.set_value("DisplayIcon", &dir.join(APP_EXE).display().to_string())?;
    key.set_value("InstallLocation", &dir.display().to_string())?;
    key.set_value("UninstallString", &format!("\"{}\"", dir.join(UNINSTALL_EXE).display()))?;
    key.set_value("EstimatedSize", &((size / 1024) as u32))?;
    key.set_value("NoModify", &1u32)?;
    key.set_value("NoRepair", &1u32)
}

pub fn unregister() {
    let root = RegKey::predef(HKEY_CURRENT_USER);
    let _ = root.delete_subkey(UNINSTALL_KEY);
    if let Ok(key) = root.open_subkey_with_flags(RUN_KEY, KEY_WRITE) {
        let _ = key.delete_value(APP_ID);
    }
}

fn shortcuts() -> Vec<PathBuf> {
    [FOLDERID_Programs, FOLDERID_Desktop]
        .iter()
        .filter_map(known_folder)
        .map(|dir| dir.join(format!("{APP_NAME}.lnk")))
        .collect()
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let raw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = raw.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(raw.0 as *const _));
        path
    }
}

/// Free bytes on the disk of `dir`, which may not exist yet.
pub fn free_space(dir: &Path) -> Option<u64> {
    let there = dir.ancestors().find(|p| p.is_dir())?;
    let mut free = 0;
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(there), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

pub fn disks() -> Vec<String> {
    let mask = unsafe { GetLogicalDrives() };
    ('A'..='Z').enumerate().filter(|(i, _)| mask >> i & 1 == 1).map(|(_, c)| format!("{c}:\\")).collect()
}

/// Names of the folders a person would expect to see: no hidden and system ones.
pub fn folders_in(dir: &Path) -> io::Result<Vec<String>> {
    let skipped = (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM).0;
    Ok(std::fs::read_dir(dir)?
        .flatten()
        .filter(|item| item.metadata().is_ok_and(|m| m.is_dir() && m.file_attributes() & skipped == 0))
        .map(|item| item.file_name().to_string_lossy().into_owned())
        .collect())
}

pub fn create_shortcuts(dir: &Path) -> Result<(), String> {
    let make = || -> windows::core::Result<()> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&HSTRING::from(dir.join(APP_EXE).as_path()))?;
            link.SetWorkingDirectory(&HSTRING::from(dir))?;
            let file: IPersistFile = link.cast()?;
            for path in shortcuts() {
                file.Save(&HSTRING::from(path.as_path()), true)?;
            }
        }
        Ok(())
    };
    make().map_err(|e| e.message())
}

pub fn remove_shortcuts() {
    for path in shortcuts() {
        let _ = std::fs::remove_file(path);
    }
}

/// Runs once this process has ended: a running exe and its WebView2 folder cannot be deleted.
pub fn clean_up_after_exit(web_data: &Path, uninstalled: Option<&Path>) {
    let wipe = format!("rmdir /s /q \"{}\"", web_data.display());
    let mut script = format!("ping -n 4 127.0.0.1 >nul & {wipe}");
    if let Some(dir) = uninstalled {
        // Without /s: a folder that still holds somebody's files stays.
        script += &format!(" & del /f /q \"{}\" & rmdir \"{}\"", dir.join(UNINSTALL_EXE).display(), dir.display());
    }
    // WebView2 sometimes lets go of its folder later than that.
    script += &format!(" & ping -n 9 127.0.0.1 >nul & {wipe}");
    let _ = hidden("cmd").raw_arg(format!("/d /c \"{script}\"")).current_dir(std::env::temp_dir()).spawn();
}
