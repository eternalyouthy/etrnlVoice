//! One running copy: a newly started one asks the old one to quit and takes its place.

use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::thread;

use windows::Win32::Foundation::{
    CloseHandle, FILETIME, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentProcess, GetCurrentProcessId, GetProcessTimes, INFINITE,
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    ResetEvent, SetEvent, TerminateProcess, WaitForSingleObject,
};
use windows::core::PCWSTR;

/// How long the old copy gets to quit by itself before it is ended.
const QUIT_WAIT_MS: u32 = 4000;

/// Held for the life of the process; Windows frees both objects when it exits.
pub struct Instance {
    quit_event: isize,
}

/// Becomes the only running copy. Must be called on a thread that lives as long as the process.
pub fn take_over() -> Option<Instance> {
    let exe: PathBuf = std::env::current_exe().ok()?;
    let name = exe.file_name()?.to_os_string();
    let object = |kind: &str| -> Vec<u16> {
        let mut s: Vec<u16> = format!("Local\\typeless-voice-{kind}-").encode_utf16().collect();
        s.extend(name.to_ascii_lowercase().encode_wide());
        s.push(0);
        s
    };

    unsafe {
        let quit = CreateEventW(None, false, false, PCWSTR(object("quit").as_ptr())).ok()?;
        let running = CreateMutexW(None, false, PCWSTR(object("running").as_ptr())).ok()?;
        if WaitForSingleObject(running, 0) == WAIT_TIMEOUT {
            let _ = SetEvent(quit);
            let _ = WaitForSingleObject(running, QUIT_WAIT_MS);
        }
        // A copy that hangs, or is too old to know the event.
        end_older_copies(&name.to_string_lossy());
        let owned = WaitForSingleObject(running, 1000);
        let _ = ResetEvent(quit);
        (owned == WAIT_OBJECT_0 || owned == WAIT_ABANDONED).then_some(Instance {
            quit_event: quit.0 as isize,
        })
    }
}

impl Instance {
    /// Runs `quit` when a newer copy asks for this one's place.
    pub fn on_replaced(self, quit: impl FnOnce() + Send + 'static) {
        thread::spawn(move || {
            let event = HANDLE(self.quit_event as *mut std::ffi::c_void);
            if unsafe { WaitForSingleObject(event, INFINITE) } == WAIT_OBJECT_0 {
                quit();
            }
        });
    }
}

unsafe fn started_at(process: HANDLE) -> Option<u64> {
    let (mut created, mut other) = (FILETIME::default(), [FILETIME::default(); 3]);
    let [exit, kernel, user] = &mut other;
    unsafe { GetProcessTimes(process, &mut created, exit, kernel, user) }.ok()?;
    Some((created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64)
}

/// Ends processes with this executable name that started before this one.
unsafe fn end_older_copies(exe_name: &str) {
    unsafe {
        let Some(mine) = started_at(GetCurrentProcess()) else { return };
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if name.eq_ignore_ascii_case(exe_name) && entry.th32ProcessID != GetCurrentProcessId() {
                let access =
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
                if let Ok(process) = OpenProcess(access, false, entry.th32ProcessID) {
                    if started_at(process).is_some_and(|t| t < mine)
                        && TerminateProcess(process, 0).is_ok()
                    {
                        let _ = WaitForSingleObject(process, 2000);
                    }
                    let _ = CloseHandle(process);
                }
            }
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
}
