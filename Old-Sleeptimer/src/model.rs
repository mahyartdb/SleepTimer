//! Domain model: what the timer is, when it fires, and how a saved plan is
//! reconciled against the wall clock after a restart.
//!
//! Windows offers no supported way to ask whether a shutdown is still pending
//! or how long is left, so the schedule itself is the source of truth here and
//! `AbortSystemShutdownW` is only used to call one off.

use chrono::{DateTime, Duration, Local, TimeZone, Utc};
use serde::{Deserialize, Serialize};

pub const MAX_DURATION: u32 = 99 * 3600 + 59 * 60 + 59;
/// Last-minute colouring and beeps.
pub const WARN_SECONDS: i64 = 60;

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

    /// Lower-case form for sentences: "your PC will shut down".
    pub fn verb(self) -> &'static str {
        match self {
            Self::Shutdown => "shut down",
            Self::Restart => "restart",
            Self::Sleep => "sleep",
            Self::Hibernate => "hibernate",
            Self::Lock => "lock",
        }
    }

    pub fn irreversible(self) -> bool {
        matches!(self, Self::Shutdown | Self::Restart)
    }

    /// Final in-app warning before the OS call. Shutdown and restart use the
    /// OS `/t` window instead, which can be aborted with `shutdown /a`.
    pub fn local_grace(self) -> u32 {
        match self {
            Self::Shutdown | Self::Restart => 0,
            Self::Sleep | Self::Hibernate => 15,
            Self::Lock => 5,
        }
    }

    pub fn os_grace(self) -> u32 {
        match self {
            Self::Shutdown | Self::Restart => 20,
            _ => 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Countdown,
    Schedule,
}

/// A scheduled power action. Persisted so a timer started before the app was
/// closed is still known afterwards.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    pub action: Action,
    /// Seconds the user asked for. Drives the progress bar.
    pub total: u32,
    /// End of the countdown. The action fires at `deadline + grace`.
    pub deadline: DateTime<Utc>,
    /// In-app warning window after the countdown reaches zero.
    pub grace: u32,
    #[serde(default)]
    pub force: bool,
    /// Seconds left while frozen. `None` means the countdown is live.
    #[serde(default)]
    pub paused: Option<u32>,
}

impl Plan {
    pub fn fire_at(&self) -> DateTime<Utc> {
        self.deadline + Duration::seconds(self.grace as i64)
    }

    pub fn is_paused(&self) -> bool {
        self.paused.is_some()
    }

    pub fn in_grace(&self, now: DateTime<Utc>) -> bool {
        self.paused.is_none() && now >= self.deadline && now < self.fire_at()
    }

    pub fn due(&self, now: DateTime<Utc>) -> bool {
        self.paused.is_none() && now >= self.fire_at()
    }

    /// Seconds shown in the hero. Counts down to zero, then through the grace.
    pub fn remaining(&self, now: DateTime<Utc>) -> i64 {
        if let Some(left) = self.paused {
            return left as i64;
        }
        let target = if now < self.deadline {
            self.deadline
        } else {
            self.fire_at()
        };
        ceil_secs(target - now)
    }

    pub fn progress(&self, now: DateTime<Utc>) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        (1.0 - self.remaining(now) as f32 / self.total as f32).clamp(0.0, 1.0)
    }

    pub fn ends_at_local(&self) -> DateTime<Local> {
        self.deadline.with_timezone(&Local)
    }
}

#[derive(Clone, Debug)]
pub enum Restored {
    Resume(Plan),
    Missed(Plan),
}

/// Decide what a plan loaded from disk means now. A paused plan stays paused;
/// a live one resumes; one whose fire time already passed is surfaced as
/// missed rather than silently executed (a shutdown hours late is not what
/// anyone asked for).
pub fn restore(plan: Plan, now: DateTime<Utc>) -> Restored {
    if plan.is_paused() || now < plan.fire_at() {
        Restored::Resume(plan)
    } else {
        Restored::Missed(plan)
    }
}

fn ceil_secs(d: Duration) -> i64 {
    let ms = d.num_milliseconds();
    if ms <= 0 { 0 } else { (ms + 999) / 1000 }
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
        if m > 0 { format!("{h}h {m}m") } else { format!("{h}h") }
    } else if m > 0 {
        if sec > 0 { format!("{m}m {sec:02}s") } else { format!("{m}m") }
    } else {
        format!("{sec}s")
    }
}

pub fn split_duration(total: u32) -> (u32, u32, u32) {
    (total / 3600, (total % 3600) / 60, total % 60)
}

/// "23:30", or "23:30 tomorrow", or "23:30 Mon" when it is further out.
pub fn when_label(target: DateTime<Local>, now: DateTime<Local>, with_seconds: bool) -> String {
    let time = target
        .format(if with_seconds { "%H:%M:%S" } else { "%H:%M" })
        .to_string();
    match (target.date_naive() - now.date_naive()).num_days() {
        1 => format!("{time} tomorrow"),
        d if d > 1 => format!("{time} {}", target.format("%a")),
        _ => time,
    }
}

