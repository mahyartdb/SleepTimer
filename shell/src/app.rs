//! The window: renders core snapshots, sends commands. Zero timer truth
//! lives here.

use std::time::Duration;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Frame, Layout, Margin, RichText, Sense,
    Stroke, StrokeKind, Ui, Vec2,
};
use sleep_timer_core::{Action, Clock, Core, Effect, Event, Kind, Plan, Settings, State};
use sleep_timer_platform::clock::WinClock;
use sleep_timer_platform::commands::UiCmd;
use sleep_timer_platform::timer_thread::TimerShared;
use sleep_timer_platform::{audit, ipc, persistence};

use crate::theme;
use crate::tray::{self, Tray, TrayCmd};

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

/// Set by the toast's Abort button; drained by the pump each frame.
static GRACE_ABORT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Which input mode the idle UI shows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Countdown,
    Schedule,
    MediaEnd,
}

/// Hard cap for the media-end trigger: it always terminates.
const MEDIA_CAP_MS: i64 = 6 * 3600 * 1000;
/// How long audio (or paused media) must stay quiet to count as ended.
const MEDIA_QUIET_MS: i64 = 90_000;

#[derive(Clone)]
enum Modal {
    None,
    Options,
    Quit,
    Confirm { plan: Plan, summary: String },
    Alert { title: String, body: String },
}

pub struct SleepTimerApp {
    ctx: egui::Context,
    core: Core,
    settings: Settings,
    timer: std::sync::Arc<TimerShared>,
    events_rx: std::sync::mpsc::Receiver<Queued>,
    events_tx: std::sync::Arc<PokeChannel>,
    media_watch: Option<sleep_timer_platform::media::MediaWatch>,
    media_watch_gen: u64,
    media_watch_deadline: i64,
    keep_awake_held: bool,
    ui_rx: std::sync::mpsc::Receiver<UiCmd>,
    /// Sleep-refusal watchdog: when set, we expect PBT_APMSUSPEND by then.
    suspend_expected_by: Option<std::time::Instant>,

    // Idle inputs (dumb strings; core validates on Arm).
    hours: String,
    minutes: String,
    seconds: String,
    sched_hour: String,
    sched_min: String,
    action: Action,
    mode: Mode,

    tray: Option<Tray>,
    modal: Modal,
    quitting: bool,
    first_frame: bool,
    title: String,
    status: String,
    beeped_for: i64,
    os_grace_until: Option<std::time::Instant>,
    os_grace_label: String,
    /// In-flight volume fade; snapshot restores on cancel/extend.
    fade: Option<(
        sleep_timer_platform::audio::Fader,
        sleep_timer_platform::audio::VolumeSnapshot,
    )>,
}

impl SleepTimerApp {
    pub fn new(cc: &eframe::CreationContext<'_>, settings: Settings, start_hidden: bool) -> Self {
        theme::install(&cc.egui_ctx);
        cc.egui_ctx.enable_accesskit();
        sleep_timer_platform::toast::init();

        // The egui pump only runs during repaints, and an idle app does
        // not repaint. Core events arrive on this channel; poke a repaint
        // with each send so the pump always drains it.
        let timer = TimerShared::new();
        let (tx, rx) = poke_channel(cc.egui_ctx.clone());
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let poke = std::sync::Arc::new(tx);
        sleep_timer_platform::timer_thread::spawn(std::sync::Arc::clone(&timer), WinClock, {
            let poke = std::sync::Arc::clone(&poke);
            move |event| poke.send(Queued::Core(event))
        });
        sleep_timer_platform::power_events::spawn(
            {
                let poke = std::sync::Arc::clone(&poke);
                move |event| poke.send(Queued::Core(event))
            },
            ui_tx.clone(),
        );

        // Pipe IPC server: CLI verbs and second-instance handoffs land in
        // the same UiCmd queue as tray and hotkeys. Each arrival pokes a
        // repaint so an idle (non-repainting) app still drains the queue.
        let ipc_tx = ui_tx;
        let ipc_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let stop = std::sync::Arc::clone(&ipc_stop);
            let poke = cc.egui_ctx.clone();
            std::mem::forget(sleep_timer_platform::ipc::serve(stop, move |cmd| {
                let mapped = match cmd {
                    ipc::Command::Show => UiCmd::Show,
                    ipc::Command::Cancel => UiCmd::Cancel,
                    ipc::Command::PauseToggle => UiCmd::PauseToggle,
                    ipc::Command::Quit => UiCmd::Quit,
                };
                let _ = ipc_tx.send(mapped);
                poke.request_repaint();
            }));
        }

        let mut core = Core::new();
        let mut startup_effects = Vec::new();

        // Launch reconcile: the journal decides what we owe the user.
        if let Some(journal) = persistence::load_journal() {
            audit::log(
                "reconcile",
                &format!("phase={:?} deadline={}", journal.phase, journal.deadline),
            );
            startup_effects.extend(core.handle(&WinClock, Event::LaunchReconcile(journal)));
        } else {
            // No journal file: write a clean one so state is explicit.
            startup_effects.extend(core.handle(
                &WinClock,
                Event::LaunchReconcile(sleep_timer_core::Journal::clean(None)),
            ));
        }

        let tray = Tray::new();
        if let Some(_tray) = &tray {
            Tray::install_handler(cc.egui_ctx.clone());
        }

        let status = match core.state() {
            State::Missed => "Missed timer".to_owned(),
            State::Armed => "Running".to_owned(),
            State::Paused => "Paused".to_owned(),
            _ => "Ready".to_owned(),
        };

