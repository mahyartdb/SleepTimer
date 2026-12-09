//! Core tests: the red-team patch rows as named cases plus the "fires
//! exactly once" invariant. All use TestClock — no sleeping, no Windows.

use crate::clock::{Clock, TestClock};
use crate::plan::{Action, Kind, MAX_AFTER_MS, MissedPolicy, Plan};
use crate::reducer::{Core, Effect, Event, State};

const START_WALL: i64 = 1_770_000_000_000; // some fixed epoch ms

fn core_armed_after(core: &mut Core, clock: &mut TestClock, secs: i64) -> Vec<Effect> {
    let plan = Plan::after(clock.mono_ms() + secs * 1000, Action::Sleep);
    core.handle(clock, Event::Arm(plan))
}

#[test]
fn arm_then_fire_with_no_grace_executes_exactly_once() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let fx = core_armed_after(&mut core, &mut clock, 10);
    assert!(matches!(fx[0], Effect::PersistJournal));
    assert!(matches!(fx[1], Effect::RearmTimer { .. }));

    clock.advance(9_999);
    let fx = core.handle(&clock, Event::TimerFired);
    // Timer fired 1ms early relative to a ceil'd UI? No: deadline is
    // absolute ms; fired at 9999 < 10000 must NOT execute. Armed state
    // ignores stale fire — platform timer only signals at deadline, but
    // the reducer still defends.
    assert!(!fx.iter().any(|e| matches!(e, Effect::Execute { .. })));

    clock.advance(1);
    let fx = core.handle(&clock, Event::TimerFired);
    assert_eq!(
        fx.iter()
            .filter(|e| matches!(e, Effect::Execute { .. }))
            .count(),
        1,
        "exactly one Execute"
    );
    assert_eq!(core.state(), State::Executing);

    // Re-signals are idempotent.
    let fx = core.handle(&clock, Event::TimerFired);
    assert!(fx.is_empty() || !fx.iter().any(|e| matches!(e, Effect::Execute { .. })));
}

#[test]
fn sleep_action_enters_grace_then_fires() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 5);
    clock.advance(5_000);
    let fx = core.handle(&clock, Event::TimerFired);
    assert_eq!(core.state(), State::Grace, "sleep gets a 15s grace");
    assert!(!fx.iter().any(|e| matches!(e, Effect::Execute { .. })));

    // Cancel still works during grace.
    let fx = core.handle(&clock, Event::Cancel);
    assert!(fx.iter().any(|e| matches!(e, Effect::StopTimer)));
    assert_eq!(core.state(), State::Idle);
    assert!(core.journal().is_some_and(|j| !j.consumed));
}

#[test]
fn shutdown_has_no_local_grace() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let plan = Plan::after(clock.mono_ms() + 5_000, Action::Shutdown);
    core.handle(&clock, Event::Arm(plan));
    clock.advance(5_000);
    let fx = core.handle(&clock, Event::TimerFired);
    assert_eq!(core.state(), State::Executing);
    assert!(matches!(
        fx.last(),
        Some(Effect::Execute {
            action: Action::Shutdown
        })
    ));
}

#[test]
fn pause_freezes_and_resume_reanchors_both_clock_domains() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 100);

    clock.advance(10_000);
    let fx = core.handle(&clock, Event::Pause);
    assert_eq!(core.state(), State::Paused);
    assert!(fx.iter().any(|e| matches!(e, Effect::StopTimer)));

    // Time passes while paused — deadline must not move.
    clock.advance(500_000);
    let fx = core.handle(&clock, Event::ResumeTimer);
    assert_eq!(core.state(), State::Armed);
    assert!(
        matches!(fx[1], Effect::RearmTimer { deadline_ms, .. } if deadline_ms == clock.mono_ms() + 90_000)
    );

    // Paused timers ignore TimerFired (no timer armed anyway).
    core.handle(&clock, Event::Pause);
    let fx = core.handle(&clock, Event::TimerFired);
    assert!(!fx.iter().any(|e| matches!(e, Effect::Execute { .. })));
}

#[test]
fn at_plan_suspend_past_deadline_defaults_to_notify_only() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let plan = Plan::at(START_WALL + 60_000, Action::Shutdown);
    core.handle(&clock, Event::Arm(plan));

    // Machine suspends for 2 hours.
    clock.advance_suspend(2 * 3600 * 1000);
    let fx = core.handle(&clock, Event::SuspendBegin);
    assert!(fx.is_empty(), "suspend during Armed is only observed");

    clock.resume();
    let fx = core.handle(
        &clock,
        Event::SuspendEnd {
            slept_ms: 2 * 3600 * 1000,
        },
    );
    assert_eq!(core.state(), State::Missed, "NotifyOnly default");
    assert!(!fx.iter().any(|e| matches!(e, Effect::Execute { .. })));
    assert!(fx.iter().any(|e| matches!(e, Effect::NotifyPlanMissed)));
}

