//! The window: a hero countdown, one decision per row, and two dialogs.

use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Local, Utc};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Frame, Layout, Margin, Pos2, Rect,
    RichText, Sense, Stroke, StrokeKind, Ui, Vec2,
};

use crate::model::{self, Action, Mode, Plan, WARN_SECONDS};
use crate::store::{self, Settings};
use crate::theme;
use crate::tray::{self, Tray, TrayCmd};
use crate::win;

const PRESETS: [(&str, u32, u32); 6] = [
    ("15m", 0, 15),
    ("30m", 0, 30),
    ("45m", 0, 45),
    ("1h", 1, 0),
    ("1.5h", 1, 30),
    ("2h", 2, 0),
];

const QUICK_TIMES: [(&str, Option<(u32, u32)>); 4] = [
    ("+1h", None),
    ("+2h", None),
    ("23:00", Some((23, 0))),
    ("07:00", Some((7, 0))),
];

struct Hero {
    text: String,
    size: f32,
    bold: bool,
    color: Color32,
    sub: String,
    sub_color: Color32,
}

#[derive(Clone)]
struct Pending {
    action: Action,
    total: u32,
    target: Option<DateTime<Local>>,
    force: bool,
}

#[derive(Clone)]
enum Modal {
    None,
    Options,
    Quit,
    Soon { pending: Pending, summary: String },
    Confirm { pending: Pending, summary: String },
    Alert { title: String, body: String, then_quit: bool },
}

pub struct SleepTimer {
    ctx: egui::Context,
    settings: Settings,

    hours: String,
    minutes: String,
    seconds: String,
    sched_hour: String,
    sched_min: String,
    action: Action,
    mode: Mode,

    plan: Option<Plan>,
    missed: Option<Plan>,
    os_grace: Option<(Instant, String)>,
    keep_awake_held: bool,
    hibernate_ok: bool,

    status: String,
    status_color: Color32,
    beeped_for: i64,

    modal: Modal,
    tray: Option<Tray>,
    quitting: bool,
    first_frame: bool,
    title: String,
}