/// Next wall-clock occurrence of `hour:minute`, today or tomorrow.
///
/// A time that does not exist locally (the spring-forward gap) rolls to the
/// next day rather than firing at an imaginary hour.
pub fn next_occurrence(hour: u32, minute: u32, now: DateTime<Local>) -> DateTime<Local> {
    for offset in 0..2 {
        let Some(day) = now
            .date_naive()
            .checked_add_signed(Duration::days(offset))
        else {
            continue;
        };
        let Some(naive) = day.and_hms_opt(hour, minute, 0) else {
            continue;
        };
        if let Some(dt) = Local.from_local_datetime(&naive).earliest()
            && dt > now
        {
            return dt;
        }
    }
    now + Duration::hours(24)
}

/// Whole seconds until `target`, never 0 while it is still ahead.
pub fn seconds_until(target: DateTime<Local>, now: DateTime<Local>) -> u32 {
    ceil_secs(target - now).max(1) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap()
    }

    fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap()
    }

    fn plan(deadline: DateTime<Utc>, grace: u32) -> Plan {
        Plan {
            action: Action::Sleep,
            total: 600,
            deadline,
            grace,
            force: false,
            paused: None,
        }
    }

    #[test]
    fn next_occurrence_uses_today_when_still_ahead() {
        let now = local(2026, 3, 4, 9, 0, 0);
        assert_eq!(next_occurrence(23, 30, now), local(2026, 3, 4, 23, 30, 0));
    }

    #[test]
    fn next_occurrence_rolls_to_tomorrow_when_passed() {
        let now = local(2026, 3, 4, 23, 30, 0);
        assert_eq!(next_occurrence(23, 30, now), local(2026, 3, 5, 23, 30, 0));
    }

    #[test]
    fn seconds_until_is_never_zero_while_ahead() {
        let now = local(2026, 3, 4, 9, 0, 0);
        let target = now + Duration::milliseconds(400);
        assert_eq!(seconds_until(target, now), 1);
    }

    #[test]
    fn remaining_rounds_up_so_it_never_fires_early() {
        let now = utc(2026, 3, 4, 12, 0, 0);
        let p = plan(now + Duration::milliseconds(1400), 0);
        assert_eq!(p.remaining(now), 2);
        assert!(!p.due(now));
    }

    #[test]
    fn grace_counts_down_then_fires() {
        let now = utc(2026, 3, 4, 12, 0, 0);
        let p = plan(now, 15);
        assert!(p.in_grace(now));
        assert_eq!(p.remaining(now), 15);
        assert!(!p.due(now));
        assert!(p.due(now + Duration::seconds(15)));
    }

    #[test]
    fn paused_plan_never_fires() {
        let now = utc(2026, 3, 4, 12, 0, 0);
        let mut p = plan(now - Duration::hours(1), 0);
        p.paused = Some(90);
        assert!(!p.due(now));
        assert_eq!(p.remaining(now), 90);
        assert!(matches!(restore(p, now), Restored::Resume(_)));
    }

    #[test]
    fn restore_resumes_future_and_reports_past_as_missed() {
        let now = utc(2026, 3, 4, 12, 0, 0);
        assert!(matches!(
            restore(plan(now + Duration::minutes(5), 0), now),
            Restored::Resume(_)
        ));
        assert!(matches!(
            restore(plan(now - Duration::minutes(5), 0), now),
            Restored::Missed(_)
        ));
    }

    #[test]
    fn format_helpers_match_the_old_ui() {
        assert_eq!(format_hms(0), "00:00:00");
        assert_eq!(format_hms(3725), "01:02:05");
        assert_eq!(format_hms(-5), "00:00:00");
        assert_eq!(format_compact(3600), "1h");
        assert_eq!(format_compact(3900), "1h 5m");
        assert_eq!(format_compact(90), "1m 30s");
        assert_eq!(format_compact(45), "45s");
    }

    #[test]
    fn split_duration_carries_overflow() {
        assert_eq!(split_duration(90 * 60), (1, 30, 0));
        assert_eq!(split_duration(90), (0, 1, 30));
    }

    #[test]
    fn when_label_marks_tomorrow_and_weekday() {
        let now = local(2026, 3, 4, 9, 0, 0);
        assert_eq!(when_label(local(2026, 3, 4, 23, 0, 0), now, false), "23:00");
        assert_eq!(
            when_label(local(2026, 3, 5, 7, 0, 0), now, false),
            "07:00 tomorrow"
        );
        assert_eq!(
            when_label(local(2026, 3, 9, 7, 0, 0), now, true),
            "07:00:00 Mon"
        );
    }
}
