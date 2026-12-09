//! System tray icon and menu. Menu events arrive on a global handler, so they
//! are queued here and drained from the app's `logic` pass.

use std::sync::Mutex;

use eframe::egui;
use tray_icon::menu::{IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TrayCmd {
    Show,
    Cancel,
    Quit,
}

static QUEUE: Mutex<Vec<TrayCmd>> = Mutex::new(Vec::new());

pub fn drain() -> Vec<TrayCmd> {
    QUEUE
        .lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default()
}

pub struct Tray {
    icon: TrayIcon,
    cancel: MenuItem,
}

impl Tray {
    pub fn new() -> Option<Self> {
        let show = MenuItem::with_id("show", "Show Sleep Timer", true, None);
        let cancel = MenuItem::with_id("cancel", "Cancel timer", false, None);
        let quit = MenuItem::with_id("quit", "Quit", true, None);
        let separator = PredefinedMenuItem::separator();

        let menu = Menu::new();
        let items: [&dyn IsMenuItem; 4] = [&show, &separator, &cancel, &quit];
        menu.append_items(&items).ok()?;

        let icon = Icon::from_rgba(crate::theme::moon_rgba(32), 32, 32).ok()?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_icon(icon)
            .with_tooltip("Sleep Timer")
            .with_menu_on_left_click(true)
            .build()
            .ok()?;

        Some(Self { icon: tray, cancel })
    }

    /// Route menu clicks into the queue and wake the app. Setting a handler
    /// takes over muda's channel, so this is the only consumer.
    pub fn install_handler(ctx: egui::Context) {
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let cmd = match event.id().as_ref() {
                "show" => TrayCmd::Show,
                "cancel" => TrayCmd::Cancel,
                "quit" => TrayCmd::Quit,
                _ => return,
            };
            if let Ok(mut q) = QUEUE.lock() {
                q.push(cmd);
            }
            ctx.request_repaint();
        }));
    }

    pub fn set_active(&self, active: bool) {
        self.cancel.set_enabled(active);
        let _ = self.icon.set_tooltip(Some(if active {
            "Sleep Timer — running"
        } else {
            "Sleep Timer"
        }));
    }
}
