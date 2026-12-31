//! The state machine: one pure reducer from (state, event) → (state,
//! effects). Platform and shell hold no timer truth; they feed events and
//! obey effects.

use crate::clock::Clock;
use crate::journal::{Journal, Phase};
use crate::plan::{Action, FIRE_LATE_CAP_MS, Kind, MissedPolicy, Plan};

/// Why an armed plan did not execute cleanly.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MissedCause {
    /// Deadline passed while suspended and the policy said don't fire.
    SuspendedPastDeadline,
    /// The app found an unconsumed armed plan at launch and the deadline
    /// is long past (previous run crashed or was killed).
    LeftoverFromCrash,
    /// User acknowledged a missed plan; nothing fires.
    Acked,
}

#[derive(Clone, Debug)]
pub enum Event {
    Arm(Plan),
    Cancel,
    Pause,
    ResumeTimer,
    /// The platform timer thread says the deadline arrived.
    TimerFired,
    /// The media-end watcher saw playback finish before the cap deadline.
    MediaEnded,
    /// Platform observed suspend begin.
    SuspendBegin,
    /// Platform observed resume; `slept_ms` is how long wall time advanced
    /// during the suspend (platform-measured).
    SuspendEnd {
        slept_ms: i64,
    },
    /// Windows told us the wall clock or timezone changed. `At` plans
    /// re-check; `After` plans don't care.
    TimeChanged,
    /// SetSuspendState succeeded but no suspend followed within the window.
    SleepNotConfirmed,
    /// Session is ending (logoff / OS shutdown). Never execute.
    SessionEnding,
    /// The action's OS call ran (shutdown/restart), or the suspend did its
    /// job (sleep/hibernate/lock are confirmed by the suspend itself).
    Executed,
    /// The OS call failed.
    ActionFailed(String),
    /// Launch-time reconcile with the journal state found on disk.
    LaunchReconcile(Journal),
    /// Battery dropped below the guard threshold.
    BatteryLow {
        percent: u8,
    },
    /// Add time to an armed or paused timer (e.g. +5 min).
    Extend(i64),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Idle,
    Armed,
    Paused,
    Grace,
    Executing,
    /// Deadline passed uncleanly (crash/suspend); user must decide.
    Missed,
}

impl State {
    pub fn is_busy(self) -> bool {
        matches!(
            self,
            Self::Armed | Self::Paused | Self::Grace | Self::Executing
        )
    }
}

/// Snapshot of everything the UI needs to render. The UI never touches the
/// plan directly.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub state: State,
    pub remaining_secs: i64,
    pub total_secs: i64,
    pub progress: f32,
    pub action: Option<Action>,
    pub missed_cause: Option<MissedCause>,
    /// What happens on fire, phrased for the status line.
    pub phase_note: &'static str,
}

/// Commands the platform must carry out, produced by transitions.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Effect {
    /// Journal must be committed BEFORE the platform arms its timer thread.
    PersistJournal,
    /// (re)arm the platform waitable timer for this deadline.
    RearmTimer {
        deadline_ms: i64,
        is_wall: bool,
    },
    StopTimer,
    /// Execute the power action. Platform consumes the journal first —
    /// this is the point of no return.
    Execute {
        action: Action,
    },
    /// Play the warning beep for `remaining_secs`.
    Beep {
        remaining_secs: i64,
    },
    /// Show the OS sleep call's result was not confirmed.
    NotifySleepRefused,
    NotifyPlanMissed,
    NotifyFired(Action),
    NotifyCancelled,
    Quit,
}

pub struct Core {
    state: State,
    plan: Option<Plan>,
    paused_left_ms: Option<i64>,
    missed_cause: Option<MissedCause>,
    /// Set once Executing completes; consumed plans never re-fire.
    journal: Option<Journal>,
    /// Beeps already emitted, so a repaint storm can't double-fire them.
    beeped_at: i64,
}

