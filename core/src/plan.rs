//! Plans: what fires, when, and what happens if the moment is missed.

use serde::{Deserialize, Serialize};

pub const MAX_AFTER_MS: i64 = (99 * 3600 + 59 * 60 + 59) as i64 * 1000;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Shutdown,
    Restart,
    Sleep,
    Hibernate,
    Lock,
}

impl Action {
    pub const ALL: [Self; 5] = [
        Self::Shutdown,
        Self::Restart,
        Self::Sleep,
        Self::Hibernate,
        Self::Lock,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Shutdown => "Shut down",
            Self::Restart => "Restart",
            Self::Sleep => "Sleep",
            Self::Hibernate => "Hibernate",
            Self::Lock => "Lock",
        }
    }

    pub fn verb(self) -> &'static str {
        match self {
            Self::Shutdown => "shut down",
            Self::Restart => "restart",
            Self::Sleep => "sleep",
            Self::Hibernate => "hibernate",
            Self::Lock => "lock",
        }
    }

    /// Actions whose OS call cannot be undone (no abort primitive).
    pub fn irreversible_at_execute(self) -> bool {
        !matches!(self, Self::Shutdown | Self::Restart)
    }

    /// In-app final warning before the OS call. Shutdown/restart have no
    /// local grace; they are fully abortable in-app right up to execute.
    pub fn local_grace_ms(self) -> i64 {
        match self {
            Self::Shutdown | Self::Restart => 0,
            Self::Sleep | Self::Hibernate => 15_000,
            Self::Lock => 5_000,
        }
    }

    /// Priority when two rules want to swap the action (battery guard).
    pub fn harsher(self, other: Self) -> Self {
        if matches!(other, Self::Shutdown | Self::Restart) {
            return other;
        }
        self
    }
}

/// When the deadline passes while the machine was asleep or the app was
/// dead, this decides what a resume does. NotifyOnly is the default: firing
/// a shutdown the instant the lid opens feels like a bug and loses work.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MissedPolicy {
    #[default]
    NotifyOnly,
    FireLate,
    Cancel,
}

/// Fire only if we are at most this late; otherwise the moment has truly
/// passed and the user gets the missed prompt instead.
pub const FIRE_LATE_CAP_MS: i64 = 30 * 60 * 1000;

/// `At` is a UTC epoch instant: timezone/DST shifts are display-only.
/// `After` stores an absolute unbiased-uptime deadline computed at arm time,
/// so suspend pauses the countdown — "in 45 minutes" means 45 minutes of
/// awake time.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    At { epoch_ms: i64 },
    After { mono_deadline_ms: i64 },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Plan {
    pub kind: Kind,
    pub action: Action,
    pub missed_policy: MissedPolicy,
    /// Total duration requested, for the progress bar. 0 for At plans.
    pub total_ms: i64,
    /// True when the plan's After deadline is the media-end hard cap.
    #[serde(default)]
    pub media_end: bool,
}

impl Plan {
    pub fn at(epoch_ms: i64, action: Action) -> Self {
        Self {
            kind: Kind::At { epoch_ms },
            action,
            missed_policy: MissedPolicy::default(),
            total_ms: 0,
            media_end: false,
        }
    }

    pub fn after(now_mono_ms: i64, duration_ms: i64, action: Action) -> Self {
        Self {
            kind: Kind::After {
                mono_deadline_ms: now_mono_ms.saturating_add(duration_ms),
            },
            action,
            missed_policy: MissedPolicy::default(),
            total_ms: duration_ms,
            media_end: false,
        }
    }

    pub fn with_policy(mut self, policy: MissedPolicy) -> Self {
        self.missed_policy = policy;
        self
    }

    pub fn with_media_end(mut self) -> Self {
        self.media_end = true;
        self
    }

    /// Absolute deadline in the plan's own clock domain (wall epoch for At,
    /// unbiased tick for After). Journal stores this so reconcile is pure.
    pub fn deadline_of(&self) -> i64 {
        match self.kind {
            Kind::At { epoch_ms } => epoch_ms,
            Kind::After { mono_deadline_ms } => mono_deadline_ms,
        }
    }

    /// Whole seconds remaining, rounded up so the UI never shows 00:00:01
    /// for a full second and never fires early.
    pub fn remaining_secs(&self, clock: &impl crate::Clock) -> i64 {
        (self.remaining_ms(clock) + 999) / 1000
    }

    pub fn remaining_ms(&self, clock: &impl crate::Clock) -> i64 {
        let now = match self.kind {
            Kind::At { .. } => clock.wall_ms(),
            Kind::After { .. } => clock.mono_ms(),
        };
        (self.deadline_of() - now).max(0)
    }

    /// Progress 0.0..1.0 for the bar. 0 when the plan has no duration.
    pub fn progress(&self, clock: &impl crate::Clock) -> f32 {
        if self.total_ms <= 0 {
            return 0.0;
        }
        let left = self.remaining_ms(clock);
        (1.0 - left as f32 / self.total_ms as f32).clamp(0.0, 1.0)
    }

    /// Milliseconds left, negative when past. The timer thread needs the
    /// raw value to decide "fire" vs "how late".
    pub fn signed_remaining_ms(&self, clock: &impl crate::Clock) -> i64 {
        let now = match self.kind {
            Kind::At { .. } => clock.wall_ms(),
            Kind::After { .. } => clock.mono_ms(),
        };
        self.deadline_of() - now
    }
}
