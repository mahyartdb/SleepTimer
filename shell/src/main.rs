//! Sleep Timer 3.0 — a small, quiet Windows sleep timer.
//!
//! One copy runs at a time; the tray is created before the window so
//! "start minimized" always leaves a way back in. The core owns the timer,
//! the platform owns Windows, this file just wires them and draws.
//!
//! CLI: `SleepTimer.exe [show|cancel|pause|quit]` forwards the verb to a
//! running instance over a named pipe; with no instance home, `show` (the
//! bare double-click case) starts the GUI as usual.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod theme;
mod tray;

use sleep_timer_platform::ipc::{self, Command};

fn main() -> eframe::Result {
    // CLI verbs: forward to the running instance and exit with its answer.
    if let Some(cmd) = std::env::args().nth(1).as_deref().and_then(Command::parse) {
        match ipc::send(cmd) {
            Ok(true) => return Ok(()),
            _ if cmd == Command::Show => {
                // Nobody home (or pipe failed): bare double-click case —
                // start the GUI as usual.
            }
            Ok(false) | Err(_) => {
                eprintln!("Sleep Timer is not running.");
                std::process::exit(2);
            }
        }
    }

    // Single-instance: a second copy would schedule competing shutdowns.
    let Some(_guard) = sleep_timer_platform::single_instance::SingleInstance::acquire() else {
        // Race window: someone else started between the pipe check and
        // here. Try the pipe once more before giving up.
        if matches!(ipc::send(Command::Show), Ok(true)) {
            return Ok(());
        }
        sleep_timer_platform::single_instance::already_running_message();
        return Ok(());
    };

    let mut settings = sleep_timer_platform::persistence::load_settings();
    let (v2, migrated) = sleep_timer_platform::migrate::migrate();
    if migrated {
        apply_v2(&mut settings, &v2);
        sleep_timer_platform::persistence::save_settings(&settings);
        sleep_timer_platform::audit::log("migrated_v2", "");
    }

    let start_hidden = settings.start_minimized;

    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("Sleep Timer")
        .with_inner_size([400.0, 632.0])
        .with_min_inner_size([400.0, 632.0])
        .with_max_inner_size([400.0, 632.0])
        .with_resizable(false)
        .with_icon(eframe::egui::IconData {
            rgba: theme::moon_rgba(64),
            width: 64,
            height: 64,
        })
        .with_visible(!start_hidden);
    if let Some([x, y]) = settings.window_pos {
        viewport = viewport.with_position([x, y]);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    sleep_timer_platform::audit::log("start", "");
    eframe::run_native(
        "Sleep Timer",
        options,
        Box::new(move |cc| {
            Ok(
                Box::new(app::SleepTimerApp::new(cc, settings, start_hidden))
                    as Box<dyn eframe::App>,
            )
        }),
    )
}

/// Explicit field map from the v2 schema; anything v2 didn't have keeps
/// the v3 default.
fn apply_v2(
    settings: &mut sleep_timer_core::Settings,
    v2: &sleep_timer_platform::migrate::V2Prefs,
) {
    if let Some(h) = v2.hours {
        settings.hours = h;
    }
    if let Some(m) = v2.minutes {
        settings.minutes = m;
    }
    if let Some(s) = v2.seconds {
        settings.seconds = s;
    }
    if let Some(a) = v2.action {
        settings.action = match a {
            "shutdown" => sleep_timer_core::Action::Shutdown,
            "restart" => sleep_timer_core::Action::Restart,
            "sleep" => sleep_timer_core::Action::Sleep,
            "hibernate" => sleep_timer_core::Action::Hibernate,
            _ => sleep_timer_core::Action::Lock,
        };
    }
    if let Some(v) = v2.always_on_top {
        settings.always_on_top = v;
    }
    if let Some(v) = v2.start_minimized {
        settings.start_minimized = v;
    }
    if let Some(v) = v2.close_to_tray {
        settings.close_to_tray = v;
    }
    if let Some(v) = v2.prevent_sleep_while_waiting {
        settings.prevent_sleep_while_waiting = v;
    }
    if let Some(v) = v2.force_close_apps {
        settings.force_close_apps = v;
    }
    if let Some(v) = v2.sound_enabled {
        settings.sound_enabled = v;
    }
}