        let mut app = Self {
            ctx: cc.egui_ctx.clone(),
            core,
            hours: settings.hours.to_string(),
            minutes: settings.minutes.to_string(),
            seconds: settings.seconds.to_string(),
            sched_hour: "23".to_owned(),
            sched_min: "30".to_owned(),
            action: settings.action,
            mode: Mode::Countdown,
            tray,
            modal: Modal::None,
            quitting: false,
            first_frame: true,
            title: String::new(),
            status,
            beeped_for: i64::MAX,
            os_grace_until: None,
            os_grace_label: String::new(),
            fade: None,
            settings,
            timer,
            events_rx: rx,
            events_tx: poke,
            media_watch: None,
            media_watch_gen: 0,
            media_watch_deadline: 0,
            keep_awake_held: false,
            ui_rx,
            suspend_expected_by: None,
        };
        if start_hidden && app.tray.is_some() {
            // Window was created invisible; keep it that way until shown.
            app.ctx
                .send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        // Settings don't carry schedule fields in v3 core Settings; seed
        // the schedule inputs from now+1h so they're never empty.
        let plus = chrono_like_plus_minutes(60);
        app.sched_hour = format!("{:02}", plus.0);
        app.sched_min = format!("{:02}", plus.1);
        app.run_effects(&mut startup_effects);
        app
    }

    // -- core plumbing ----------------------------------------------------

    fn send(&mut self, event: Event) {
        let clock = WinClock;
        let mut effects = self.core.handle(&clock, event);
        self.run_effects(&mut effects);
    }

    fn run_effects(&mut self, effects: &mut Vec<Effect>) {
        for effect in effects.drain(..) {
            match effect {
                Effect::PersistJournal => {
                    if let Some(j) = self.core.journal() {
                        persistence::save_journal(j);
                    }
                }
                Effect::RearmTimer {
                    deadline_ms,
                    is_wall,
                } => {
                    self.timer.arm(deadline_ms, is_wall);
                }
                Effect::StopTimer => self.timer.disarm(),
                Effect::Execute { action } => self.execute(action),
                Effect::Beep { remaining_secs } => {
                    if remaining_secs != self.beeped_for
                        && [60, 30, 10, 5, 4, 3, 2, 1].contains(&remaining_secs)
                    {
                        self.beeped_for = remaining_secs;
                        sleep_timer_platform::beep();
                    }
                }
                Effect::NotifySleepRefused => {
                    self.status = "Windows refused the action".to_owned();
                    self.show_alert(
                        "Action not confirmed",
                        "Windows did not go to sleep.\nA media app or power policy may be \
                         blocking it — the timer stood down instead of pretending.",
                    );
                }
                Effect::NotifyPlanMissed => {
                    self.status = "Missed timer".to_owned();
                    sleep_timer_platform::toast::show_with_abort(
                        "A timer was missed",
                        "The deadline passed while this PC was off or asleep. \
                         Open Sleep Timer to run it now or dismiss.",
                        || {},
                    );
                }
                Effect::NotifyFired(action) => {
                    self.status = format!("{} triggered", action.label());
                }
                Effect::NotifyCancelled => {
                    self.status = "Cancelled · PC will stay on".to_owned();
                }
                Effect::Quit => {}
            }
        }
        if let Some(tray) = &self.tray {
            tray.set_active(self.core.state().is_busy());
        }
        self.sync_runtime();
    }

    fn sync_runtime(&mut self) {
        self.sync_keep_awake();
        self.sync_media_watch();
    }

    fn release_keep_awake(&mut self) {
        if self.keep_awake_held {
            sleep_timer_platform::power::keep_awake(false);
            self.keep_awake_held = false;
        }
    }

    fn sync_keep_awake(&mut self) {
        let want = self.settings.prevent_sleep_while_waiting
            && matches!(
                self.core.state(),
                State::Armed | State::Paused | State::Grace
            );
        if want && !self.keep_awake_held {
            sleep_timer_platform::power::keep_awake(true);
            self.keep_awake_held = true;
        } else if !want {
            self.release_keep_awake();
        }
    }

    fn sync_media_watch(&mut self) {
        let wanted = match (self.core.state(), self.core.plan()) {
            (State::Armed, Some(plan)) if plan.media_end => Some(plan.deadline_of()),
            _ => None,
        };
        let Some(deadline) = wanted else {
            self.kill_media_watch();
            return;
        };
        if self.media_watch.is_some() && self.media_watch_deadline == deadline {
            return;
        }
        self.kill_media_watch();
        let remaining = self
            .core
            .plan()
            .map(|p| p.remaining_ms(&WinClock))
            .unwrap_or(0);
        if remaining <= 0 {
            return;
        }
        self.media_watch_gen = self.media_watch_gen.wrapping_add(1);
        let generation = self.media_watch_gen;
        let tx = self.events_tx.clone();
        let emit = move |_event: Event| tx.send(Queued::Media(generation));
        self.media_watch_deadline = deadline;
        self.media_watch =
            Some(sleep_timer_platform::media::spawn(remaining, MEDIA_QUIET_MS, emit));
        audit::log("media_watch_started", &format!("cap_ms={remaining}"));
    }

