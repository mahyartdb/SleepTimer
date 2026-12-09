//! Sleep Timer 2.0 — a small, quiet Windows sleep timer.
//!
//! Only one copy may run, because two copies would schedule competing
//! shutdowns. The tray icon is created before the window so
//! "start minimized" always leaves a way back in.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod model;
mod store;
mod theme;
mod tray;
mod win;

use eframe::egui;

fn main() -> eframe::Result {
    let Some(_instance) = win::SingleInstance::acquire() else {
        win::already_running_message();
        return Ok(());
    };

    let settings = store::load_settings();
    let tray = tray::Tray::new();
    let start_hidden = settings.start_minimized && tray.is_some();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Sleep Timer")
        .with_inner_size([400.0, 632.0])
        .with_min_inner_size([400.0, 632.0])
        .with_max_inner_size([400.0, 632.0])
        .with_resizable(false)
        .with_icon(egui::IconData {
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

    store::log("start");
    eframe::run_native(
        "Sleep Timer",
        options,
        Box::new(move |cc| Ok(Box::new(app::SleepTimer::new(cc, settings, tray)))),
    )
}