#[test]
fn fire_late_policy_executes_within_cap_only() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let plan = Plan::at(START_WALL + 60_000, Action::Shutdown).with_policy(MissedPolicy::FireLate);
    core.handle(&clock, Event::Arm(plan));

    // 10 minutes late: within the 30-minute cap → executes.
    clock.advance_suspend(10 * 60 * 1000);
    clock.resume();
    let fx = core.handle(
        &clock,
        Event::SuspendEnd {
            slept_ms: 10 * 60 * 1000,
        },
    );
    assert!(fx.iter().any(|e| matches!(e, Effect::Execute { .. })));
}

#[test]
fn fire_late_beyond_cap_becomes_missed() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let plan = Plan::at(START_WALL + 60_000, Action::Shutdown).with_policy(MissedPolicy::FireLate);
    core.handle(&clock, Event::Arm(plan));

    clock.advance_suspend(45 * 60 * 1000);
    clock.resume();
    let fx = core.handle(
        &clock,
        Event::SuspendEnd {
            slept_ms: 45 * 60 * 1000,
        },
    );
    assert_eq!(core.state(), State::Missed);
    assert!(!fx.iter().any(|e| matches!(e, Effect::Execute { .. })));
}

#[test]
fn after_plan_survives_suspend_deadline_paused() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 3600);

    // Suspend 30 min of a 60 min timer; unbiased clock stands still.
    clock.advance_suspend(30 * 60 * 1000);
    clock.resume();
    let fx = core.handle(
        &clock,
        Event::SuspendEnd {
            slept_ms: 30 * 60 * 1000,
        },
    );
    assert_eq!(core.state(), State::Armed);
    assert!(!fx.iter().any(|e| matches!(e, Effect::Execute { .. })));
    assert_eq!(core.snapshot(&clock).remaining_secs, 3600);
}

#[test]
fn suspend_during_grace_never_fires_on_wake() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 5);
    clock.advance(5_000);
    core.handle(&clock, Event::TimerFired);
    assert_eq!(core.state(), State::Grace);

    clock.advance_suspend(60_000);
    core.handle(&clock, Event::SuspendBegin);
    clock.resume();
    let fx = core.handle(&clock, Event::SuspendEnd { slept_ms: 60_000 });
    assert_eq!(core.state(), State::Missed);
    assert!(!fx.iter().any(|e| matches!(e, Effect::Execute { .. })));
}

#[test]
fn session_ending_never_executes() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 60);
    let fx = core.handle(&clock, Event::SessionEnding);
    assert!(!fx.iter().any(|e| matches!(e, Effect::Execute { .. })));
    assert_eq!(core.state(), State::Idle);
    assert!(
        core.journal()
            .is_some_and(|j| j.phase == crate::journal::Phase::Clean)
    );
}

#[test]
fn launch_reconcile_resumes_future_plan() {
    let clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    // Journal left by a previous crash: armed, deadline ahead.
    let plan = Plan::at(START_WALL + 600_000, Action::Shutdown);
    let journal = crate::journal::Journal {
        version: 1,
        phase: crate::journal::Phase::Armed,
        plan: Some(plan),
        deadline: START_WALL + 600_000,
        consumed: false,
        last_clean_session_end_epoch_ms: None,
    };
    let fx = core.handle(&clock, Event::LaunchReconcile(journal));
    assert_eq!(core.state(), State::Armed);
    assert!(fx.iter().any(|e| matches!(e, Effect::RearmTimer { .. })));
}

#[test]
fn launch_reconcile_consumed_is_silent_boot_loop_guard() {
    let clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let plan = Plan::at(START_WALL - 600_000, Action::Shutdown);
    let journal = crate::journal::Journal {
        version: 1,
        phase: crate::journal::Phase::Consumed,
        plan: Some(plan),
        deadline: START_WALL - 600_000,
        consumed: true,
        last_clean_session_end_epoch_ms: None,
    };
    let fx = core.handle(&clock, Event::LaunchReconcile(journal));
    assert_eq!(core.state(), State::Idle);
    assert!(!fx.iter().any(|e| matches!(e, Effect::Execute { .. })));
}

#[test]
fn launch_reconcile_past_deadline_becomes_missed_not_fired() {
    let clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let plan = Plan::at(START_WALL - 600_000, Action::Shutdown);
    let journal = crate::journal::Journal {
        version: 1,
        phase: crate::journal::Phase::Armed,
        plan: Some(plan),
        deadline: START_WALL - 600_000,
        consumed: false,
        last_clean_session_end_epoch_ms: None,
    };
    let fx = core.handle(&clock, Event::LaunchReconcile(journal));
    assert_eq!(core.state(), State::Missed);
    assert!(!fx.iter().any(|e| matches!(e, Effect::Execute { .. })));
}