    fn execute(&mut self, action: Action) {
        audit::log(
            "execute",
            &format!("{action:?} force={}", self.settings.force_close_apps),
        );
        // The fade did its job — leave the volume low (the machine is
        // about to sleep) and drop the state.
        self.fade = None;
        // Keep-awake is per-thread on this UI thread; release before the
        // machine suspends.
        self.release_keep_awake();
        match sleep_timer_platform::power::execute(action, self.settings.force_close_apps) {
            Ok(()) => match action {
                Action::Shutdown | Action::Restart => {
                    // OS grace: InitiateSystemShutdownExW gave us a 60s
                    // abortable window. Keep Cancel armed, and put an
                    // Abort toast in Action Center for when the window
                    // is buried under a fullscreen app.
                    self.os_grace_until = Some(std::time::Instant::now() + Duration::from_secs(60));
                    self.os_grace_label = action.label().to_owned();
                    self.status = format!("{} queued · Cancel aborts (60s)", action.label());
                    self.ctx
                        .send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    let ctx = self.ctx.clone();
                    sleep_timer_platform::toast::show_with_abort(
                        &format!("{} queued", action.label()),
                        "The PC will power down in 60 seconds. Click Abort \
                         (or Cancel in the app) to stop it.",
                        move || {
                            // WinRT thread: route through the UiCmd queue.
                            ctx.request_repaint();
                            GRACE_ABORT.store(true, std::sync::atomic::Ordering::SeqCst);
                        },
                    );
                }
                Action::Sleep | Action::Hibernate => {
                    // The suspend IS the confirmation — but it must
                    // actually arrive. Arm the 5s watchdog; a driver veto
                    // or Away-Mode app blocks the suspend silently.
                    self.suspend_expected_by =
                        Some(std::time::Instant::now() + Duration::from_secs(5));
                }
                Action::Lock => {
                    // Lock has no suspend to observe; done immediately.
                    self.send(Event::Executed);
                }
            },
            Err(message) => {
                audit::log("action_failed", &message);
                self.send(Event::ActionFailed(message.clone()));
                self.show_alert("Action failed", &message);
            }
        }
    }

    // -- intents ------------------------------------------------------------

    fn request_start(&mut self) {
        if self.core.state().is_busy() || self.os_grace_until.is_some() {
            return;
        }
        let mut action = self.action;
        if action == Action::Hibernate && !sleep_timer_platform::power::hibernate_available() {
            self.show_alert(
                "Hibernate unavailable",
                "Hibernate looks disabled on this PC.\n\nTry Sleep instead, or run as \
                 Administrator:\npowercfg /hibernate on",
            );
            return;
        }
        // Battery guard: a gentle "sleep" on a dying battery ends in hard
        // power-off anyway — swap to hibernate below the threshold.
        if action == Action::Sleep
            && self.settings.battery_hibernate_below > 0
            && let Some(battery) = sleep_timer_platform::power::battery_state()
            && !battery.on_ac
            && battery.percent <= self.settings.battery_hibernate_below
        {
            audit::log(
                "battery_guard",
                &format!("sleep→hibernate at {}%", battery.percent),
            );
            action = Action::Hibernate;
        }
        let plan = match self.mode {
            Mode::Countdown => match self.duration_input() {
                Ok(total_ms) => {
                    let clock = WinClock;
                    Plan::after(clock.mono_ms(), total_ms, action)
                }
                Err(message) => {
                    self.show_alert("Invalid time", &message);
                    return;
                }
            },
            Mode::Schedule => match self.schedule_input() {
                Some(epoch_ms) => Plan::at(epoch_ms, action),
                None => {
                    self.show_alert("Invalid time", "Use hour 0–23 and minute 0–59.");
                    return;
                }
            },
            Mode::MediaEnd => {
                // Deadline is whatever the media watcher decides; the hard
                // cap bounds the wait. The plan's unbiased deadline is the
                // cap; the watcher fires earlier when the track ends.
                let clock = WinClock;
                Plan::after(clock.mono_ms(), MEDIA_CAP_MS, action).with_media_end()
            }
        }
        .with_policy(self.missed_policy_for());
        let summary = self.confirm_summary(&plan);
        self.modal = Modal::Confirm { plan, summary };
    }

    /// What a resume does when the deadline passed while suspended.
    /// The user picks in Options; FireLate is gated to non-destructive
    /// actions — a shutdown the instant the lid opens is a bug, not a
    /// feature, so destructive actions always fall back to NotifyOnly.
    fn missed_policy_for(&self) -> sleep_timer_core::MissedPolicy {
        match self.settings.missed_policy {
            sleep_timer_core::MissedPolicy::FireLate if self.action.irreversible_at_execute() => {
                sleep_timer_core::MissedPolicy::NotifyOnly
            }
            other => other,
        }
    }

    fn confirm_summary(&self, plan: &Plan) -> String {
        let verb = plan.action.verb();
        let clock = WinClock;
        let mut summary = match plan.kind {
            Kind::At { epoch_ms } => format!(
                "Your PC will {verb} at {} (in {}).",
                when_label(epoch_ms, clock.wall_ms()),
                format_hms((epoch_ms - clock.wall_ms()).div_euclid(1000).max(0)),
            ),
            Kind::After { .. } if self.mode == Mode::MediaEnd => {
                format!("Your PC will {verb} when the current media ends (within 6h).")
            }
            Kind::After { .. } => format!(
                "Your PC will {verb} in {}.",
                format_hms(plan.remaining_ms(&clock) / 1000),
            ),
        };
        if plan.action.irreversible_at_execute() {
            summary.push_str(if self.settings.force_close_apps {
                "\n\nForce-close is ON: unsaved work will be lost!"
            } else {
                "\n\nUnsaved work will be lost!"
            });
        }
        summary
    }

    fn commit_start(&mut self, plan: Plan) {
        self.modal = Modal::None;
        self.beeped_for = i64::MAX;
        // Persist the input fields for next launch.
        self.save_inputs();
        self.send(Event::Arm(plan));
        self.status = "Running".to_owned();
        audit::log(
            "armed",
            &format!("{:?}", self.core.plan().map(|p| p.action)),
        );
    }

    fn save_inputs(&mut self) {
        self.settings.hours = self.hours.trim().parse().unwrap_or(0);
        self.settings.minutes = self.minutes.trim().parse().unwrap_or(0);
        self.settings.seconds = self.seconds.trim().parse().unwrap_or(0);
        self.settings.action = self.action;
        persistence::save_settings(&self.settings);
    }