impl SleepTimer {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        mut settings: Settings,
        tray: Option<Tray>,
    ) -> Self {
        theme::install(&cc.egui_ctx);
        cc.egui_ctx.enable_accesskit();
        if tray.is_some() {
            Tray::install_handler(cc.egui_ctx.clone());
        }

        let hibernate_ok = win::hibernate_available();
        if settings.action == Action::Hibernate && !hibernate_ok {
            // A saved action that vanished must never fall through to a
            // destructive one.
            settings.action = Action::Sleep;
        }

        let now = Utc::now();
        let (plan, missed) = match store::load_plan() {
            Some(saved) => match model::restore(saved, now) {
                model::Restored::Resume(plan) => (Some(plan), None),
                model::Restored::Missed(plan) => (None, Some(plan)),
            },
            None => (None, None),
        };

        let (status, status_color) = if missed.is_some() {
            ("Missed timer".to_string(), theme::WARN)
        } else if plan.as_ref().is_some_and(Plan::is_paused) {
            ("Paused".to_string(), theme::FG_DIM)
        } else if plan.is_some() {
            ("Running".to_string(), theme::FG_DIM)
        } else {
            ("Ready".to_string(), theme::FG_DIM)
        };

        let mut app = Self {
            ctx: cc.egui_ctx.clone(),
            hours: settings.hours.to_string(),
            minutes: settings.minutes.to_string(),
            seconds: settings.seconds.to_string(),
            sched_hour: format!("{:02}", settings.schedule_hour),
            sched_min: format!("{:02}", settings.schedule_minute),
            action: settings.action,
            mode: settings.mode,
            plan,
            missed,
            os_grace: None,
            keep_awake_held: false,
            hibernate_ok,
            status,
            status_color,
            beeped_for: 0,
            modal: Modal::None,
            tray,
            quitting: false,
            first_frame: true,
            title: String::new(),
            settings,
        };
        app.keep_awake(app.plan.is_some());
        if let Some(tray) = &app.tray {
            tray.set_active(app.plan.is_some());
        }
        app
    }

    // -- lifecycle ---------------------------------------------------------

    fn tick(&mut self, ctx: &egui::Context) {
        for cmd in tray::drain() {
            match cmd {
                TrayCmd::Show => show_window(ctx),
                TrayCmd::Cancel => {
                    if self.plan.is_some() || self.os_grace.is_some() {
                        self.cancel();
                    }
                }
                TrayCmd::Quit => self.request_quit(ctx),
            }
        }

        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if self.settings.close_to_tray && self.tray.is_some() {
                self.save_settings();
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            } else {
                self.request_quit(ctx);
            }
        }

        if self
            .os_grace
            .as_ref()
            .is_some_and(|(until, _)| Instant::now() >= *until)
        {
            self.os_grace = None;
            self.update_idle_status();
        }

        let now = Utc::now();
        if let Some(plan) = self.plan.clone() {
            if plan.due(now) {
                self.plan = None;
                self.fire(ctx, plan);
            } else {
                self.maybe_beep(plan.remaining(now));
            }
        }

        self.update_title(ctx);

        if self.plan.is_some() || self.os_grace.is_some() {
            ctx.request_repaint_after(StdDuration::from_millis(200));
        }
    }

    fn update_title(&mut self, ctx: &egui::Context) {
        let title = match (&self.os_grace, &self.plan) {
            (Some((until, label)), _) => {
                format!("{label} in {}s — Sleep Timer", secs_left(until))
            }
            (None, Some(plan)) => format!(
                "{}{} — Sleep Timer",
                if plan.is_paused() { "Paused · " } else { "" },
                model::format_hms(plan.remaining(Utc::now()))
            ),
            (None, None) => "Sleep Timer".to_string(),
        };
        if title != self.title {
            self.title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
    }

    fn maybe_beep(&mut self, remaining: i64) {
        if !self.settings.sound_enabled || remaining <= 0 || remaining > WARN_SECONDS {
            return;
        }
        if remaining != self.beeped_for && [60, 30, 10, 5, 4, 3, 2, 1].contains(&remaining) {
            self.beeped_for = remaining;
            win::beep();
        }
    }

    // -- actions -----------------------------------------------------------

    fn request_start(&mut self) {
        if self.plan.is_some() || self.os_grace.is_some() {
            return;
        }
        let action = self.action;
        if action == Action::Hibernate && !self.hibernate_ok {
            self.alert(
                "Hibernate unavailable",
                "Hibernate looks disabled on this PC.\n\nTry Sleep instead, or run as Administrator:\npowercfg /hibernate on",
            );
            return;
        }
        if action.irreversible() && win::shutdown_exe().is_none() {
            self.alert(
                "Shut down unavailable",
                "Could not find shutdown.exe on this PC. Windows may be damaged.",
            );
            return;
        }

        let (total, target) = match self.mode {
            Mode::Countdown => match self.duration_input() {
                Ok(total) => {
                    self.write_duration(total);
                    (total, None)
                }
                Err(message) => {
                    self.alert("Invalid time", &message);
                    return;
                }
            },
            Mode::Schedule => match self.schedule_input() {
                Some((hour, minute)) => {
                    let now = Local::now();
                    let target = model::next_occurrence(hour, minute, now);
                    (model::seconds_until(target, now), Some(target))
                }
                None => {
                    self.alert("Invalid time", "Use hour 0–23 and minute 0–59.");
                    return;
                }
            },
        };

        let mut summary = match target {
            Some(target) => format!(
                "Your PC will {} at {} (in {}).",
                action.verb(),
                model::when_label(target, Local::now(), false),
                model::format_hms(total as i64)
            ),
            None => format!(
                "Your PC will {} in {}.",
                action.verb(),
                model::format_hms(total as i64)
            ),
        };
        if action == Action::Sleep && win::modern_standby() {
            summary.push_str(
                "\n\nNote: this PC uses Modern Standby (S0), so Sleep may wake quickly. \
                 Hibernate or Shut down are more thorough.",
            );
        }
        if action.irreversible() {
            summary.push_str(if self.settings.force_close_apps {
                "\n\nForce-close is ON: unsaved work will be lost!"
            } else {
                "\n\nUnsaved work will be lost!"
            });
        }

        let pending = Pending {
            action,
            total,
            target,
            force: self.settings.force_close_apps,
        };
        self.modal = if total < 5 {
            Modal::Soon { pending, summary }
        } else {
            Modal::Confirm { pending, summary }
        };
    }

    fn commit_start(&mut self, pending: Pending) {
        let now = Utc::now();
        let deadline = match pending.target {
            Some(target) => {
                if Local::now() >= target {
                    self.alert(
                        "Time passed",
                        "That time passed while the dialog was open.\nPick a time a little further out.",
                    );
                    return;
                }
                target.with_timezone(&Utc)
            }
            None => now + chrono::Duration::seconds(pending.total as i64),
        };

        let plan = Plan {
            action: pending.action,
            total: pending.total,
            deadline,
            grace: pending.action.local_grace(),
            force: pending.force,
            paused: None,
        };
        store::log(&format!(
            "started action={:?} total={}",
            pending.action, pending.total
        ));
        store::save_plan(Some(&plan));
        self.plan = Some(plan);
        self.missed = None;
        self.keep_awake(true);
        self.beeped_for = 0;
        self.status = "Running".into();
        self.status_color = theme::FG_DIM;
        self.modal = Modal::None;
        if let Some(tray) = &self.tray {
            tray.set_active(true);
        }
        self.save_settings();
    }

    fn fire(&mut self, ctx: &egui::Context, plan: Plan) {
        store::save_plan(None);
        self.keep_awake(false);
        if let Some(tray) = &self.tray {
            tray.set_active(false);
        }
        store::log(&format!("firing action={:?}", plan.action));

        match win::execute(plan.action, plan.force) {
            Ok(message) => {
                if plan.action.os_grace() > 0 {
                    show_window(ctx);
                    self.os_grace = Some((
                        Instant::now() + StdDuration::from_secs(plan.action.os_grace() as u64),
                        plan.action.label().to_string(),
                    ));
                    self.status = format!("{} queued · Cancel aborts", plan.action.label());
                    self.status_color = theme::DANGER;
                } else {
                    self.status = message;
                    self.status_color = theme::SUCCESS;
                }
            }
            Err(message) => {
                store::log(&format!("action failed: {message}"));
                show_window(ctx);
                self.status = "Action failed".into();
                self.status_color = theme::DANGER;
                self.alert("Action failed", &message);
            }
        }
    }

    fn cancel(&mut self) {
        let abort = self.os_grace.is_some();
        let was_active = self.plan.is_some() || self.os_grace.is_some();
        self.plan = None;
        self.os_grace = None;
        store::save_plan(None);
        self.keep_awake(false);
        if let Some(tray) = &self.tray {
            tray.set_active(false);
        }
        if abort && !win::abort_shutdown() {
            store::log("abort failed");
        }
        if was_active {
            store::log("cancelled");
            self.status = "Cancelled · PC will stay on".into();
            self.status_color = theme::FG_DIM;
        }
        self.update_idle_status();
    }

    fn toggle_pause(&mut self) {
        let now = Utc::now();
        if let Some(plan) = &mut self.plan {
            if plan.is_paused() {
                let left = plan.paused.take().unwrap_or(1).max(1);
                plan.deadline = now + chrono::Duration::seconds(left as i64);
            } else if !plan.in_grace(now) {
                plan.paused = Some(plan.remaining(now).max(1) as u32);
            }
        }
        store::save_plan(self.plan.as_ref());
        self.status = if self.plan.as_ref().is_some_and(Plan::is_paused) {
            "Paused".into()
        } else {
            "Running".into()
        };
        self.status_color = theme::FG_DIM;
    }

    fn extend(&mut self, seconds: u32) {
        let now = Utc::now();
        if let Some(plan) = &mut self.plan {
            if plan.in_grace(now) {
                return;
            }
            match &mut plan.paused {
                Some(left) => *left += seconds,
                None => plan.deadline += chrono::Duration::seconds(seconds as i64),
            }
            plan.total += seconds;
        }
        store::save_plan(self.plan.as_ref());
        self.beeped_for = 0;
    }

    fn keep_awake(&mut self, running: bool) {
        let want = running && self.settings.prevent_sleep_while_waiting;
        if want != self.keep_awake_held {
            win::keep_awake(want);
            self.keep_awake_held = want;
        }
    }

    fn request_quit(&mut self, ctx: &egui::Context) {
        if self.plan.is_some() || self.os_grace.is_some() {
            show_window(ctx);
            self.modal = Modal::Quit;
        } else {
            self.quit(ctx);
        }
    }

    fn quit(&mut self, ctx: &egui::Context) {
        self.quitting = true;
        self.save_settings();
        self.keep_awake(false);
        self.tray = None;
        store::log("quit");
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn alert(&mut self, title: &str, body: &str) {
        self.modal = Modal::Alert {
            title: title.to_string(),
            body: body.to_string(),
            then_quit: false,
        };
    }

    fn save_settings(&mut self) {
        if let Some(rect) = self.ctx.input(|i| i.viewport().outer_rect) {
            self.settings.window_pos = Some([rect.min.x, rect.min.y]);
        }
        self.settings.hours = self.hours.parse().unwrap_or(0);
        self.settings.minutes = self.minutes.parse().unwrap_or(0);
        self.settings.seconds = self.seconds.parse().unwrap_or(0);
        self.settings.action = self.action;
        self.settings.mode = self.mode;
        if let Some((hour, minute)) = self.schedule_input() {
            self.settings.schedule_hour = hour;
            self.settings.schedule_minute = minute;
        }
        store::save_settings(&self.settings);
    }

    fn update_idle_status(&mut self) {
        self.status = if self.missed.is_some() {
            "Missed timer".into()
        } else if self.plan.is_some() {
            "Running".into()
        } else {
            format!("Ready · {}", self.action.verb())
        };
        self.status_color = theme::FG_DIM;
    }

    // -- input parsing -----------------------------------------------------

    fn duration_input(&self) -> Result<u32, String> {
        let hours: u32 = self.hours.trim().parse().unwrap_or(0);
        let minutes: u32 = self.minutes.trim().parse().unwrap_or(0);
        let seconds: u32 = self.seconds.trim().parse().unwrap_or(0);
        let total = hours * 3600 + minutes * 60 + seconds;
        if total == 0 {
            Err("Set a time greater than zero.".into())
        } else if total > model::MAX_DURATION {
            Err("Maximum duration is 99:59:59.".into())
        } else {
            Ok(total)
        }
    }

    fn schedule_input(&self) -> Option<(u32, u32)> {
        let hour: u32 = self.sched_hour.trim().parse().ok()?;
        let minute: u32 = self.sched_min.trim().parse().ok()?;
        (hour <= 23 && minute <= 59).then_some((hour, minute))
    }

    fn write_duration(&mut self, total: u32) {
        let (hours, minutes, seconds) = model::split_duration(total);
        self.hours = hours.to_string();
        self.minutes = minutes.to_string();
        self.seconds = seconds.to_string();
    }

    // -- drawing -----------------------------------------------------------

    fn header(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            moon_mark(ui, 15.0);
            ui.add_space(7.0);
            ui.label(RichText::new("SLEEP TIMER").size(10.5).color(theme::FG_DIM));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(secondary("Options", 11.0)).clicked() {
                    self.modal = Modal::Options;
                }
            });
        });
    }

    fn hero(&mut self, ui: &mut Ui) {
        let hero = self.hero_state();
        ui.vertical_centered(|ui| {
            let mut text = RichText::new(hero.text).size(hero.size).color(hero.color);
            text = if hero.bold {
                text.family(theme::semibold())
            } else {
                text.family(egui::FontFamily::Monospace)
            };
            ui.label(text);
            ui.add_space(1.0);
            ui.label(RichText::new(hero.sub).size(12.0).color(hero.sub_color));
        });
    }

    fn hero_state(&self) -> Hero {
        let now = Utc::now();
        let now_local = Local::now();

        if let Some((until, label)) = &self.os_grace {
            return Hero {
                text: model::format_hms(secs_left(until)),
                size: 44.0,
                bold: false,
                color: theme::DANGER,
                sub: format!("{label} queued · Cancel aborts"),
                sub_color: theme::DANGER,
            };
        }

        if let Some(plan) = &self.missed {
            return Hero {
                text: "MISSED".into(),
                size: 32.0,
                bold: true,
                color: theme::WARN,
                sub: format!(
                    "{} was due at {}",
                    plan.action.label(),
                    model::when_label(plan.ends_at_local(), now_local, false)
                ),
                sub_color: theme::FG_MUTED,
            };
        }

        if let Some(plan) = &self.plan {
            let left = plan.remaining(now);
            let text = model::format_hms(left);
            if plan.is_paused() {
                return Hero {
                    text,
                    size: 44.0,
                    bold: false,
                    color: theme::FG_DIM,
                    sub: "Paused".into(),
                    sub_color: theme::FG_MUTED,
                };
            }
            if plan.in_grace(now) {
                return Hero {
                    text,
                    size: 44.0,
                    bold: false,
                    color: theme::DANGER,
                    sub: format!("{} very soon — Cancel still works", plan.action.verb()),
                    sub_color: theme::DANGER,
                };
            }
            if left <= WARN_SECONDS {
                return Hero {
                    text,
                    size: 44.0,
                    bold: false,
                    color: theme::WARN,
                    sub: format!(
                        "{} — {} left",
                        plan.action.verb(),
                        model::format_compact(left)
                    ),
                    sub_color: theme::WARN,
                };
            }
            return Hero {
                text,
                size: 44.0,
                bold: false,
                color: theme::FG,
                sub: format!(
                    "{} at {}",
                    plan.action.verb(),
                    model::when_label(plan.ends_at_local(), now_local, true)
                ),
                sub_color: theme::FG_MUTED,
            };
        }

        match self.mode {
            Mode::Schedule => match self.schedule_input() {
                Some((hour, minute)) => {
                    let target = model::next_occurrence(hour, minute, now_local);
                    Hero {
                        text: model::format_hms(model::seconds_until(target, now_local) as i64),
                        size: 44.0,
                        bold: false,
                        color: theme::FG,
                        sub: format!(
                            "{} at {}",
                            self.action.verb(),
                            model::when_label(target, now_local, false)
                        ),
                        sub_color: theme::FG_MUTED,
                    }
                }
                None => Hero {
                    text: "--:--:--".into(),
                    size: 44.0,
                    bold: false,
                    color: theme::FG_DIM,
                    sub: "Enter hour 0–23 and minute 0–59".into(),
                    sub_color: theme::FG_MUTED,
                },
            },
            Mode::Countdown => match self.duration_input() {
                Ok(total) => {
                    let ends = now_local + chrono::Duration::seconds(total as i64);
                    Hero {
                        text: model::format_hms(total as i64),
                        size: 44.0,
                        bold: false,
                        color: theme::FG,
                        sub: format!(
                            "{} at {}",
                            self.action.verb(),
                            model::when_label(ends, now_local, true)
                        ),
                        sub_color: theme::FG_MUTED,
                    }
                }
                Err(_) => Hero {
                    text: "00:00:00".into(),
                    size: 44.0,
                    bold: false,
                    color: theme::FG_DIM,
                    sub: String::new(),
                    sub_color: theme::FG_MUTED,
                },
            },
        }
    }

    fn progress(&mut self, ui: &mut Ui) {
        let now = Utc::now();
        let (fraction, color) = match (&self.os_grace, &self.plan) {
            (Some(_), _) => (1.0, theme::DANGER),
            (None, Some(plan)) => {
                let color = if plan.in_grace(now) {
                    theme::DANGER
                } else if plan.remaining(now) <= WARN_SECONDS {
                    theme::WARN
                } else {
                    theme::ACCENT
                };
                (plan.progress(now), color)
            }
            (None, None) => (0.0, theme::ACCENT),
        };

        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 4.0), Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(2), theme::BG_BUTTON);
        if fraction > 0.0 {
            let filled = Rect::from_min_size(
                rect.min,
                Vec2::new(rect.width() * fraction.clamp(0.0, 1.0), rect.height()),
            );
            painter.rect_filled(filled, CornerRadius::same(2), color);
        }
    }

    fn setup(&mut self, ui: &mut Ui) {
        let enabled = self.plan.is_none() && self.os_grace.is_none();

        ui.add_enabled_ui(enabled, |ui| {
            if !enabled {
                ui.set_opacity(0.45);
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let width = (ui.available_width() - 6.0) / 2.0;
                for (mode, label) in [(Mode::Countdown, "Countdown"), (Mode::Schedule, "At clock time")] {
                    let selected = self.mode == mode;
                    let mut text = RichText::new(label).size(12.0);
                    text = if selected {
                        text.color(theme::FG)
                    } else {
                        text.color(theme::FG_MUTED)
                    };
                    let button = egui::Button::new(text)
                        .fill(if selected { theme::ACCENT_DEEP } else { theme::BG_BUTTON })
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(width, 32.0));
                    if ui.add(button).clicked() {
                        self.mode = mode;
                    }
                }
            });

            ui.add_space(10.0);
            self.time_inputs(ui);
            ui.add_space(10.0);
            self.chips(ui);
            ui.add_space(18.0);

            ui.label(RichText::new("WHEN TIME IS UP").size(9.0).color(theme::FG_DIM));
            ui.add_space(6.0);
            self.action_cards(ui);
        });
    }

    fn time_inputs(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            match self.mode {
                Mode::Countdown => {
                    let width = (ui.available_width() - 12.0) / 3.0;
                    let fields: [(&mut String, &str); 3] = [
                        (&mut self.hours, "HOURS"),
                        (&mut self.minutes, "MINUTES"),
                        (&mut self.seconds, "SECONDS"),
                    ];
                    for (value, label) in fields {
                        time_cell(ui, value, label, width);
                    }
                }
                Mode::Schedule => {
                    let fields: [(&mut String, &str); 2] = [
                        (&mut self.sched_hour, "HOUR"),
                        (&mut self.sched_min, "MINUTE"),
                    ];
                    for (value, label) in fields {
                        time_cell(ui, value, label, 70.0);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new("24-hour · tomorrow if passed")
                                .size(10.0)
                                .color(theme::FG_DIM),
                        );
                    });
                }
            }
        });
    }

    fn chips(&mut self, ui: &mut Ui) {
        let count = match self.mode {
            Mode::Countdown => PRESETS.len(),
            Mode::Schedule => QUICK_TIMES.len(),
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let width = (ui.available_width() - 4.0 * (count as f32 - 1.0)) / count as f32;
            match self.mode {
                Mode::Countdown => {
                    for (label, hours, minutes) in PRESETS {
                        if ui
                            .add(secondary(label, 11.0).min_size(Vec2::new(width, 28.0)))
                            .clicked()
                        {
                            self.hours = hours.to_string();
                            self.minutes = minutes.to_string();
                            self.seconds = "0".into();
                        }
                    }
                }
                Mode::Schedule => {
                    for (label, fixed) in QUICK_TIMES {
                        if ui
                            .add(secondary(label, 11.0).min_size(Vec2::new(width, 28.0)))
                            .clicked()
                        {
                            let (hour, minute) = match fixed {
                                Some(pair) => pair,
                                None => {
                                    let plus = Local::now()
                                        + chrono::Duration::minutes(if label == "+1h" { 60 } else { 120 });
                                    (plus.hour(), plus.minute())
                                }
                            };
                            self.sched_hour = format!("{hour:02}");
                            self.sched_min = format!("{minute:02}");
                        }
                    }
                }
            }
        });
    }

    fn action_cards(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let width = (ui.available_width() - 24.0) / 5.0;
            for action in Action::ALL {
                let enabled = action != Action::Hibernate || self.hibernate_ok;
                let response = action_card(
                    ui,
                    Vec2::new(width, 62.0),
                    action,
                    self.action == action,
                    enabled,
                );
                if response.clicked() {
                    self.action = action;
                }
            }
        });
    }

    fn missed_panel(&mut self, ui: &mut Ui) {
        let Some(plan) = self.missed.clone() else { return };
        Frame::NONE
            .fill(theme::WARN_BG)
            .stroke(Stroke::new(1.0, theme::WARN))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("A timer was missed")
                        .size(14.0)
                        .family(theme::semibold())
                        .color(theme::WARN),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!(
                        "{} was due at {}. Sleep Timer was not running, so nothing happened.",
                        plan.action.label(),
                        model::when_label(plan.ends_at_local(), Local::now(), false)
                    ))
                    .size(11.5)
                    .color(theme::FG_MUTED),
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let width = (ui.available_width() - 8.0) / 2.0;
                    if ui
                        .add(primary("Run now").min_size(Vec2::new(width, 36.0)))
                        .clicked()
                    {
                        let plan = self.missed.take().unwrap();
                        let ctx = self.ctx.clone();
                        self.fire(&ctx, plan);
                    }
                    if ui
                        .add(secondary("Dismiss", 12.0).min_size(Vec2::new(width, 36.0)))
                        .clicked()
                    {
                        self.missed = None;
                        store::save_plan(None);
                        self.update_idle_status();
                    }
                });
            });
    }

    fn controls(&mut self, ui: &mut Ui) {
        let now = Utc::now();
        let running = self.plan.is_some() || self.os_grace.is_some();
        if !running {
            if ui
                .add(primary("Start").min_size(Vec2::new(ui.available_width(), 42.0)))
                .clicked()
            {
                self.request_start();
            }
            return;
        }

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let width = (ui.available_width() - 12.0) / 3.0;
            let paused = self.plan.as_ref().is_some_and(Plan::is_paused);
            let frozen = self.os_grace.is_some()
                || self.plan.as_ref().is_some_and(|p| p.in_grace(now));
            if ui
                .add_enabled(
                    !frozen,
                    secondary(if paused { "Resume" } else { "Pause" }, 12.5)
                        .min_size(Vec2::new(width, 40.0)),
                )
                .clicked()
            {
                self.toggle_pause();
            }
            if ui
                .add_enabled(
                    !frozen,
                    secondary("+5 min", 12.5).min_size(Vec2::new(width, 40.0)),
                )
                .clicked()
            {
                self.extend(300);
            }
            if ui
                .add(danger("Cancel").min_size(Vec2::new(width, 40.0)))
                .clicked()
            {
                self.cancel();
            }
        });
    }

    fn status_line(&mut self, ui: &mut Ui) {
        ui.label(RichText::new(&self.status).size(11.0).color(self.status_color));
    }

    fn footer(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let hint = if self.plan.is_some() || self.os_grace.is_some() {
                "Space pauses · Esc cancels"
            } else {
                "Enter starts"
            };
            ui.label(RichText::new(hint).size(10.0).color(theme::FG_DIM));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(concat!("v", env!("CARGO_PKG_VERSION")))
                        .size(10.0)
                        .color(theme::FG_DIM),
                );
            });
        });
    }

    // -- dialogs -----------------------------------------------------------

    fn dialogs(&mut self, ctx: &egui::Context) {
        match self.modal.clone() {
            Modal::None => {}
            Modal::Options => self.options_dialog(ctx),
            Modal::Quit => self.quit_dialog(ctx),
            Modal::Soon { .. } => self.soon_dialog(ctx),
            Modal::Confirm { .. } => self.confirm_dialog(ctx),
            Modal::Alert { .. } => self.alert_dialog(ctx),
        }
    }

    fn options_dialog(&mut self, ctx: &egui::Context) {
        let mut changed = false;
        let mut close = false;
        let response = egui::Modal::new(egui::Id::unique("options")).show(ctx, |ui| {
            ui.set_width(330.0);
            ui.label(
                RichText::new("Options")
                    .size(16.0)
                    .family(theme::semibold())
                    .color(theme::FG),
            );
            ui.add_space(12.0);
            changed |= toggle(ui, "Always on top", &mut self.settings.always_on_top);
            changed |= toggle(ui, "Close to tray", &mut self.settings.close_to_tray);
            changed |= toggle(ui, "Start minimized", &mut self.settings.start_minimized);
            changed |= toggle(
                ui,
                "Keep PC awake while waiting",
                &mut self.settings.prevent_sleep_while_waiting,
            );
            changed |= toggle(
                ui,
                "Force close apps on shutdown/restart",
                &mut self.settings.force_close_apps,
            );
            changed |= toggle(ui, "Warning sounds", &mut self.settings.sound_enabled);
            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    "Force close adds /f to shutdown and restart: Windows won't wait for \
                     unsaved work. Off is safer.",
                )
                .size(10.0)
                .color(theme::FG_DIM),
            );
            ui.add_space(14.0);
            if ui
                .add(secondary("Done", 12.5).min_size(Vec2::new(ui.available_width(), 34.0)))
                .clicked()
            {
                close = true;
            }
        });

        if changed {
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                if self.settings.always_on_top {
                    egui::WindowLevel::AlwaysOnTop
                } else {
                    egui::WindowLevel::Normal
                },
            ));
            self.keep_awake(self.plan.is_some());
            self.save_settings();
        }
        if close || response.should_close() {
            self.modal = Modal::None;
        }
    }

    fn quit_dialog(&mut self, ctx: &egui::Context) {
        let mut close = false;
        let mut quit = false;
        let response = egui::Modal::new(egui::Id::unique("quit")).show(ctx, |ui| {
            ui.set_width(330.0);
            ui.label(
                RichText::new("Timer still running")
                    .size(16.0)
                    .family(theme::semibold())
                    .color(theme::FG),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new("A timer is still running. Quit and cancel it?")
                    .size(12.0)
                    .color(theme::FG_MUTED),
            );
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let width = (ui.available_width() - 8.0) / 2.0;
                if ui
                    .add(secondary("Keep running", 12.5).min_size(Vec2::new(width, 36.0)))
                    .clicked()
                {
                    close = true;
                }
                if ui
                    .add(danger("Quit and cancel").min_size(Vec2::new(width, 36.0)))
                    .clicked()
                {
                    quit = true;
                }
            });
        });

        if quit {
            self.cancel();
            self.quit(ctx);
        } else if close || response.should_close() {
            self.modal = Modal::None;
        }
    }

    fn soon_dialog(&mut self, ctx: &egui::Context) {
        let Modal::Soon { pending, summary } = self.modal.clone() else {
            return;
        };
        let mut next = false;
        let mut close = false;
        let response = egui::Modal::new(egui::Id::unique("soon")).show(ctx, |ui| {
            ui.set_width(320.0);
            ui.label(
                RichText::new("Very short timer")
                    .size(16.0)
                    .family(theme::semibold())
                    .color(theme::WARN),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new(format!(
                    "That is only {}s away. Start anyway?",
                    pending.total
                ))
                .size(12.0)
                .color(theme::FG_MUTED),
            );
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let width = (ui.available_width() - 8.0) / 2.0;
                if ui
                    .add(secondary("Cancel", 12.5).min_size(Vec2::new(width, 36.0)))
                    .clicked()
                {
                    close = true;
                }
                if ui
                    .add(primary("Continue").min_size(Vec2::new(width, 36.0)))
                    .clicked()
                {
                    next = true;
                }
            });
        });

        if next {
            self.modal = Modal::Confirm { pending, summary };
        } else if close || response.should_close() {
            self.modal = Modal::None;
        }
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Modal::Confirm { pending, summary } = self.modal.clone() else {
            return;
        };
        let mut start = false;
        let mut close = false;
        let response = egui::Modal::new(egui::Id::unique("confirm")).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.label(
                RichText::new("Confirm timer")
                    .size(16.0)
                    .family(theme::semibold())
                    .color(theme::FG),
            );
            ui.add_space(8.0);
            ui.label(RichText::new(&summary).size(12.0).color(theme::FG_MUTED));
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let width = (ui.available_width() - 8.0) / 2.0;
                if ui
                    .add(secondary("Cancel", 12.5).min_size(Vec2::new(width, 36.0)))
                    .clicked()
                {
                    close = true;
                }
                if ui
                    .add(primary("Start").min_size(Vec2::new(width, 36.0)))
                    .clicked()
                {
                    start = true;
                }
            });
        });

        if start {
            self.commit_start(pending);
        } else if close || response.should_close() {
            self.modal = Modal::None;
        }
    }

    fn alert_dialog(&mut self, ctx: &egui::Context) {
        let Modal::Alert {
            title,
            body,
            then_quit,
        } = self.modal.clone()
        else {
            return;
        };
        let mut close = false;
        let response = egui::Modal::new(egui::Id::unique("alert")).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.label(
                RichText::new(&title)
                    .size(16.0)
                    .family(theme::semibold())
                    .color(theme::DANGER),
            );
            ui.add_space(8.0);
            ui.label(RichText::new(&body).size(12.0).color(theme::FG_MUTED));
            ui.add_space(16.0);
            if ui
                .add(secondary("OK", 12.5).min_size(Vec2::new(ui.available_width(), 34.0)))
                .clicked()
            {
                close = true;
            }
        });

        if close || response.should_close() {
            self.modal = Modal::None;
            if then_quit {
                self.quit(ctx);
            }
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if !matches!(self.modal, Modal::None) {
            return;
        }
        let typing = ctx.memory(|m| m.focused().is_some());
        let (enter, escape, space, quit) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::Space),
                i.modifiers.ctrl && i.key_pressed(egui::Key::Q),
            )
        });

        if quit {
            self.request_quit(ctx);
        } else if escape {
            self.cancel();
        } else if enter && !typing {
            self.request_start();
        } else if space && !typing && self.plan.is_some() {
            self.toggle_pause();
        }
    }
}

