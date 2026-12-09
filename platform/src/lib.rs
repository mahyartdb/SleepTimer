//! Windows boundary for Sleep Timer. All Win32 lives here; the core stays
//! pure and the shell stays dumb.

pub mod audio;
pub mod audit;
pub mod clock;
pub mod commands;
pub mod ipc;
pub mod media;
pub mod migrate;
pub mod persistence;
pub mod power;
pub mod power_events;
pub mod single_instance;
pub mod timer_thread;
pub mod toast;

#[cfg(test)]
mod migrate_test;

pub use clock::{LocalParts, WinClock, local_parts, next_occurrence_ms};

/// Warning beep (OS default exclamation sound).
pub fn beep() {
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(
            windows::Win32::UI::WindowsAndMessaging::MB_ICONEXCLAMATION,
        );
    }
}

/// Best-effort dark title bar on Windows 10 20H1+ and 11, for the shell's
/// window once egui has created it.
#[cfg(windows)]
pub fn apply_dark_titlebar_for(hwnd: *mut core::ffi::c_void) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    let on: i32 = 1;
    unsafe {
        let _ = DwmSetWindowAttribute(
            HWND(hwnd),
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &on as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
    }
}
