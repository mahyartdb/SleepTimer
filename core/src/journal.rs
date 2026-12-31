//! The journal: what the app owed the user at any moment, persisted at
//! every state transition. One file, atomic write, consume-before-execute.

use crate::plan::Plan;
use serde::{Deserialize, Serialize};

/// Where a timer's life stood when the process last touched the journal.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// No plan owed; matches an absent file semantically.
    Clean,
    /// A plan is armed and its deadline is in the journal.
    Armed,
    /// Timer paused with this much left; resume recomputes the deadline.
    PausedLeft { remaining_ms: i64 },
    /// Final in-app grace, deadline is the grace end.
    Grace,
    /// Journal consumed before the OS call: the point of no return. A
    /// crash after this must never re-fire.
    Consumed,
}

/// What launch-reconcile reads. Written on every transition commit.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Journal {
    pub version: u32,
    pub phase: Phase,
    #[serde(default)]
    pub plan: Option<Plan>,
    /// Absolute deadline in the plan's own clock domain (epoch ms for At,
    /// unbiased-tick ms for After).
    pub deadline: i64,
    /// Set together with phase=Consumed.
    pub consumed: bool,
    /// Marker written on WM_ENDSESSION / clean quit. Absence + armed plan
    /// past deadline = crash or power death, not a clean end.
    #[serde(default)]
    pub last_clean_session_end_epoch_ms: Option<i64>,
    /// Unbiased uptime (ms) when this journal was written. Uptime only
    /// grows within a boot and resets to zero on a real reboot, so an
    /// After deadline is trustworthy only if `clock.mono_ms()` is still
    /// at or past this value. None in legacy journals: trusted for At
    /// plans only.
    #[serde(default)]
    pub uptime_at_write_ms: Option<i64>,
}

impl Journal {
    pub fn clean(prev: Option<&Journal>) -> Self {
        Self {
            version: 1,
            phase: Phase::Clean,
            plan: None,
            deadline: 0,
            consumed: false,
            last_clean_session_end_epoch_ms: prev
                .map(|j| j.last_clean_session_end_epoch_ms)
                .unwrap_or(None),
            uptime_at_write_ms: None,
        }
    }
}