impl eframe::App for SleepTimer {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.tick(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        if self.first_frame {
            self.first_frame = false;
            win::apply_dark_titlebar();
            if self.settings.always_on_top {
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                        egui::WindowLevel::AlwaysOnTop,
                    ));
            }
        }

        self.shortcuts(ui.ctx());
        egui::CentralPanel::default_margins()
            .frame(
                Frame::NONE
                    .fill(theme::BG)
                    .inner_margin(Margin::symmetric(20, 16)),
            )
            .show(ui, |ui| {
                self.header(ui);
                ui.add_space(14.0);
                self.hero(ui);
                ui.add_space(10.0);
                self.progress(ui);
                ui.add_space(18.0);
                if self.missed.is_some() {
                    self.missed_panel(ui);
                } else {
                    self.setup(ui);
                }
                ui.add_space(18.0);
                self.controls(ui);
                ui.add_space(8.0);
                self.status_line(ui);
                ui.add_space(6.0);
                self.footer(ui);
            });

        let ctx = ui.ctx().clone();
        self.dialogs(&ctx);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::BG.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_settings();
        self.keep_awake(false);
        store::log("exit");
    }
}

// -- widgets ---------------------------------------------------------------

fn secondary(text: &str, size: f32) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_owned()).size(size).color(theme::FG))
        .fill(theme::BG_BUTTON)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(8))
}

