//! Power actions: privilege setup, execute, abort. Shutdown/restart use
//! InitiateSystemShutdownExW with a 60s OS window (abortable via
//! AbortSystemShutdownW); sleep/hibernate/lock have no OS abort primitive,
//! so the in-app grace is their abort story.

use windows::Win32::Foundation::{GetLastError, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
    TOKEN_PRIVILEGES,
};
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::Shutdown::{
    AbortSystemShutdownW, InitiateSystemShutdownExW, SHTDN_REASON_FLAG_PLANNED,
    SHTDN_REASON_MAJOR_APPLICATION, SHTDN_REASON_MINOR_MAINTENANCE,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{HSTRING, PCWSTR};

use sleep_timer_core::Action;

const OS_GRACE_SECONDS: u32 = 60;
/// AdjustTokenPrivileges "not all assigned" error.
const ERROR_NOT_ALL_ASSIGNED: u32 = 1300;

/// Resolve %SystemRoot%\System32 — never PATH, so a stray shutdown.exe
/// beside the app can't run as us (v1 research, kept).
pub fn shutdown_exe() -> Option<std::path::PathBuf> {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let path = std::path::PathBuf::from(root)
        .join("System32")
        .join("shutdown.exe");
    path.is_file().then_some(path)
}

/// Best-effort hibernate check. Unsure means allow.
pub fn hibernate_available() -> bool {
    caps()
        .map(|c| c.HiberFilePresent && c.SystemS4)
        .unwrap_or(true)
}

/// Modern Standby (S0) machines have no classic S3 sleep.
pub fn modern_standby() -> bool {
    caps().map(|c| c.AoAc).unwrap_or(false)
}

/// Battery state at this instant. None on desktops or when unreadable.
pub struct BatteryState {
    pub on_ac: bool,
    /// 0-100.
    pub percent: u8,
}

pub fn battery_state() -> Option<BatteryState> {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut status = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut status) }.is_err() {
        return None;
    }
    parse_battery(status)
}

fn parse_battery(status: windows::Win32::System::Power::SYSTEM_POWER_STATUS) -> Option<BatteryState> {
    // BatteryFlag bit 128 = no system battery; 255 = unknown state.
    if status.BatteryFlag & 128 != 0 || status.BatteryLifePercent == 255 {
        return None;
    }
    Some(BatteryState {
        on_ac: status.ACLineStatus == 1,
        percent: status.BatteryLifePercent,
    })
}

fn caps() -> Option<windows::Win32::System::Power::SYSTEM_POWER_CAPABILITIES> {
    use windows::Win32::System::Power::GetPwrCapabilities;
    // The crate's struct is smaller than what Windows writes, so hand it a
    // generously sized buffer (v2 approach, kept).
    let mut buf = [0u8; 128];
    if !unsafe { GetPwrCapabilities(buf.as_mut_ptr() as *mut _) } {
        return None;
    }
    Some(unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const _) })
}

/// Hold the machine awake while a timer runs (per-thread; call on a thread
/// that stays alive for the app's lifetime).
pub fn keep_awake(on: bool) {
    use windows::Win32::System::Power::{
        ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };
    let flags = if on {
        ES_CONTINUOUS | ES_SYSTEM_REQUIRED
    } else {
        ES_CONTINUOUS
    };
    unsafe { SetThreadExecutionState(flags) };
}