impl Core {
    pub fn new() -> Self {
        Self {
            state: State::Idle,
            plan: None,
            paused_left_ms: None,
            missed_cause: None,
            journal: None,
            beeped_at: i64::MAX,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn plan(&self) -> Option<&Plan> {
        self.plan.as_ref()
    }

    pub fn missed_cause(&self) -> Option<MissedCause> {
        self.missed_cause
    }

    pub fn snapshot(&self, clock: &impl Clock) -> Snapshot {
        let (remaining_secs, total_secs, progress) = match (&self.plan, self.state) {
            (Some(plan), State::Grace) => {
                let left_ms = self
                    .journal
                    .as_ref()
                    .map(|j| (j.deadline - clock.wall_ms()).max(0))
                    .unwrap_or_else(|| plan.action.local_grace_ms());
                let left = (left_ms + 999) / 1000;
                (left, left, 1.0)
            }
            (Some(plan), State::Armed | State::Paused) => {
                // Paused: the frozen time left, not deadline-minus-now
                // (which would keep draining while the process is dead).
                let left_ms = self
                    .paused_left_ms
                    .unwrap_or_else(|| plan.remaining_ms(clock));
                let left = (left_ms + 999) / 1000;
                let total = (plan.total_ms / 1000).max(1);
                let prog = if self.paused_left_ms.is_some() {
                    1.0 - left as f32 / total as f32
                } else {
                    plan.progress(clock)
                };
                (left, total, prog)
            }
            (Some(plan), State::Executing) => (0, (plan.total_ms / 1000).max(1), 1.0),
            _ => (0, 0, 0.0),
        };
        let phase_note = match self.state {
            State::Idle => "Ready",
            State::Armed => "Running",
            State::Paused => "Paused",
            State::Grace => "Final warning",
            State::Executing => "Executing",
            State::Missed => "Missed",
        };
        Snapshot {
            state: self.state,
            remaining_secs,
            total_secs,
            progress,
            action: self.plan.map(|p| p.action),
            missed_cause: self.missed_cause,
            phase_note,
        }
    }

    /// Current journal to persist, if any. Platform calls this after each
    /// `handle` that returned `PersistJournal`.
    pub fn journal(&self) -> Option<&Journal> {
        self.journal.as_ref()
    }

    /// Apply one event. Returns the effects in order; platform executes
    /// them left to right.
    pub fn handle(&mut self, clock: &impl Clock, event: Event) -> Vec<Effect> {
        let effects = match event {
            Event::Arm(plan) => self.arm(clock, plan),
            Event::Cancel => self.cancel(false),
            Event::SessionEnding => self.cancel(true),
            Event::Pause => self.pause(clock),
            Event::ResumeTimer => self.resume(clock),
            Event::TimerFired => self.timer_fired(clock),
            Event::MediaEnded => self.media_ended(clock),
            Event::SuspendBegin => self.suspend_begin(),
            Event::SuspendEnd { slept_ms } => self.suspend_end(clock, slept_ms),
            Event::TimeChanged => self.time_changed(clock),
            Event::SleepNotConfirmed => self.sleep_not_confirmed(),
            Event::Executed => self.executed(),
            Event::ActionFailed(msg) => self.action_failed(msg),
            Event::LaunchReconcile(journal) => self.launch_reconcile(clock, journal),
            Event::BatteryLow { .. } => self.battery_low(),
            Event::Extend(ms) => self.extend(clock, ms),
        };
        if effects.contains(&Effect::PersistJournal)
            && let Some(j) = &mut self.journal
        {
            j.uptime_at_write_ms = Some(clock.mono_ms());
        }
        effects
    }

    fn arm(&mut self, clock: &impl Clock, plan: Plan) -> Vec<Effect> {
        if self.state == State::Executing {
            return vec![];
        }
        let deadline = match plan.kind {
            Kind::At { epoch_ms } => {
                if epoch_ms <= clock.wall_ms() {
                    return vec![];
                }
                epoch_ms
            }
            Kind::After { mono_deadline_ms } => {
                if mono_deadline_ms <= clock.mono_ms() {
                    return vec![];
                }
                mono_deadline_ms
            }
        };
        self.plan = Some(plan);
        self.paused_left_ms = None;
        self.missed_cause = None;
        self.beeped_at = i64::MAX;
        self.state = State::Armed;
        self.journal = Some(Journal {
            version: 1,
            phase: Phase::Armed,
            plan: Some(plan),
            deadline,
            consumed: false,
            last_clean_session_end_epoch_ms: self
                .journal
                .as_ref()
                .and_then(|j| j.last_clean_session_end_epoch_ms),
            uptime_at_write_ms: None,
        });
        let is_wall = matches!(plan.kind, Kind::At { .. });
        vec![
            Effect::PersistJournal,
            Effect::RearmTimer {
                deadline_ms: deadline,
                is_wall,
            },
        ]
    }

    fn cancel(&mut self, session_end: bool) -> Vec<Effect> {
        let busy = self.state.is_busy();
        let was_executing = self.state == State::Executing;
        if !busy && self.state != State::Missed {
            return vec![];
        }
        if was_executing {
            // Executing means the OS call already ran; nothing to cancel.
            return vec![];
        }
        self.state = State::Idle;
        self.plan = None;
        self.paused_left_ms = None;
        self.missed_cause = None;
        self.journal = Some(Journal::clean(self.journal.as_ref()));
        let mut fx = vec![Effect::PersistJournal, Effect::StopTimer];
        if busy && !session_end {
            fx.push(Effect::NotifyCancelled);
        }
        fx
    }

    fn pause(&mut self, clock: &impl Clock) -> Vec<Effect> {
        if self.state != State::Armed {
            // Grace must not be pausable; it exists to defeat pausing.
            return vec![];
        }
        let Some(plan) = self.plan else { return vec![] };
        let left = plan.remaining_ms(clock);
        if left <= 0 {
            return vec![];
        }
        self.paused_left_ms = Some(left);
        self.state = State::Paused;
        if let Some(j) = &mut self.journal {
            j.phase = Phase::PausedLeft { remaining_ms: left };
        }
        vec![Effect::PersistJournal, Effect::StopTimer]
    }

    fn resume(&mut self, clock: &impl Clock) -> Vec<Effect> {
        let Some(plan) = self.plan else { return vec![] };
        let Some(left) = self.paused_left_ms.take() else {
            return vec![];
        };
        let deadline = match plan.kind {
            Kind::At { .. } => clock.wall_ms() + left,
            Kind::After { .. } => clock.mono_ms() + left,
        };
        match self.plan.as_mut().map(|p| &mut p.kind) {
            Some(Kind::At { epoch_ms }) => *epoch_ms = deadline,
            Some(Kind::After { mono_deadline_ms }) => *mono_deadline_ms = deadline,
            None => return vec![],
        }
        self.state = State::Armed;
        let is_wall = matches!(plan.kind, Kind::At { .. });
        if let Some(plan) = self.plan
            && let Some(j) = &mut self.journal
        {
            j.phase = Phase::Armed;
            j.deadline = deadline;
            // The journal's plan copy must track the moved deadline,
            // or a crash after resume restores the pre-pause one.
            j.plan = Some(plan);
        }
        vec![
            Effect::PersistJournal,
            Effect::RearmTimer {
                deadline_ms: deadline,
                is_wall,
            },
        ]
    }

    fn timer_fired(&mut self, clock: &impl Clock) -> Vec<Effect> {
        let Some(plan) = self.plan else { return vec![] };
        match self.state {
            State::Armed => {
                if plan.signed_remaining_ms(clock) > 0 {
                    return vec![];
                }
                self.start_trigger(clock, plan)
            }
            State::Grace => {
                // Grace fires the action — point of no return — but only
                // once the grace deadline stored in the journal has passed.
                if self
                    .journal
                    .as_ref()
                    .is_some_and(|j| clock.wall_ms() < j.deadline)
                {
                    return vec![];
                }
                self.execute_now(plan)
            }
            // Idempotency: re-signals, stale events, paused state.
            State::Paused | State::Executing | State::Idle | State::Missed => vec![],
        }
    }

    fn media_ended(&mut self, clock: &impl Clock) -> Vec<Effect> {
        let Some(plan) = self.plan else { return vec![] };
        if plan.media_end && self.state == State::Armed {
            self.start_trigger(clock, plan)
        } else {
            vec![]
        }
    }

    fn start_trigger(&mut self, clock: &impl Clock, plan: Plan) -> Vec<Effect> {
        let grace = plan.action.local_grace_ms();
        if grace > 0 {
            self.state = State::Grace;
            let grace_deadline = clock.wall_ms() + grace;
            if let Some(j) = &mut self.journal {
                j.phase = Phase::Grace;
                j.deadline = grace_deadline;
            }
            vec![
                Effect::PersistJournal,
                Effect::RearmTimer {
                    deadline_ms: grace_deadline,
                    is_wall: true,
                },
            ]
        } else {
            self.execute_now(plan)
        }
    }

    fn execute_now(&mut self, plan: Plan) -> Vec<Effect> {
        // Consume the journal BEFORE the OS call: this is the boot-loop
        // guard. A crash after this point must never re-fire.
        if let Some(j) = &mut self.journal {
            j.phase = Phase::Consumed;
            j.consumed = true;
        }
        self.state = State::Executing;
        vec![
            Effect::PersistJournal,
            Effect::StopTimer,
            Effect::Execute {
                action: plan.action,
            },
        ]
    }

    fn suspend_begin(&mut self) -> Vec<Effect> {
        match self.state {
            // Grace + suspend: machine sleeps during the final warning, goal
            // already met on wake — never fire into the user's face.
            State::Grace => {
                self.miss_the_plan(MissedCause::SuspendedPastDeadline);
                vec![Effect::PersistJournal, Effect::StopTimer]
            }
            // SetSuspendState's suspend is the confirmation for sleep and
            // hibernate; whether the call blocks until resume or returns
            // early, this is the moment we know the action happened.
            State::Executing
                if matches!(
                    self.plan.map(|p| p.action),
                    Some(Action::Sleep | Action::Hibernate)
                ) =>
            {
                self.state = State::Idle;
                self.plan = None;
                self.journal = Some(Journal::clean(self.journal.as_ref()));
                vec![Effect::PersistJournal]
            }
            _ => vec![],
        }
    }

    fn suspend_end(&mut self, clock: &impl Clock, slept_ms: i64) -> Vec<Effect> {
        let Some(plan) = self.plan else { return vec![] };
        match (self.state, plan.kind) {
            (State::Armed, Kind::At { epoch_ms }) => {
                if clock.wall_ms() >= epoch_ms {
                    self.miss_by_policy(clock, slept_ms)
                } else {
                    // Deadline still ahead: the wall deadline survived
                    // (epoch is absolute), re-arm the platform timer.
                    vec![Effect::RearmTimer {
                        deadline_ms: epoch_ms,
                        is_wall: true,
                    }]
                }
            }
            // After plans are unbiased-tick anchored: suspend paused them.
            (State::Armed, Kind::After { .. }) => vec![],
            _ => vec![],
        }
    }

    fn miss_by_policy(&mut self, clock: &impl Clock, _slept_ms: i64) -> Vec<Effect> {
        let Some(plan) = self.plan else { return vec![] };
        let late_by = clock.wall_ms() - plan.deadline_of();
        match plan.missed_policy {
            MissedPolicy::FireLate if late_by <= FIRE_LATE_CAP_MS => self.execute_now(plan),
            MissedPolicy::Cancel => {
                self.state = State::Idle;
                self.plan = None;
                self.journal = Some(Journal::clean(self.journal.as_ref()));
                vec![Effect::PersistJournal, Effect::StopTimer]
            }
            _ => {
                self.miss_the_plan(MissedCause::SuspendedPastDeadline);
                vec![
                    Effect::PersistJournal,
                    Effect::StopTimer,
                    Effect::NotifyPlanMissed,
                ]
            }
        }
    }

    fn time_changed(&mut self, clock: &impl Clock) -> Vec<Effect> {
        let Some(plan) = self.plan else { return vec![] };
        match (self.state, plan.kind) {
            // An absolute wall deadline may now sit in the past (user moved
            // the clock forward) or far away; let policy decide.
            (State::Armed, Kind::At { epoch_ms }) => {
                if clock.wall_ms() >= epoch_ms {
                    self.miss_by_policy(clock, 0)
                } else {
                    vec![Effect::RearmTimer {
                        deadline_ms: epoch_ms,
                        is_wall: true,
                    }]
                }
            }
            _ => vec![],
        }
    }

    fn sleep_not_confirmed(&mut self) -> Vec<Effect> {
        if self.state == State::Executing {
            // The suspend never came: machine is still awake, tell the user
            // and stand down instead of pretending.
            self.state = State::Idle;
            self.plan = None;
            self.journal = Some(Journal::clean(self.journal.as_ref()));
            vec![Effect::PersistJournal, Effect::NotifySleepRefused]
        } else {
            vec![]
        }
    }

    fn executed(&mut self) -> Vec<Effect> {
        if self.state == State::Executing {
            self.state = State::Idle;
            self.plan = None;
            self.journal = Some(Journal::clean(self.journal.as_ref()));
            vec![Effect::PersistJournal]
        } else {
            vec![]
        }
    }

    fn action_failed(&mut self, _msg: String) -> Vec<Effect> {
        if self.state == State::Executing {
            self.state = State::Idle;
            self.plan = None;
            self.journal = Some(Journal::clean(self.journal.as_ref()));
            vec![Effect::PersistJournal, Effect::NotifySleepRefused]
        } else {
            vec![]
        }
    }

    fn battery_low(&mut self) -> Vec<Effect> {
        // Swap a gentle action for a harsher one; never cancel the timer.
        let Some(plan) = &mut self.plan else {
            return vec![];
        };
        if self.state == State::Armed && plan.action == Action::Sleep {
            plan.action = Action::Hibernate;
            if let Some(j) = &mut self.journal
                && let Some(jp) = j.plan.as_mut()
            {
                jp.action = Action::Hibernate;
            }
            vec![Effect::PersistJournal]
        } else {
            vec![]
        }
    }

    fn extend(&mut self, _clock: &impl Clock, add_ms: i64) -> Vec<Effect> {
        if add_ms <= 0 {
            return vec![];
        }
        match self.state {
            State::Armed => {
                let Some(plan) = &mut self.plan else {
                    return vec![];
                };
                let (deadline, is_wall) = match &mut plan.kind {
                    Kind::At { epoch_ms } => {
                        *epoch_ms = epoch_ms.saturating_add(add_ms);
                        (*epoch_ms, true)
                    }
                    Kind::After { mono_deadline_ms } => {
                        *mono_deadline_ms = mono_deadline_ms.saturating_add(add_ms);
                        (*mono_deadline_ms, false)
                    }
                };
                plan.total_ms = plan.total_ms.saturating_add(add_ms);
                if let Some(j) = &mut self.journal {
                    j.deadline = deadline;
                    j.plan = Some(*plan);
                }
                vec![
                    Effect::PersistJournal,
                    Effect::RearmTimer {
                        deadline_ms: deadline,
                        is_wall,
                    },
                ]
            }
            State::Paused => {
                let Some(plan) = &mut self.plan else {
                    return vec![];
                };
                let Some(left) = self.paused_left_ms else {
                    return vec![];
                };
                let new_left = left.saturating_add(add_ms);
                self.paused_left_ms = Some(new_left);
                plan.total_ms = plan.total_ms.saturating_add(add_ms);
                if let Some(j) = &mut self.journal {
                    j.phase = Phase::PausedLeft {
                        remaining_ms: new_left,
                    };
                    j.plan = Some(*plan);
                }
                vec![Effect::PersistJournal]
            }
            _ => vec![],
        }
    }

    fn miss_the_plan(&mut self, cause: MissedCause) {
        self.state = State::Missed;
        self.missed_cause = Some(cause);
        // Keep the plan and journal (consumed=false, phase Armed) so the
        // prompt can name/offer "run now"; acked-ness is shell-driven.
    }

    fn launch_reconcile(&mut self, clock: &impl Clock, journal: Journal) -> Vec<Effect> {
        match journal.phase {
            // Clean shutdown or already-consumed plan: nothing owed.
            Phase::Clean | Phase::Consumed => {
                self.journal = Some(Journal::clean(Some(&journal)));
                vec![Effect::PersistJournal]
            }
            Phase::Armed | Phase::Grace | Phase::PausedLeft { .. } => {
                let Some(plan) = journal.plan else {
                    self.journal = Some(Journal::clean(Some(&journal)));
                    return vec![Effect::PersistJournal];
                };
                // Unbiased uptime only grows within a boot and resets to
                // zero on a reboot. If the clock reads *earlier* than
                // when this journal was written, the PC rebooted and the
                // After deadline is a foreign number, not a countdown.
                let same_boot = match (plan.kind, journal.uptime_at_write_ms) {
                    (Kind::After { .. }, Some(written_at)) => clock.mono_ms() >= written_at,
                    (Kind::After { .. }, None) => false,
                    (Kind::At { .. }, _) => true,
                };
                if !same_boot {
                    self.plan = Some(plan);
                    self.miss_the_plan(MissedCause::LeftoverFromCrash);
                    self.journal = Some(journal);
                    return vec![Effect::PersistJournal, Effect::NotifyPlanMissed];
                }
                let now = match plan.kind {
                    Kind::At { .. } => clock.wall_ms(),
                    Kind::After { .. } => clock.mono_ms(),
                };
                // A paused timer owes nothing on a clock: it comes back
                // paused with its recorded time left, however long the
                // app was dead. Only running waits compare deadlines.
                if let Phase::PausedLeft { remaining_ms } = journal.phase {
                    self.plan = Some(plan);
                    self.state = State::Paused;
                    self.paused_left_ms = Some(remaining_ms);
                    self.journal = Some(journal);
                    return vec![Effect::PersistJournal];
                }
                if now < journal.deadline {
                    // Still in the future: resume the wait exactly where
                    // it was. This is the Fast-Startup-safe path. A grace
                    // period resumes as a grace period, so the final
                    // warning and its Cancel stay honest.
                    let deadline = journal.deadline;
                    let is_wall = matches!(journal.phase, Phase::Grace)
                        || matches!(plan.kind, Kind::At { .. });
                    self.state = match journal.phase {
                        Phase::Grace => State::Grace,
                        _ => State::Armed,
                    };
                    self.plan = Some(plan);
                    self.journal = Some(journal);
                    vec![
                        Effect::PersistJournal,
                        Effect::RearmTimer {
                            deadline_ms: deadline,
                            is_wall,
                        },
                    ]
                } else {
                    self.plan = Some(plan);
                    self.miss_the_plan(MissedCause::LeftoverFromCrash);
                    self.journal = Some(journal);
                    vec![Effect::PersistJournal, Effect::NotifyPlanMissed]
                }
            }
        }
    }

    /// Shell calls this when the user dismisses the missed prompt.
    pub fn acknowledge_missed(&mut self) -> Vec<Effect> {
        if self.state == State::Missed {
            self.missed_cause = None;
            self.journal = Some(Journal::clean(self.journal.as_ref()));
            self.plan = None;
            self.state = State::Idle;
            vec![Effect::PersistJournal]
        } else {
            vec![]
        }
    }

    /// Shell calls this to run a missed plan immediately (its action was
    /// what the user asked for hours ago — one click, then journal cleans).
    pub fn run_missed_now(&mut self) -> Vec<Effect> {
        if self.state != State::Missed {
            return vec![];
        }
        let Some(plan) = self.plan else { return vec![] };
        self.execute_now(plan)
    }
}

impl Default for Core {
    fn default() -> Self {
        Self::new()
    }
}