fn primary(text: &str) -> egui::Button<'static> {
    egui::Button::new(
        RichText::new(text.to_owned())
            .size(14.0)
            .family(theme::semibold())
            .color(theme::ON_ACCENT),
    )
    .fill(theme::ACCENT)
    .stroke(Stroke::NONE)
    .corner_radius(CornerRadius::same(10))
}

fn danger(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_owned()).size(12.5).color(theme::DANGER))
        .fill(theme::DANGER_BG)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(8))
}

fn time_cell(ui: &mut Ui, value: &mut String, label: &str, width: f32) {
    ui.vertical(|ui| {
        let response = ui.add_sized(
            [width, 40.0],
            egui::TextEdit::singleline(value)
                .align(Align2::CENTER_CENTER)
                .char_limit(2)
                .font(FontId::proportional(16.0))
                .margin(Margin::symmetric(4, 8)),
        );
        if response.changed() {
            *value = digits(value);
        }
        ui.add_space(3.0);
        let label = ui.label(RichText::new(label).size(9.0).color(theme::FG_DIM));
        response.labelled_by(label.id);
    });
}

fn action_card(
    ui: &mut Ui,
    size: Vec2,
    action: Action,
    selected: bool,
    enabled: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        size,
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let hovered = enabled && response.hovered();
    let fill = if selected {
        theme::ACCENT_DEEP
    } else if hovered {
        theme::BG_BUTTON_HOVER
    } else {
        theme::BG_CARD
    };
    let stroke = if selected {
        Stroke::new(1.0, theme::ACCENT)
    } else {
        Stroke::new(1.0, theme::BORDER)
    };
    let fg = if !enabled {
        theme::FG_DIM.gamma_multiply(0.55)
    } else if selected {
        theme::FG
    } else {
        theme::FG_MUTED
    };

    let painter = ui.painter();
    painter.rect(rect, CornerRadius::same(10), fill, stroke, StrokeKind::Inside);
    let icon = Rect::from_center_size(rect.center() - Vec2::new(0.0, 9.0), Vec2::splat(22.0));
    draw_action_icon(painter, icon, action, fg, fill);
    painter.text(
        rect.center() + Vec2::new(0.0, 18.0),
        Align2::CENTER_CENTER,
        action.label(),
        FontId::proportional(10.0),
        fg,
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::Button,
            enabled,
            selected,
            action.label(),
        )
    });
    response
}