    fn cancel(&mut self) {
        let in_os_grace = self.os_grace_until.is_some();
        self.kill_media_watch();
        if in_os_grace {
            if sleep_timer_platform::power::abort_shutdown() {
                audit::log("os_abort", "");
                self.os_grace_until = None;
                self.status = "Cancelled · PC will stay on".to_owned();
                // The core is stuck in Executing (the OS call already
                // ran and Cancel is a no-op there); only Executed can
                // release it so new timers can be armed.
                self.send(Event::Executed);
            } else {
                self.status = "Could not abort — action may already be running".to_owned();
            }
            self.restore_fade();
            return;
        }
        if self.core.state().is_busy() || self.core.state() == State::Missed {
            self.send(Event::Cancel);
            audit::log("cancelled", "");
            self.restore_fade();
        }
    }

    /// Stop any in-flight fade and put the volume back where the user had
    /// it. Used on cancel/extend — never after a real execute.
    fn restore_fade(&mut self) {
        if let Some((fader, snapshot)) = self.fade.take() {
            fader.cancel_and_restore(snapshot);
            audit::log("fade_restore", "");
        }
    }

    /// Stop the media-end watcher; bumping the generation makes any event
    /// already queued from it a no-op.
    fn kill_media_watch(&mut self) {
        if self.media_watch.take().is_some() {
            self.media_watch_gen = self.media_watch_gen.wrapping_add(1);
            self.media_watch_deadline = 0;
            audit::log("media_watch_stopped", "");
        }
    }

    fn toggle_pause(&mut self) {
        match self.core.state() {
            State::Armed => self.send(Event::Pause),
            State::Paused => self.send(Event::ResumeTimer),
            _ => {}
        }
    }

    fn extend_five(&mut self) {
        if self.core.state() == State::Armed || self.core.state() == State::Paused {
            self.send(Event::Extend(300_000));
            self.beeped_for = i64::MAX;
            // Extending moved the deadline out: undo the fade so the user
            // hears their content again; a new fade starts in the new
            // warn window.
            self.restore_fade();
        }
    }

    fn request_quit(&mut self, ctx: &egui::Context) {
        if self.core.state().is_busy() || self.os_grace_until.is_some() {
            self.modal = Modal::Quit;
        } else {
            self.quit(ctx);
        }
    }

    fn quit(&mut self, ctx: &egui::Context) {
        self.quitting = true;
        self.save_inputs();
        self.release_keep_awake();
        self.send(Event::SessionEnding);
        audit::log("quit", "");
        // The pipe-server thread sits in a blocking ConnectNamedPipe and
        // the timer/power threads are plain loops; a graceful egui close
        // would leave them alive. Save everything first, then exit hard.
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        std::process::exit(0);
    }

    fn show_alert(&mut self, title: &str, body: &str) {
        self.modal = Modal::Alert {
            title: title.to_owned(),
            body: body.to_owned(),
        };
    }

    // -- input parsing -------------------------------------------------------

    fn duration_input(&self) -> Result<i64, String> {
        let hours: i64 = self.hours.trim().parse().unwrap_or(0);
        let minutes: i64 = self.minutes.trim().parse().unwrap_or(0);
        let seconds: i64 = self.seconds.trim().parse().unwrap_or(0);
        let total = hours * 3600 + minutes * 60 + seconds;
        if total <= 0 {
            Err("Set a time greater than zero.".into())
        } else if total > 99 * 3600 + 59 * 60 + 59 {
            Err("Maximum duration is 99:59:59.".into())
        } else {
            Ok(total * 1000)
        }
    }

    fn schedule_input(&self) -> Option<i64> {
        let hour: u32 = self.sched_hour.trim().parse().ok()?;
        let minute: u32 = self.sched_min.trim().parse().ok()?;
        if hour > 23 || minute > 59 {
            return None;
        }
        let clock = WinClock;
        Some(next_occurrence_ms(hour, minute, clock.wall_ms()))
    }

