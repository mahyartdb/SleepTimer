//! Core tests: the red-team patch rows as named cases plus the "fires
//! exactly once" invariant. All use TestClock — no sleeping, no Windows.

use crate::clock::{Clock, TestClock};
use crate::plan::{Action, Kind, MAX_AFTER_MS, MissedPolicy, Plan};
use crate::reducer::{Core, Effect, Event, State};

const START_WALL: i64 = 1_770_000_000_000; // some fixed epoch ms

fn core_armed_after(core: &mut Core, clock: &mut TestClock, secs: i64) -> Vec<Effect> {
    let plan = Plan::after(clock.mono_ms(), secs * 1000, Action::Sleep);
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
    // Fired at 9999 < 10000: must not execute or even start grace.
    assert!(fx.is_empty());
    assert_eq!(core.state(), State::Armed);

    clock.advance(1);
    let fx = core.handle(&clock, Event::TimerFired);
    assert_eq!(core.state(), State::Grace);
    assert!(!fx.iter().any(|e| matches!(e, Effect::Execute { .. })));

    clock.advance(15_000);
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
    let plan = Plan::after(clock.mono_ms(), 5_000, Action::Shutdown);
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
        uptime_at_write_ms: None,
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
        uptime_at_write_ms: None,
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
        uptime_at_write_ms: None,
    };
    let fx = core.handle(&clock, Event::LaunchReconcile(journal));
    assert_eq!(core.state(), State::Missed);
    assert!(!fx.iter().any(|e| matches!(e, Effect::Execute { .. })));
}

#[test]
fn launch_reconcile_after_plan_from_previous_boot_is_missed_not_resumed() {
    // QueryUnbiasedInterruptTime resets to 0 at every boot, so an After
    // deadline written by a previous boot is meaningless in this one: the
    // same number can read as "hours left" on a freshly booted machine.
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    // Last boot: the journal was written when uptime was 29.5h, for a
    // deadline 30min later. This boot: uptime is only 500s — the counter
    // reset, so "30h" no longer means anything.
    let written = 29 * 3600 * 1000 + 30 * 60 * 1000;
    clock.reboot(written);
    let plan = Plan::after(written, 30 * 60 * 1000, Action::Shutdown);
    let journal = crate::journal::Journal {
        version: 1,
        phase: crate::journal::Phase::Armed,
        plan: Some(plan),
        deadline: 30 * 3600 * 1000,
        consumed: false,
        last_clean_session_end_epoch_ms: None,
        uptime_at_write_ms: Some(written),
    };
    clock.reboot(500_000); // the PC rebooted since that was written
    let fx = core.handle(&clock, Event::LaunchReconcile(journal));
    assert_eq!(core.state(), State::Missed, "must not resume a foreign-boot deadline");
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::RearmTimer { .. })),
        "no timer may be armed from a previous boot's uptime"
    );
    clock.advance(29 * 3600 * 1000);
    let fx = core.handle(&clock, Event::TimerFired);
    assert!(!fx.iter().any(|e| matches!(e, Effect::Execute { .. })));
}

#[test]
fn launch_reconcile_after_plan_same_boot_resumes() {
    // The app was killed but the machine stayed up: the uptime deadline
    // is still valid and the wait resumes where it left off.
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 3600);
    clock.advance(600_000);
    let journal = core.journal().copied().unwrap();
    let mut relaunched = Core::new();
    let fx = relaunched.handle(&clock, Event::LaunchReconcile(journal));
    assert_eq!(relaunched.state(), State::Armed);
    assert!(matches!(fx[1], Effect::RearmTimer { deadline_ms, .. } if deadline_ms == 3600 * 1000));
    assert_eq!(relaunched.snapshot(&clock).remaining_secs, 50 * 60);
}