fn draw_action_icon(
    painter: &egui::Painter,
    rect: Rect,
    action: Action,
    fg: Color32,
    bg: Color32,
) {
    let center = rect.center();
    let radius = rect.width() * 0.5;
    let stroke = Stroke::new(1.6, fg);

    match action {
        Action::Shutdown => {
            arc(painter, center, radius * 0.78, 300.0, 600.0, stroke);
            painter.line_segment(
                [
                    center + Vec2::new(0.0, -radius),
                    center + Vec2::new(0.0, -radius * 0.15),
                ],
                stroke,
            );
        }
        Action::Restart => {
            let r = radius * 0.78;
            arc(painter, center, r, 300.0, 610.0, stroke);
            let (sin, cos) = 610f32.to_radians().sin_cos();
            let tip = center + Vec2::new(cos * (r + 1.0), sin * (r + 1.0));
            let tangent = Vec2::new(-sin, cos);
            let normal = Vec2::new(cos, sin);
            let base = tip - tangent;
            painter.add(egui::Shape::convex_polygon(
                vec![
                    tip + tangent * 4.5,
                    base + normal * 4.0,
                    base - normal * 4.0,
                ],
                fg,
                Stroke::NONE,
            ));
        }
        Action::Sleep => {
            painter.circle_filled(center, radius * 0.85, fg);
            painter.circle_filled(
                center + Vec2::new(radius * 0.44, -radius * 0.3),
                radius * 0.78,
                bg,
            );
        }
        Action::Hibernate => {
            for step in 0..3 {
                let angle = step as f32 * std::f32::consts::PI / 3.0;
                let (sin, cos) = angle.sin_cos();
                let delta = Vec2::new(cos, sin) * radius * 0.92;
                painter.line_segment([center - delta, center + delta], stroke);
            }
        }
        Action::Lock => {
            let body = Rect::from_center_size(
                center + Vec2::new(0.0, radius * 0.3),
                Vec2::new(radius * 1.2, radius * 0.95),
            );
            painter.rect_filled(body, CornerRadius::same(3), fg);
            arc(
                painter,
                center + Vec2::new(0.0, radius * 0.02),
                radius * 0.46,
                180.0,
                360.0,
                stroke,
            );
        }
    }
}

