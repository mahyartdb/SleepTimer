//! Power/session event listener: a hidden message-only window receives
//! WM_POWERBROADCAST (suspend/resume), WM_TIMECHANGE, WM_ENDSESSION, and
//! WM_HOTKEY (global hotkeys). Runs on its own thread.

use std::cell::RefCell;
use std::sync::mpsc::Sender;

use sleep_timer_core::{Clock, Event};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW,
    GetWindowThreadProcessId, MSG, RegisterClassW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_HOTKEY, WNDCLASSW,
};
use windows::Win32::UI::WindowsAndMessaging::{PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND};
use windows::Win32::UI::WindowsAndMessaging::{
    WM_ENDSESSION, WM_POWERBROADCAST, WM_QUERYENDSESSION, WM_TIMECHANGE,
};
use windows::core::w;

use crate::commands::UiCmd;

/// Hotkey IDs (wparam of WM_HOTKEY).
const HOTKEY_CANCEL: i32 = 1;
const HOTKEY_PAUSE: i32 = 2;

/// What the listener observed. Suspend duration is measured as the wall
/// delta across the suspend.
struct Listener {
    tx_events: Box<dyn Fn(Event) + Send>,
    tx_ui: Sender<UiCmd>,
    suspend_started_wall: Option<i64>,
}

impl Listener {
    fn wall_now(&self) -> i64 {
        crate::clock::WinClock.wall_ms()
    }
}

thread_local! {
    static STATE: RefCell<Option<Listener>> = const { RefCell::new(None) };
}

/// Spawn the listener thread: power/session events on `events`, and global
/// hotkeys (Ctrl+Alt+C cancel, Ctrl+Alt+P pause) on `ui`. `emit` should
/// poke a repaint so an idle egui app wakes. Hotkeys degrade silently when
/// another app owns them.
pub fn spawn(
    emit: impl Fn(Event) + Send + 'static,
    ui: Sender<UiCmd>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || unsafe {
        run_message_loop(emit, ui);
    })
}

unsafe fn run_message_loop(emit: impl Fn(Event) + Send + 'static, ui: Sender<UiCmd>) {
    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let class_name = w!("SleepTimerEvents3");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);

        STATE.with(|s| {
            *s.borrow_mut() = Some(Listener {
                tx_events: Box::new(emit),
                tx_ui: ui,
                suspend_started_wall: None,
            })
        });

        // Hidden top-level window: HWND_MESSAGE windows do not receive
        // broadcast power/session messages, so the parent stays None.
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("SleepTimer events"),
            WINDOW_STYLE(0),
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            Some(hinstance.into()),
            None,
        );
        if let Err(e) = hwnd {
            eprintln!("SleepTimer: event window failed: {e}");
            return;
        }
        let hwnd = hwnd.unwrap();

        // Global panic-button hotkeys. Failures are fine: the in-app
        // Cancel stays usable, and another app owning these is not ours
        // to fight.
        let _ = RegisterHotKey(
            Some(hwnd),
            HOTKEY_CANCEL,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0),
            0x43, // C
        );
        let _ = RegisterHotKey(
            Some(hwnd),
            HOTKEY_PAUSE,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0),
            0x50, // P
        );

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_HOTKEY => {
                STATE.with(|s| {
                    if let Some(l) = s.borrow().as_ref() {
                        let cmd = match wparam.0 as i32 {
                            HOTKEY_CANCEL => Some(UiCmd::Cancel),
                            HOTKEY_PAUSE => Some(UiCmd::PauseToggle),
                            _ => None,
                        };
                        if let Some(cmd) = cmd {
                            let _ = l.tx_ui.send(cmd);
                        }
                    }
                });
                LRESULT(0)
            }
            WM_POWERBROADCAST => {
                STATE.with(|s| {
                    if let Some(l) = s.borrow_mut().as_mut() {
                        match wparam.0 as u32 {
                            PBT_APMSUSPEND => {
                                l.suspend_started_wall = Some(l.wall_now());
                                (l.tx_events)(Event::SuspendBegin);
                            }
                            PBT_APMRESUMEAUTOMATIC => {
                                let slept = l
                                    .suspend_started_wall
                                    .take()
                                    .map(|t| l.wall_now() - t)
                                    .unwrap_or(0);
                                (l.tx_events)(Event::SuspendEnd { slept_ms: slept });
                            }
                            _ => {}
                        }
                    }
                });
                LRESULT(1) // TRUE: allow the suspend to proceed
            }
            WM_TIMECHANGE => {
                STATE.with(|s| {
                    if let Some(l) = s.borrow().as_ref() {
                        (l.tx_events)(Event::TimeChanged);
                    }
                });
                LRESULT(0)
            }
            WM_QUERYENDSESSION => LRESULT(1), // may end; core never fires during teardown
            WM_ENDSESSION => {
                if endsession_confirmed(wparam) {
                    STATE.with(|s| {
                        if let Some(l) = s.borrow().as_ref() {
                            (l.tx_events)(Event::SessionEnding);
                        }
                    });
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// Only our own process owns this class; helper kept for debugging.
#[allow(dead_code)]
fn is_ours(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid == unsafe { GetCurrentProcessId() }
}

/// WM_ENDSESSION wParam is TRUE only when the session is really ending;
/// a FALSE message means the shutdown was cancelled and must not cancel
/// a running timer.
fn endsession_confirmed(wparam: WPARAM) -> bool {
    wparam.0 != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_shutdown_does_not_cancel_the_timer() {
        assert!(!endsession_confirmed(WPARAM(0)));
        assert!(endsession_confirmed(WPARAM(1)));
    }
}