#[test]
fn launch_reconcile_paused_journal_resumes_paused_with_time_left() {
    // The app died while paused. The journal deadline is the pre-pause
    // one, so resuming Armed would un-pause the timer behind the user's
    // back (and fire early). It must come back Paused with the recorded
    // time left.
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 3600);
    clock.advance(20 * 60 * 1000);
    core.handle(&clock, Event::Pause);
    assert_eq!(core.state(), State::Paused);

    // Five minutes later, a fresh process reads the journal.
    let journal = core.journal().copied().unwrap();
    clock.advance(5 * 60 * 1000);
    let mut relaunched = Core::new();
    let fx = relaunched.handle(&clock, Event::LaunchReconcile(journal));
    assert_eq!(relaunched.state(), State::Paused);
    assert!(!fx.iter().any(|e| matches!(e, Effect::RearmTimer { .. })));
    assert_eq!(relaunched.snapshot(&clock).remaining_secs, 40 * 60);

    let fx = relaunched.handle(&clock, Event::ResumeTimer);
    assert!(matches!(fx[1], Effect::RearmTimer { deadline_ms, .. } if deadline_ms == clock.mono_ms() + 40 * 60 * 1000));
}

#[test]
fn launch_reconcile_grace_journal_fires_once_at_grace_end() {
    // The app died during the final warning. The grace end is the only
    // deadline that matters now; the plan's own deadline is long past and
    // must not re-trigger anything.
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 5);
    clock.advance(5_000);
    core.handle(&clock, Event::TimerFired);
    assert_eq!(core.state(), State::Grace);

    let journal = core.journal().copied().unwrap();
    clock.advance(4_000);
    let mut relaunched = Core::new();
    let fx = relaunched.handle(&clock, Event::LaunchReconcile(journal));
    assert_eq!(relaunched.state(), State::Grace);
    assert!(fx.iter().any(|e| matches!(e, Effect::RearmTimer { .. })));
    // Events that re-check the plan's deadline must not fire early.
    let fx = relaunched.handle(&clock, Event::TimeChanged);
    assert!(!fx.iter().any(|e| matches!(e, Effect::Execute { .. })));

    clock.advance(11_000);
    let fx = relaunched.handle(&clock, Event::TimerFired);
    assert_eq!(fx.iter().filter(|e| matches!(e, Effect::Execute { .. })).count(), 1);
}

#[test]
fn resume_updates_journal_deadline_and_phase() {
    // After pause → resume the journal must describe the *running* wait:
    // the old deadline with phase PausedLeft would bring the timer back
    // paused (with the pre-resume time left) after a crash.
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 3600);
    clock.advance(600_000);
    core.handle(&clock, Event::Pause);
    clock.advance(300_000); // paused for 5 minutes
    core.handle(&clock, Event::ResumeTimer);

    let journal = core.journal().copied().unwrap();
    assert_eq!(journal.phase, crate::journal::Phase::Armed);
    assert_eq!(journal.deadline, 900_000 + 3_000_000, "now + time left at resume");
    assert_eq!(core.plan().map(|p| p.deadline_of()), Some(journal.deadline));

    // A crash right after resume resumes the running wait, not Paused.
    clock.advance(60_000);
    let mut relaunched = Core::new();
    relaunched.handle(&clock, Event::LaunchReconcile(journal));
    assert_eq!(relaunched.state(), State::Armed);
    assert_eq!(relaunched.snapshot(&clock).remaining_secs, 50 * 60 - 60);
}

#[test]
fn extend_adds_five_minutes_in_both_states_and_domains() {
    // +5 min must work while Armed and while Paused (the UI enables the
    // button in both), and must keep a paused timer paused.
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 600);
    clock.advance(100_000);
    core.handle(&clock, Event::Extend(300_000));
    assert_eq!(core.state(), State::Armed);
    assert_eq!(core.snapshot(&clock).remaining_secs, 500 + 300);
    assert_eq!(core.journal().map(|j| j.deadline), Some(900_000));

    core.handle(&clock, Event::Pause);
    let before = core.snapshot(&clock).remaining_secs;
    core.handle(&clock, Event::Extend(300_000));
    assert_eq!(core.state(), State::Paused, "extend must not un-pause");
    assert_eq!(core.snapshot(&clock).remaining_secs, before + 300);

    // At plans extend on the wall clock too.
    let mut core = Core::new();
    let at = Plan::at(START_WALL + 600_000, Action::Lock);
    core.handle(&clock, Event::Arm(at));
    core.handle(&clock, Event::Extend(300_000));
    assert_eq!(core.plan().map(|p| p.deadline_of()), Some(START_WALL + 900_000));
}