/// Enable SeShutdownPrivilege on our process token.
fn enable_shutdown_privilege() -> Result<(), String> {
    use windows::Win32::Security::{TOKEN_ADJUST_PRIVILEGES, TOKEN_QUERY};
    unsafe {
        let mut token = Default::default();
        OpenProcessToken(
            GetCurrentProcess(),
            windows::Win32::Security::TOKEN_ACCESS_MASK(TOKEN_ADJUST_PRIVILEGES.0 | TOKEN_QUERY.0),
            &mut token,
        )
        .map_err(|e| format!("OpenProcessToken failed: {e}"))?;

        let mut luid = LUID::default();
        let name: Vec<u16> = "SeShutdownPrivilege\0".encode_utf16().collect();
        LookupPrivilegeValueW(PCWSTR::null(), PCWSTR(name.as_ptr()), &mut luid)
            .map_err(|e| format!("LookupPrivilegeValue failed: {e}"))?;

        let tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        let result = AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None);
        let last_error = GetLastError();
        let _ = windows::Win32::Foundation::CloseHandle(token);
        result.map_err(|e| format!("AdjustTokenPrivileges failed: {e}"))?;
        if last_error.0 == ERROR_NOT_ALL_ASSIGNED {
            return Err("Shutdown privilege not held by this account.".into());
        }
        Ok(())
    }
}

/// Execute the action. Err(message) is shown by the UI.
pub fn execute(action: Action, force: bool) -> Result<(), String> {
    match action {
        Action::Shutdown | Action::Restart => {
            enable_shutdown_privilege()?;
            let message = HSTRING::from(if action == Action::Shutdown {
                "Sleep Timer: shutting down."
            } else {
                "Sleep Timer: restarting."
            });
            // bForceAppsClosed is gated by the user's force_close setting.
            // A graceful request can hang on unsaved-docs dialogs — fatal
            // for an unattended timer — so the default is documented, not
            // silent.
            unsafe {
                InitiateSystemShutdownExW(
                    None,
                    PCWSTR(message.as_ptr()),
                    OS_GRACE_SECONDS,
                    force,
                    action == Action::Restart,
                    SHTDN_REASON_MAJOR_APPLICATION
                        | SHTDN_REASON_MINOR_MAINTENANCE
                        | SHTDN_REASON_FLAG_PLANNED,
                )
            }
            .map_err(|e| format!("Shutdown request failed: {e}"))
        }
        Action::Sleep => {
            // SetSuspendState requires SE_SHUTDOWN_NAME per its docs.
            enable_shutdown_privilege()?;
            // The real API, never rundll32: that mis-parses args and
            // hibernates when hibernate is enabled (v1 research).
            if unsafe { SetSuspendState(false, true, false) } {
                Ok(())
            } else {
                Err(format!(
                    "Windows refused to sleep (error {}). A media app may be blocking it, \
                     or this PC uses Modern Standby.",
                    unsafe { GetLastError() }.0
                ))
            }
        }
        Action::Hibernate => {
            enable_shutdown_privilege()?;
            if unsafe { SetSuspendState(true, true, false) } {
                Ok(())
            } else {
                Err("Windows refused to hibernate. Is hibernation enabled?".into())
            }
        }
        Action::Lock => unsafe { LockWorkStation() }.map_err(|_| {
            "Windows refused to lock (already locked or no interactive session).".to_owned()
        }),
    }
}

/// Abort a pending shutdown/restart. An error usually means nothing was
/// pending, which is success for our purposes.
pub fn abort_shutdown() -> bool {
    unsafe { AbortSystemShutdownW(PCWSTR::null()) }.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Power::SYSTEM_POWER_STATUS;

    fn status(ac: u8, flag: u8, percent: u8) -> SYSTEM_POWER_STATUS {
        SYSTEM_POWER_STATUS {
            ACLineStatus: ac,
            BatteryFlag: flag,
            BatteryLifePercent: percent,
            ..Default::default()
        }
    }

    #[test]
    fn unknown_or_missing_battery_is_none() {
        assert!(parse_battery(status(0, 128, 50)).is_none());
        assert!(parse_battery(status(0, 128 | 8, 50)).is_none());
        assert!(parse_battery(status(1, 1, 255)).is_none());
        let b = parse_battery(status(0, 1, 40)).unwrap();
        assert!(!b.on_ac);
        assert_eq!(b.percent, 40);
        let b = parse_battery(status(1, 8, 80)).unwrap();
        assert!(b.on_ac);
        assert_eq!(b.percent, 80);
    }
}