fn arc(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    from_deg: f32,
    to_deg: f32,
    stroke: Stroke,
) {
    const STEPS: usize = 32;
    let points: Vec<Pos2> = (0..=STEPS)
        .map(|step| {
            let angle =
                (from_deg + (to_deg - from_deg) * step as f32 / STEPS as f32).to_radians();
            center + Vec2::new(angle.cos() * radius, angle.sin() * radius)
        })
        .collect();
    painter.add(egui::Shape::line(points, stroke));
}

fn moon_mark(ui: &mut Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let center = rect.center();
    let radius = size * 0.5;
    ui.painter().circle_filled(center, radius, theme::ACCENT);
    ui.painter().circle_filled(
        center + Vec2::new(radius * 0.46, -radius * 0.34),
        radius * 0.92,
        theme::BG,
    );
}

fn toggle(ui: &mut Ui, text: &str, value: &mut bool) -> bool {
    let before = *value;
    ui.checkbox(value, RichText::new(text).size(12.0).color(theme::FG_MUTED));
    *value != before
}

fn show_window(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
}

fn secs_left(until: &Instant) -> i64 {
    let left = until.saturating_duration_since(Instant::now());
    (left.as_millis().div_ceil(1000)) as i64
}

fn digits(raw: &str) -> String {
    raw.chars().filter(char::is_ascii_digit).take(2).collect()
}

use chrono::Timelike;
