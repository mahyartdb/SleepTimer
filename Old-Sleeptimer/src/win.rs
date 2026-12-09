//! The Windows boundary. Every OS quirk this app compensates for lives here.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, HWND, LPARAM, WIN32_ERROR};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_SYSTEM_REQUIRED, GetPwrCapabilities, SetSuspendState, SetThreadExecutionState,
    SYSTEM_POWER_CAPABILITIES,
};
use windows::Win32::System::Shutdown::{AbortSystemShutdownW, LockWorkStation};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcessId};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextLengthW, GetWindowThreadProcessId, MB_ICONEXCLAMATION,
    MB_ICONINFORMATION, MB_OK, MessageBoxW,
};
use windows::core::{BOOL, PCWSTR, w};

use crate::model::Action;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const ERROR_ALREADY_EXISTS: WIN32_ERROR = WIN32_ERROR(183);
const OS_GRACE_SECONDS: u32 = 20;

pub fn shutdown_exe() -> Option<PathBuf> {
    // Never trust PATH: a stray shutdown.exe beside the app would run as us.
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let path = PathBuf::from(root).join("System32").join("shutdown.exe");
    path.is_file().then_some(path)
}

/// Run the power action. Shutdown and restart go through Windows' own
/// shutdown.exe so the OS grace window and `/f` semantics stay intact.
pub fn execute(action: Action, force: bool) -> Result<String, String> {
    match action {
        Action::Shutdown | Action::Restart => {
            let exe = shutdown_exe().ok_or("Could not find shutdown.exe on this PC.")?;
            let mut cmd = Command::new(exe);
            cmd.args([
                if action == Action::Shutdown { "/s" } else { "/r" },
                "/t",
                &OS_GRACE_SECONDS.to_string(),
                "/c",
                if action == Action::Shutdown {
                    "Sleep Timer: shutting down."
                } else {
                    "Sleep Timer: restarting."
                },
            ]);
            if force {
                cmd.arg("/f");
            }
            cmd.creation_flags(CREATE_NO_WINDOW);
            let out = cmd
                .output()
                .map_err(|e| format!("Could not run shutdown: {e}"))?;
            if out.status.success() {
                return Ok(format!(
                    "Windows will complete the action in {OS_GRACE_SECONDS} seconds. Cancel aborts it."
                ));
            }
            let mut err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if err.is_empty() {
                err = String::from_utf8_lossy(&out.stdout).trim().to_string();
            }
            if err.is_empty() {
                err = format!("exit {}", out.status.code().unwrap_or(-1));
            }
            let lower = err.to_lowercase();
            if err.contains("1190") || lower.contains("in use") {
                err.push_str("\n\nAnother shutdown is already scheduled. Cancel it first.");
            }
            if lower.contains("privilege") || err.contains("1314") {
                err.push_str("\n\nWindows denied the shutdown privilege. Try running as Administrator.");
            }
            Err(err)
        }
        Action::Sleep => {
            // The real API, not rundll32: that one mis-parses its arguments
            // and hibernates when hibernation is enabled.
            if unsafe { SetSuspendState(false, true, false) } {
                Ok("Sleep requested.".into())
            } else {
                Err(format!(
                    "Windows refused to sleep (error {}).\n\nA media app may be blocking sleep, \
                     group policy may forbid it, or this PC may use Modern Standby.",
                    unsafe { GetLastError() }.0
                ))
            }
        }
        Action::Hibernate => {
            if unsafe { SetSuspendState(true, true, false) } {
                Ok("Hibernate requested.".into())
            } else {
                Err("Windows refused to hibernate. Is hibernation enabled?".into())
            }
        }
        Action::Lock => unsafe { LockWorkStation() }
            .map(|_| "Screen locked.".to_string())
            .map_err(|_| {
                "Windows refused to lock (already locked, no interactive session, or not on the \
                 interactive desktop)."
                    .to_string()
            }),
    }
}

/// Call off a pending shutdown/restart. A failure means there was nothing to
/// abort or we lack the privilege to stop it; neither is actionable here.
pub fn abort_shutdown() -> bool {
    unsafe { AbortSystemShutdownW(PCWSTR::null()) }.is_ok()
}

/// True when the machine can actually hibernate. Unsure means "allow", which
/// is the old app's default and avoids hiding a working option.
pub fn hibernate_available() -> bool {
    caps().map(|c| c.HiberFilePresent && c.SystemS4).unwrap_or(true)
}

/// Modern Standby (S0) machines have no classic S3 sleep to fall back on.
pub fn modern_standby() -> bool {
    caps().map(|c| c.AoAc).unwrap_or(false)
}

fn caps() -> Option<SYSTEM_POWER_CAPABILITIES> {
    // The crate's struct is smaller than the one Windows writes, so hand it a
    // generously sized buffer instead of a struct-sized one.
    let mut buf = [0u8; 128];
    if !unsafe { GetPwrCapabilities(buf.as_mut_ptr() as *mut _) } {
        return None;
    }
    Some(unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const SYSTEM_POWER_CAPABILITIES) })
}

/// Per-thread by definition: only ever called from the UI thread.
pub fn keep_awake(on: bool) {
    let flags = if on {
        ES_CONTINUOUS | ES_SYSTEM_REQUIRED
    } else {
        ES_CONTINUOUS
    };
    unsafe { SetThreadExecutionState(flags) };
}

pub fn beep() {
    unsafe { MessageBeep(MB_ICONEXCLAMATION) }.ok();
}

pub fn already_running_message() {
    unsafe {
        MessageBoxW(
            None,
            w!("Sleep Timer is already running.\n\nCheck the system tray."),
            w!("Sleep Timer"),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

/// Local mutex so a second copy cannot schedule a competing shutdown.
pub struct SingleInstance(HANDLE);

impl SingleInstance {
    pub fn acquire() -> Option<Self> {
        let handle = unsafe { CreateMutexW(None, false, w!("Local\\SleepTimer_Mutex_v1")) }.ok()?;
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return None;
        }
        Some(Self(handle))
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Best-effort dark title bar on Windows 10 20H1+ and 11.
pub fn apply_dark_titlebar() {
    let Some(hwnd) = main_window() else { return };
    let on: i32 = 1;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &on as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

/// Our own top-level window. Found by process id rather than by title, because
/// the title changes with the countdown. The tray icon also owns a window in
/// this process, so skip windows that carry no caption.
fn main_window() -> Option<HWND> {
    struct Search {
        pid: u32,
        found: HWND,
    }

    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == search.pid && unsafe { GetWindowTextLengthW(hwnd) } > 0 {
            search.found = hwnd;
            return false.into();
        }
        true.into()
    }

    let mut search = Search {
        pid: unsafe { GetCurrentProcessId() },
        found: HWND::default(),
    };
    unsafe {
        let _ = EnumWindows(
            Some(visit),
            LPARAM(&mut search as *mut Search as isize),
        );
    }
    (!search.found.0.is_null()).then_some(search.found)
}