    // -- drawing ---------------------------------------------------------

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
            let mut text = RichText::new(hero.text).size(44.0).color(hero.color);
            text = text.family(egui::FontFamily::Monospace);
            ui.label(text);
            ui.add_space(1.0);
            ui.label(RichText::new(hero.sub).size(12.0).color(hero.sub_color));
        });
    }

    fn hero_state(&self) -> Hero {
        let clock = WinClock;
        if let Some(until) = &self.os_grace_until {
            let left = until.saturating_duration_since(std::time::Instant::now());
            return Hero {
                text: format_hms(left.as_secs() as i64),
                color: theme::DANGER,
                sub: format!("{} queued · Cancel aborts", self.os_grace_label),
                sub_color: theme::DANGER,
            };
        }
        let snap = self.core.snapshot(&clock);
        match self.core.state() {
            State::Missed => Hero {
                text: "MISSED".into(),
                color: theme::WARN,
                sub: "The deadline passed while this PC was off or asleep".into(),
                sub_color: theme::FG_MUTED,
            },
            State::Grace => Hero {
                text: format_hms(snap.remaining_secs),
                color: theme::DANGER,
                sub: format!(
                    "{} very soon — Cancel still works",
                    snap.action.map(|a| a.verb()).unwrap_or("action")
                ),
                sub_color: theme::DANGER,
            },
            State::Executing => Hero {
                text: "…".into(),
                color: theme::DANGER,
                sub: "Executing".into(),
                sub_color: theme::DANGER,
            },
            State::Paused => Hero {
                text: format_hms(snap.remaining_secs),
                color: theme::FG_DIM,
                sub: "Paused".into(),
                sub_color: theme::FG_MUTED,
            },
            State::Armed => {
                let left = snap.remaining_secs;
                let verb = snap.action.map(|a| a.verb()).unwrap_or("action");
                if left <= self.settings.warn_seconds as i64 {
                    Hero {
                        text: format_hms(left),
                        color: theme::WARN,
                        sub: format!("{verb} — {} left", format_compact(left)),
                        sub_color: theme::WARN,
                    }
                } else {
                    let ends = match self.core.plan().map(|p| p.kind) {
                        Some(Kind::At { epoch_ms }) => epoch_ms,
                        Some(Kind::After { mono_deadline_ms }) => {
                            // Unbiased deadline: display via wall estimate.
                            clock.wall_ms() + (mono_deadline_ms - clock.mono_ms()).max(0)
                        }
                        None => clock.wall_ms(),
                    };
                    Hero {
                        text: format_hms(left),
                        color: theme::FG,
                        sub: format!("{verb} at {}", when_label(ends, clock.wall_ms())),
                        sub_color: theme::FG_MUTED,
                    }
                }
            }
            State::Idle => match self.mode {
                Mode::MediaEnd => Hero {
                    text: "LIVE".into(),
                    color: theme::FG,
                    sub: format!("{} when media ends (cap 6h)", self.action.verb()),
                    sub_color: theme::FG_MUTED,
                },
                Mode::Schedule => match self.schedule_input() {
                    Some(epoch_ms) => Hero {
                        text: format_hms((epoch_ms - clock.wall_ms()) / 1000),
                        color: theme::FG,
                        sub: format!(
                            "{} at {}",
                            self.action.verb(),
                            when_label(epoch_ms, clock.wall_ms())
                        ),
                        sub_color: theme::FG_MUTED,
                    },
                    None => Hero {
                        text: "--:--:--".into(),
                        color: theme::FG_DIM,
                        sub: "Enter hour 0–23 and minute 0–59".into(),
                        sub_color: theme::FG_MUTED,
                    },
                },
                Mode::Countdown => match self.duration_input() {
                    Ok(total_ms) => {
                        let ends = clock.wall_ms() + total_ms;
                        Hero {
                            text: format_hms(total_ms / 1000),
                            color: theme::FG,
                            sub: format!(
                                "{} at {}",
                                self.action.verb(),
                                when_label(ends, clock.wall_ms())
                            ),
                            sub_color: theme::FG_MUTED,
                        }
                    }
                    Err(_) => Hero {
                        text: "00:00:00".into(),
                        color: theme::FG_DIM,
                        sub: String::new(),
                        sub_color: theme::FG_MUTED,
                    },
                },
            },
        }
    }

    fn progress(&mut self, ui: &mut Ui) {
        let clock = WinClock;
        let (fraction, color) = if self.os_grace_until.is_some() {
            (1.0, theme::DANGER)
        } else {
            let snap = self.core.snapshot(&clock);
            let color = match self.core.state() {
                State::Grace | State::Executing => theme::DANGER,
                State::Armed if snap.remaining_secs <= self.settings.warn_seconds as i64 => {
                    theme::WARN
                }
                _ => theme::ACCENT,
            };
            (snap.progress, color)
        };

        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 4.0), Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(2), theme::BG_BUTTON);
        if fraction > 0.0 {
            let filled = egui::Rect::from_min_size(
                rect.min,
                Vec2::new(rect.width() * fraction.clamp(0.0, 1.0), rect.height()),
            );
            painter.rect_filled(filled, CornerRadius::same(2), color);
        }
    }

    fn setup(&mut self, ui: &mut Ui) {
        let enabled = !self.core.state().is_busy() && self.os_grace_until.is_none();

        ui.add_enabled_ui(enabled, |ui| {
            if !enabled {
                ui.set_opacity(0.45);
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let media_on = self.settings.media_end_trigger;
                let count = if media_on { 3.0 } else { 2.0 };
                let width = (ui.available_width() - 6.0 * (count - 1.0)) / count;
                for (mode, label) in [
                    (Mode::Countdown, "Countdown"),
                    (Mode::Schedule, "At clock time"),
                    (Mode::MediaEnd, "When media ends"),
                ] {
                    if mode == Mode::MediaEnd && !media_on {
                        continue;
                    }
                    let selected = self.mode == mode;
                    let mut text = RichText::new(label).size(12.0);
                    text = if selected {
                        text.color(theme::FG)
                    } else {
                        text.color(theme::FG_MUTED)
                    };
                    let button = egui::Button::new(text)
                        .fill(if selected {
                            theme::ACCENT_DEEP
                        } else {
                            theme::BG_BUTTON
                        })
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

            ui.label(
                RichText::new("WHEN TIME IS UP")
                    .size(9.0)
                    .color(theme::FG_DIM),
            );
            ui.add_space(6.0);
            self.action_cards(ui);
        });
    }

    fn time_inputs(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            match self.mode {
                Mode::MediaEnd => {
                    ui.label(
                        RichText::new(
                            "Waits for the current media to end (SMTC), \
                             with a 90s audio-idle fallback and a 6h cap.",
                        )
                        .size(10.0)
                        .color(theme::FG_DIM),
                    );
                }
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
            Mode::MediaEnd => 0,
        };
        if count == 0 {
            return;
        }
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
                                    let clock = WinClock;
                                    let plus = clock.wall_ms()
                                        + 60 * 60 * 1000 * if label == "+1h" { 1 } else { 2 };
                                    let (h, m) = wall_parts(plus);
                                    (h, m)
                                }
                            };
                            self.sched_hour = format!("{hour:02}");
                            self.sched_min = format!("{minute:02}");
                        }
                    }
                }
                Mode::MediaEnd => {}
            }
        });
    }

    fn action_cards(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let width = (ui.available_width() - 24.0) / 5.0;
            let hibernate_ok = sleep_timer_platform::power::hibernate_available();
            for action in Action::ALL {
                let enabled = action != Action::Hibernate || hibernate_ok;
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
        if self.core.state() != State::Missed {
            return;
        }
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
                        "{} was due while the app could not act. \
                         Sleep Timer did nothing on its own.",
                        self.core
                            .plan()
                            .map(|p| p.action.label())
                            .unwrap_or("The action")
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
                        let fx = self.core.run_missed_now();
                        let mut fx2 = fx;
                        self.run_effects(&mut fx2);
                    }
                    if ui
                        .add(secondary("Dismiss", 12.0).min_size(Vec2::new(width, 36.0)))
                        .clicked()
                    {
                        let fx = self.core.acknowledge_missed();
                        let mut fx2 = fx;
                        self.run_effects(&mut fx2);
                        self.update_idle_status();
                    }
                });
            });
    }

    fn controls(&mut self, ui: &mut Ui) {
        let busy = self.core.state().is_busy() || self.os_grace_until.is_some();
        if !busy {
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
            let paused = self.core.state() == State::Paused;
            let frozen = self.os_grace_until.is_some() || self.core.state() == State::Grace;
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
                self.extend_five();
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
        ui.label(RichText::new(&self.status).size(11.0).color(theme::FG_DIM));
    }

    fn footer(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let hint = if self.core.state().is_busy() || self.os_grace_until.is_some() {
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

    fn update_idle_status(&mut self) {
        self.status = if self.core.state() == State::Missed {
            "Missed timer".into()
        } else if self.core.state().is_busy() {
            "Running".into()
        } else {
            format!("Ready · {}", self.action.verb())
        };
    }

    // -- event pump ------------------------------------------------------

    /// Drain core events (timer fires, suspend, session end), UI commands
    /// (tray, hotkeys, pipe), and the sleep-refusal watchdog.
    fn pump(&mut self, ctx: &egui::Context) {
        for cmd in tray::drain() {
            match cmd {
                TrayCmd::Show => self.apply_ui_cmd(UiCmd::Show),
                TrayCmd::Cancel => self.apply_ui_cmd(UiCmd::Cancel),
                TrayCmd::Quit => self.apply_ui_cmd(UiCmd::Quit),
            }
        }
        while let Ok(cmd) = self.ui_rx.try_recv() {
            self.apply_ui_cmd(cmd);
        }

        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if self.settings.close_to_tray && self.tray.is_some() {
                self.save_inputs();
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            } else {
                self.request_quit(ctx);
            }
        }

        if let Some(until) = self.os_grace_until
            && std::time::Instant::now() >= until
        {
            self.os_grace_until = None;
            // The core is still Executing (the OS call ran, the OS grace
            // window is over). Release it so new timers can be armed —
            // the machine powered off if the shutdown went through; a
            // machine still here means Windows withheld it.
            self.send(Event::Executed);
            self.update_idle_status();
        }

        // Toast Abort clicked: same path as the in-app Cancel.
        if GRACE_ABORT.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.cancel();
        }

        // Battery guard: swap an armed Sleep to Hibernate once the battery
        // drops below the threshold on battery power.
        if self.core.state() == State::Armed
            && self.settings.battery_hibernate_below > 0
            && self.core.plan().is_some_and(|p| p.action == Action::Sleep)
            && let Some(battery) = sleep_timer_platform::power::battery_state()
            && !battery.on_ac
            && battery.percent <= self.settings.battery_hibernate_below
        {
            audit::log(
                "battery_guard",
                &format!("sleep→hibernate at {}%", battery.percent),
            );
            self.send(Event::BatteryLow {
                percent: battery.percent,
            });
        }

        // Beep schedule while armed.
        if self.core.state() == State::Armed && self.settings.sound_enabled {
            let clock = WinClock;
            let left = self.core.snapshot(&clock).remaining_secs;
            if left != self.beeped_for && [60, 30, 10, 5, 4, 3, 2, 1].contains(&left) {
                self.beeped_for = left;
                sleep_timer_platform::beep();
            }
        }

        // Volume fade: start once the remaining time crosses the fade
        // window; restore on cancel/extend happens in those paths.
        if self.core.state() == State::Armed
            && self.settings.fade_minutes > 0
            && self.fade.is_none()
        {
            let clock = WinClock;
            let left_ms = self.core.snapshot(&clock).remaining_secs * 1000;
            let fade_ms = (self.settings.fade_minutes as i64) * 60_000;
            if left_ms <= fade_ms
                && let Some(snapshot) = sleep_timer_platform::audio::snapshot_master_volume()
            {
                let duration = fade_ms.min(left_ms.max(250));
                if let Some(fader) = sleep_timer_platform::audio::Fader::start(duration, 0.10) {
                    audit::log("fade_start", &format!("{left_ms}ms"));
                    self.fade = Some((fader, snapshot));
                }
            }
        }

        let mut events = Vec::new();
        while let Ok(queued) = self.events_rx.try_recv() {
            match queued {
                Queued::Core(event) => events.push(event),
                Queued::Media(generation) => {
                    if generation == self.media_watch_gen && self.media_watch.is_some() {
                        events.push(Event::MediaEnded);
                    }
                }
            }
        }
        for event in events {
            // Any suspend arriving after SetSuspendState = the machine
            // actually went down; stand down the watchdog.
            if matches!(event, Event::SuspendBegin) {
                self.suspend_expected_by = None;
            }
            self.send(event);
        }

        // Sleep-refusal watchdog: SetSuspendState "succeeded" but no
        // suspend arrived in 5s — a driver or Away-Mode app blocked it.
        if let Some(deadline) = self.suspend_expected_by
            && std::time::Instant::now() >= deadline
        {
            self.suspend_expected_by = None;
            audit::log("sleep_refused", "no suspend within 5s");
            self.send(Event::SleepNotConfirmed);
        }

        self.update_title(ctx);

        let busy = self.core.state().is_busy() || self.os_grace_until.is_some();
        if busy {
            ctx.request_repaint_after(self.repaint_delay());
        }
    }

    fn repaint_delay(&self) -> Duration {
        let mut delay_ms = 1000u64;
        let clock = WinClock;
        if let Some(until) = self.os_grace_until {
            let left = until
                .saturating_duration_since(std::time::Instant::now())
                .as_millis() as i64;
            delay_ms = delay_ms.min(second_boundary_delay_ms(left));
        }
        match self.core.state() {
            State::Armed => {
                if let Some(plan) = self.core.plan() {
                    delay_ms = delay_ms.min(second_boundary_delay_ms(plan.remaining_ms(&clock)));
                }
            }
            State::Grace => {
                if let Some(journal) = self.core.journal() {
                    delay_ms =
                        delay_ms.min(second_boundary_delay_ms(journal.deadline - clock.wall_ms()));
                }
            }
            _ => {}
        }
        let now = std::time::Instant::now();
        for deadline in [self.suspend_expected_by, self.os_grace_until]
            .into_iter()
            .flatten()
        {
            let left = deadline.saturating_duration_since(now).as_millis() as u64;
            delay_ms = delay_ms.min(left.max(1));
        }
        Duration::from_millis(delay_ms.max(1))
    }

    /// One human-originated command, from any input surface. Returns true
    /// when it changed state (repaint hint).
    fn apply_ui_cmd(&mut self, cmd: UiCmd) {
        match cmd {
            UiCmd::Show => {
                self.ctx
                    .send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            UiCmd::Cancel => self.cancel(),
            UiCmd::PauseToggle => self.toggle_pause(),
            UiCmd::Quit => {
                let ctx = self.ctx.clone();
                self.request_quit(&ctx);
            }
        }
    }

    fn update_title(&mut self, ctx: &egui::Context) {
        let clock = WinClock;
        let title = if let Some(until) = &self.os_grace_until {
            let left = until
                .saturating_duration_since(std::time::Instant::now())
                .as_secs();
            format!("{} in {}s — Sleep Timer", self.os_grace_label, left)
        } else {
            match self.core.state() {
                State::Armed | State::Paused | State::Grace => format!(
                    "{}{} — Sleep Timer",
                    if self.core.state() == State::Paused {
                        "Paused · "
                    } else {
                        ""
                    },
                    format_hms(self.core.snapshot(&clock).remaining_secs)
                ),
                _ => "Sleep Timer".to_owned(),
            }
        };
        if title != self.title {
            self.title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
    }

    // -- dialogs -----------------------------------------------------------

    fn dialogs(&mut self, ctx: &egui::Context) {
        match self.modal.clone() {
            Modal::None => {}
            Modal::Options => self.options_dialog(ctx),
            Modal::Quit => self.quit_dialog(ctx),
            Modal::Confirm { plan, summary } => self.confirm_dialog(ctx, Some(plan), summary),
            Modal::Alert { title, body } => self.alert_dialog(ctx, title, body),
        }
    }

    fn options_dialog(&mut self, ctx: &egui::Context) {
        let mut close = false;
        let mut changed = false;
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
            changed |= toggle(
                ui,
                "\"When media ends\" trigger (SMTC + audio idle, 6h cap)",
                &mut self.settings.media_end_trigger,
            );
            changed |= policy_toggle(ui, &mut self.settings.missed_policy);
            changed |= fade_toggle(ui, &mut self.settings.fade_minutes);
            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    "Force close means Windows won't wait for unsaved work on \
                     shutdown and restart. Off is safer.",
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
            self.sync_keep_awake();
            persistence::save_settings(&self.settings);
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

    fn confirm_dialog(&mut self, ctx: &egui::Context, pending: Option<Plan>, summary: String) {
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
            self.modal = Modal::None;
            if let Some(plan) = pending {
                self.commit_start(plan)
            }
        } else if close || response.should_close() {
            self.modal = Modal::None;
        }
    }

    fn alert_dialog(&mut self, ctx: &egui::Context, title: String, body: String) {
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
        } else if space && !typing && self.core.state().is_busy() {
            self.toggle_pause();
        }
    }
}

struct Hero {
    text: String,
    color: Color32,
    sub: String,
    sub_color: Color32,
}

enum Queued {
    Core(Event),
    /// Media watcher finished; the generation identifies which watch.
    Media(u64),
}

/// Event channel whose senders poke an egui repaint after each send, so
/// core events wake an idle app (no update pass runs without a repaint).
struct PokeChannel {
    sender: std::sync::mpsc::Sender<Queued>,
    ctx: egui::Context,
}

impl PokeChannel {
    fn send(&self, queued: Queued) {
        let _ = self.sender.send(queued);
        self.ctx.request_repaint();
    }
}

fn poke_channel(ctx: egui::Context) -> (PokeChannel, std::sync::mpsc::Receiver<Queued>) {
    let (tx, rx) = std::sync::mpsc::channel::<Queued>();
    (PokeChannel { sender: tx, ctx }, rx)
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
    egui::Button::new(
        RichText::new(text.to_owned())
            .size(12.5)
            .color(theme::DANGER),
    )
    .fill(theme::DANGER_BG)
    .stroke(Stroke::NONE)
    .corner_radius(CornerRadius::same(8))
}

fn toggle(ui: &mut Ui, label: &str, value: &mut bool) -> bool {
    let before = *value;
    ui.checkbox(value, label);
    before != *value
}

/// Fade picker: off + 1/2/5/10 minute options on one row.
fn fade_toggle(ui: &mut Ui, value: &mut u32) -> bool {
    let before = *value;
    ui.horizontal(|ui| {
        ui.label("Fade volume before end:");
        for minutes in [0u32, 1, 2, 5, 10] {
            let label = if minutes == 0 {
                "Off"
            } else {
                &format!("{minutes}m")
            };
            if ui.selectable_label(*value == minutes, label).clicked() {
                *value = minutes;
            }
        }
    });
    before != *value
}

/// Missed-policy picker: what a resume does when the deadline passed
/// while suspended. FireLate is gated per-action at arm time.
fn policy_toggle(ui: &mut Ui, value: &mut sleep_timer_core::MissedPolicy) -> bool {
    let before = *value;
    ui.horizontal(|ui| {
        ui.label("If missed while asleep:");
        for (policy, label) in [
            (sleep_timer_core::MissedPolicy::NotifyOnly, "Notify"),
            (sleep_timer_core::MissedPolicy::FireLate, "Fire late (≤30m)"),
            (sleep_timer_core::MissedPolicy::Cancel, "Cancel"),
        ] {
            if ui.selectable_label(*value == policy, label).clicked() {
                *value = policy;
            }
        }
    });
    before != *value
}

impl eframe::App for SleepTimerApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.first_frame {
            self.first_frame = false;
            // Best-effort dark title bar once the window exists.
            #[cfg(windows)]
            if let Some(hwnd) = viewport_hwnd() {
                sleep_timer_platform::apply_dark_titlebar_for(hwnd);
            }
            if self.settings.always_on_top {
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::AlwaysOnTop,
                ));
            }
        }
        self.pump(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.shortcuts(&ctx);

        egui::CentralPanel::default()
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
                if self.core.state() == State::Missed {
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

        self.dialogs(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_inputs();
        self.release_keep_awake();
        audit::log("exit", "");
    }
}

/// Our main window's HWND, found by process id (the title changes with the
/// countdown, and the tray window shares the process).
#[cfg(windows)]
fn viewport_hwnd() -> Option<*mut core::ffi::c_void> {
    use std::sync::mpsc;
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowThreadProcessId,
    };

    struct Search {
        pid: u32,
        tx: mpsc::Sender<usize>,
    }
    let (tx, rx) = mpsc::channel();
    let pid = unsafe { windows::Win32::System::Threading::GetCurrentProcessId() };
    let search = Box::new(Search { pid, tx });

    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == search.pid && unsafe { GetWindowTextLengthW(hwnd) } > 0 {
            let _ = search.tx.send(hwnd.0 as usize);
            return windows::core::BOOL(0);
        }
        windows::core::BOOL(1)
    }

    unsafe {
        let _ = EnumWindows(
            Some(visit),
            windows::Win32::Foundation::LPARAM(Box::into_raw(search) as isize),
        );
    }
    rx.try_recv().ok().map(|p| p as *mut core::ffi::c_void)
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
            let filtered: String = value.chars().filter(|c| c.is_ascii_digit()).collect();
            *value = filtered;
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
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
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
    painter.rect(
        rect,
        CornerRadius::same(10),
        fill,
        stroke,
        StrokeKind::Inside,
    );
    let icon = egui::Rect::from_center_size(rect.center() - Vec2::new(0.0, 9.0), Vec2::splat(22.0));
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
    rect: egui::Rect,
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
            let body = egui::Rect::from_center_size(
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
    center: egui::Pos2,
    radius: f32,
    from_deg: f32,
    to_deg: f32,
    stroke: Stroke,
) {
    const STEPS: usize = 32;
    let points: Vec<egui::Pos2> = (0..=STEPS)
        .map(|step| {
            let angle = (from_deg + (to_deg - from_deg) * step as f32 / STEPS as f32).to_radians();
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
        center + Vec2::new(radius * 0.42, -radius * 0.32),
        radius * 0.82,
        theme::BG,
    );
}

// -- time helpers (wall-clock math without chrono in the shell) -----------

/// UTC-epoch ms → (hour, minute) in local time, via the OS.
fn wall_parts(epoch_ms: i64) -> (u32, u32) {
    let parts = sleep_timer_platform::local_parts(epoch_ms);
    (parts.hour, parts.minute)
}

/// next occurrence of HH:MM local time, as UTC epoch ms.
fn next_occurrence_ms(hour: u32, minute: u32, now_epoch_ms: i64) -> i64 {
    sleep_timer_platform::next_occurrence_ms(hour, minute, now_epoch_ms)
}

fn chrono_like_plus_minutes(minutes: u64) -> (u32, u32) {
    let clock = WinClock;
    wall_parts(clock.wall_ms() + (minutes as i64) * 60_000)
}

/// "23:30", "23:30 tomorrow", "23:30 Mon" — uses OS local time.
fn when_label(target_epoch_ms: i64, now_epoch_ms: i64) -> String {
    let t = sleep_timer_platform::local_parts(target_epoch_ms);
    let n = sleep_timer_platform::local_parts(now_epoch_ms);
    let time = format!("{:02}:{:02}", t.hour, t.minute);
    let day_diff = t.days_since_epoch - n.days_since_epoch;
    match day_diff {
        1 => format!("{time} tomorrow"),
        d if d > 1 => format!("{time} {}", t.weekday),
        _ => time,
    }
}

/// Delay until just past the next whole-second change of a countdown, so
/// second-granularity beeps and title updates are never skipped, capped at 1s.
fn second_boundary_delay_ms(remaining_ms: i64) -> u64 {
    if remaining_ms <= 0 {
        return 10;
    }
    let rem = (remaining_ms % 1000) as u64;
    let to_boundary = if rem == 0 { 1000 } else { rem };
    (to_boundary + 10).clamp(1, 1000)
}

pub fn format_hms(seconds: i64) -> String {
    let s = seconds.max(0);
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

/// "1h 5m" / "5m 30s" / "45s" for status lines.
pub fn format_compact(seconds: i64) -> String {
    let s = seconds.max(0);
    let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        if m > 0 {
            format!("{h}h {m}m")
        } else {
            format!("{h}h")
        }
    } else if m > 0 {
        if sec > 0 {
            format!("{m}m {sec:02}s")
        } else {
            format!("{m}m")
        }
    } else {
        format!("{sec}s")
    }
}

#[cfg(test)]
mod tests {
    use super::second_boundary_delay_ms;

    #[test]
    fn repaint_delay_straddles_second_boundaries_and_stays_under_one_second() {
        assert_eq!(second_boundary_delay_ms(60_500), 510);
        assert_eq!(second_boundary_delay_ms(60_001), 11);
        assert_eq!(second_boundary_delay_ms(60_000), 1000);
        assert_eq!(second_boundary_delay_ms(999), 1000);
        assert_eq!(second_boundary_delay_ms(0), 10);
    }
}