#[test]
fn missed_prompt_ack_then_rearm_supersedes() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let plan = Plan::at(START_WALL - 1000, Action::Sleep);
    let journal = crate::journal::Journal {
        version: 1,
        phase: crate::journal::Phase::Armed,
        plan: Some(plan),
        deadline: START_WALL - 1000,
        consumed: false,
        last_clean_session_end_epoch_ms: None,
    };
    core.handle(&clock, Event::LaunchReconcile(journal));
    assert_eq!(core.state(), State::Missed);

    // Dismiss.
    let fx = core.acknowledge_missed();
    assert_eq!(core.state(), State::Idle);
    assert!(fx.iter().any(|e| matches!(e, Effect::PersistJournal)));

    // Arm a new plan immediately: no ghost state.
    let fx = core_armed_after(&mut core, &mut clock, 60);
    assert_eq!(core.state(), State::Armed);
    assert!(fx.iter().any(|e| matches!(e, Effect::RearmTimer { .. })));
}

#[test]
fn battery_low_swaps_sleep_to_hibernate() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 60);
    let fx = core.handle(&clock, Event::BatteryLow { percent: 10 });
    assert!(fx.iter().any(|e| matches!(e, Effect::PersistJournal)));
    assert_eq!(core.plan().map(|p| p.action), Some(Action::Hibernate));
}

#[test]
fn battery_low_leaves_shutdown_alone() {
    let clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let plan = Plan::after(clock.mono_ms() + 60_000, Action::Shutdown);
    core.handle(&clock, Event::Arm(plan));
    core.handle(&clock, Event::BatteryLow { percent: 5 });
    assert_eq!(core.plan().map(|p| p.action), Some(Action::Shutdown));
}

#[test]
fn sleep_refusal_stands_down_cleanly() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 5);
    clock.advance(5_000);
    core.handle(&clock, Event::TimerFired);
    core.handle(&clock, Event::TimerFired); // grace over → executing
    assert_eq!(core.state(), State::Executing);
    let fx = core.handle(&clock, Event::SleepNotConfirmed);
    assert_eq!(core.state(), State::Idle);
    assert!(fx.iter().any(|e| matches!(e, Effect::NotifySleepRefused)));
}

#[test]
fn max_duration_is_accepted() {
    let clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let plan = Plan::after(clock.mono_ms() + MAX_AFTER_MS, Action::Shutdown);
    let fx = core.handle(&clock, Event::Arm(plan));
    assert!(matches!(fx[1], Effect::RearmTimer { .. }));
}

#[test]
fn journal_progresses_through_phases() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 5);
    assert!(
        core.journal()
            .is_some_and(|j| j.phase == crate::journal::Phase::Armed)
    );
    clock.advance(5_000);
    core.handle(&clock, Event::TimerFired);
    assert!(
        core.journal()
            .is_some_and(|j| j.phase == crate::journal::Phase::Grace)
    );
    clock.advance(15_000);
    core.handle(&clock, Event::TimerFired);
    assert!(core.journal().is_some_and(|j| j.consumed));
}

#[test]
fn remaining_never_fires_a_second_early() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 10);
    clock.advance(9_001);
    assert_eq!(core.snapshot(&clock).remaining_secs, 1);
    clock.advance(999);
    assert_eq!(core.snapshot(&clock).remaining_secs, 0);
}

#[test]
fn kind_roundtrips_through_serde() {
    let plan = Plan::at(123, Action::Hibernate).with_policy(MissedPolicy::FireLate);
    let text = serde_json::to_string(&plan).unwrap();
    let back: Plan = serde_json::from_str(&text).unwrap();
    assert_eq!(back, plan);
    assert!(text.contains("fire_late"));
}

#[test]
fn at_deadline_survives_clock_domain_confusion() {
    // An At plan reads the wall clock; an After plan reads the unbiased
    // clock. This is the dual-clock authority invariant.
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let at = Plan::at(START_WALL + 5_000, Action::Lock);
    core.handle(&clock, Event::Arm(at));
    clock.advance(4_999); // wall and mono both move normally
    assert_eq!(core.snapshot(&clock).remaining_secs, 1);

    // Suspend pauses unbiased time only: At plans keep counting down.
    clock.advance_suspend(3_000);
    clock.resume();
    assert_eq!(core.snapshot(&clock).remaining_secs, 0);
    let _ = Kind::At { epoch_ms: 0 }; // keep import honest if refactors come
}