#[test]
fn os_grace_abort_releases_executing_via_executed_event() {
    // The contract the shell's OS-grace Cancel relies on: Cancel is a
    // no-op once Executing (the OS call already ran), so aborting the
    // 60s shutdown window must go through Event::Executed — anything
    // else strands the core in Executing and locks out new timers.
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let plan = Plan::after(clock.mono_ms(), 1_000, Action::Shutdown);
    core.handle(&clock, Event::Arm(plan));
    clock.advance(1_000);
    core.handle(&clock, Event::TimerFired);
    assert_eq!(core.state(), State::Executing);

    // The shell's panic button during the OS window: no effect.
    let fx = core.handle(&clock, Event::Cancel);
    assert!(fx.is_empty());
    assert_eq!(core.state(), State::Executing);

    // AbortSystemShutdownW succeeded → shell reports Executed.
    let fx = core.handle(&clock, Event::Executed);
    assert_eq!(core.state(), State::Idle);
    assert!(fx.iter().any(|e| matches!(e, Effect::PersistJournal)));
    assert!(core.journal().is_some_and(|j| j.phase == crate::journal::Phase::Clean));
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
        uptime_at_write_ms: None,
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
fn after_plan_total_and_progress_use_duration_not_uptime() {
    let mut clock = TestClock::new(START_WALL);
    clock.advance(50 * 3600 * 1000);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 60);
    let snap = core.snapshot(&clock);
    assert_eq!(snap.total_secs, 60);
    assert!(snap.progress < 0.05, "progress starts near zero: {}", snap.progress);
    clock.advance(30_000);
    let snap = core.snapshot(&clock);
    assert!((snap.progress - 0.5).abs() < 0.05);
}

#[test]
fn suspend_confirms_sleep_and_hibernate_and_returns_to_idle() {
    for action in [Action::Sleep, Action::Hibernate] {
        let mut clock = TestClock::new(START_WALL);
        let mut core = Core::new();
        let plan = Plan::after(clock.mono_ms(), 5_000, action);
        core.handle(&clock, Event::Arm(plan));
        clock.advance(5_000);
        core.handle(&clock, Event::TimerFired);
        clock.advance(15_000);
        core.handle(&clock, Event::TimerFired);
        assert_eq!(core.state(), State::Executing);

        let fx = core.handle(&clock, Event::SuspendBegin);
        assert_eq!(core.state(), State::Idle, "{action:?} suspend confirms execution");
        assert!(
            core.journal()
                .is_some_and(|j| j.phase == crate::journal::Phase::Clean),
            "{action:?} journal cleaned on suspend"
        );
        assert!(fx.iter().any(|e| matches!(e, Effect::PersistJournal)));

        // Resume must not resurrect anything.
        let fx = core.handle(&clock, Event::SuspendEnd { slept_ms: 60_000 });
        assert_eq!(core.state(), State::Idle);
        assert!(fx.is_empty());
    }
}

#[test]
fn run_missed_now_sleep_is_confirmed_by_suspend() {
    let clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let plan = Plan::at(START_WALL - 60_000, Action::Sleep);
    let journal = crate::journal::Journal {
        version: 1,
        phase: crate::journal::Phase::Armed,
        plan: Some(plan),
        deadline: START_WALL - 60_000,
        consumed: false,
        last_clean_session_end_epoch_ms: None,
        uptime_at_write_ms: None,
    };
    core.handle(&clock, Event::LaunchReconcile(journal));
    assert_eq!(core.state(), State::Missed);

    let fx = core.run_missed_now();
    assert!(fx.iter().any(|e| matches!(e, Effect::Execute { action: Action::Sleep })));
    assert_eq!(core.state(), State::Executing);
    core.handle(&clock, Event::SuspendBegin);
    assert_eq!(core.state(), State::Idle);
    assert!(core.journal().is_some_and(|j| j.phase == crate::journal::Phase::Clean));
}

#[test]
fn timer_fire_before_deadline_is_ignored_without_grace() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let plan = Plan::after(clock.mono_ms(), 10_000, Action::Shutdown);
    core.handle(&clock, Event::Arm(plan));
    clock.advance(9_999);
    let fx = core.handle(&clock, Event::TimerFired);
    assert!(fx.is_empty());
    assert_eq!(core.state(), State::Armed);

    clock.advance(1);
    let fx = core.handle(&clock, Event::TimerFired);
    assert!(fx.iter().any(|e| matches!(e, Effect::Execute { .. })));
    assert_eq!(core.state(), State::Executing);
}

#[test]
fn grace_timer_early_is_ignored_until_grace_deadline() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 10);
    clock.advance(10_000);
    core.handle(&clock, Event::TimerFired);
    assert_eq!(core.state(), State::Grace);

    clock.advance(5_000);
    let fx = core.handle(&clock, Event::TimerFired);
    assert!(fx.is_empty());
    assert_eq!(core.state(), State::Grace);

    clock.advance(10_000);
    let fx = core.handle(&clock, Event::TimerFired);
    assert!(fx.iter().any(|e| matches!(e, Effect::Execute { .. })));
    assert_eq!(core.state(), State::Executing);
}

#[test]
fn grace_snapshot_counts_down() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    core_armed_after(&mut core, &mut clock, 5);
    clock.advance(5_000);
    core.handle(&clock, Event::TimerFired);
    assert_eq!(core.state(), State::Grace);
    assert_eq!(core.snapshot(&clock).remaining_secs, 15);
    clock.advance(5_000);
    assert_eq!(core.snapshot(&clock).remaining_secs, 10);
    assert_eq!(core.snapshot(&clock).progress, 1.0);
}

#[test]
fn media_ended_triggers_sleep_grace_and_shutdown_immediately() {
    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let plan = Plan::after(clock.mono_ms(), 6 * 3600 * 1000, Action::Sleep);
    core.handle(&clock, Event::Arm(plan));
    clock.advance(1_000);
    assert!(core.handle(&clock, Event::MediaEnded).is_empty());
    assert_eq!(core.state(), State::Armed);

    let plan = Plan::after(clock.mono_ms(), 6 * 3600 * 1000, Action::Sleep).with_media_end();
    core.handle(&clock, Event::Arm(plan));
    clock.advance(1_000);
    let fx = core.handle(&clock, Event::MediaEnded);
    assert_eq!(core.state(), State::Grace);
    assert!(!fx.iter().any(|e| matches!(e, Effect::Execute { .. })));
    clock.advance(15_000);
    let fx = core.handle(&clock, Event::TimerFired);
    assert!(fx.iter().any(|e| matches!(e, Effect::Execute { action: Action::Sleep })));

    let mut clock = TestClock::new(START_WALL);
    let mut core = Core::new();
    let plan = Plan::after(clock.mono_ms(), 6 * 3600 * 1000, Action::Shutdown).with_media_end();
    core.handle(&clock, Event::Arm(plan));
    clock.advance(1_000);
    let fx = core.handle(&clock, Event::MediaEnded);
    assert_eq!(core.state(), State::Executing);
    assert!(fx.iter().any(|e| matches!(e, Effect::Execute { action: Action::Shutdown })));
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
    let plan = Plan::after(clock.mono_ms(), 60_000, Action::Shutdown);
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
    clock.advance(15_000);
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
    let plan = Plan::after(clock.mono_ms(), MAX_AFTER_MS, Action::Shutdown);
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
    let plan = Plan::at(123, Action::Hibernate)
        .with_policy(MissedPolicy::FireLate)
        .with_media_end();
    let text = serde_json::to_string(&plan).unwrap();
    let back: Plan = serde_json::from_str(&text).unwrap();
    assert_eq!(back, plan);
    assert!(text.contains("fire_late"));
    assert!(back.media_end);

    // Journals written before media_end existed still deserialize.
    let legacy = r#"{"kind":{"at":{"epoch_ms":123}},"action":"sleep","missed_policy":"notify_only","total_ms":0}"#;
    let from_legacy: Plan = serde_json::from_str(legacy).unwrap();
    assert!(!from_legacy.media_end);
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
