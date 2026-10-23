"""Behavior checks for the timer engine + settings + actions (no GUI)."""

from __future__ import annotations

import sys
from datetime import datetime, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from sleep_timer.timer import (
    TimerEngine,
    TimerState,
    format_hms,
    format_hms_compact,
    next_occurrence,
    seconds_until,
)


def test_format_hms() -> None:
    assert format_hms(0) == "00:00:00"
    assert format_hms(65) == "00:01:05"
    assert format_hms(3661) == "01:01:01"


def test_format_compact() -> None:
    assert format_hms_compact(45) == "45s"
    assert format_hms_compact(90) == "1m 30s"
    assert format_hms_compact(3600) == "1h"


def test_seconds_until_tomorrow_when_past() -> None:
    now = datetime(2026, 10, 2, 23, 0, 0)
    secs = seconds_until(22, 0, now=now)
    assert secs == 23 * 3600  # 22:00 tomorrow


def test_seconds_until_today() -> None:
    now = datetime(2026, 10, 2, 10, 0, 0)
    secs = seconds_until(11, 30, now=now)
    assert secs == 90 * 60


def test_seconds_until_rejects_bad() -> None:
    try:
        seconds_until(25, 0)
    except ValueError:
        pass
    else:
        raise AssertionError("expected ValueError")


def test_next_occurrence_rolls_forward() -> None:
    now = datetime(2026, 10, 2, 23, 0, 0)
    assert next_occurrence(22, 0, now=now) == datetime(2026, 10, 3, 22, 0)
    assert next_occurrence(23, 30, now=now) == datetime(2026, 10, 2, 23, 30)


def test_seconds_until_never_zero_ahead() -> None:
    # 0.5s before the target used to truncate to 0 and make start_schedule
    # reject a time the user had just confirmed.
    now = datetime(2026, 10, 2, 10, 59, 59, 500000)
    assert seconds_until(11, 0, now=now) == 1
    # At the target second the next occurrence is tomorrow.
    now = datetime(2026, 10, 2, 11, 0, 0)
    assert seconds_until(11, 0, now=now) == 24 * 3600


def test_engine_cancel_is_idempotent() -> None:
    fired: list[str] = []
    eng = TimerEngine()
    eng.set_callbacks(lambda _t: None, lambda k: fired.append(k))
    eng.start_countdown(5, "lock", local_grace_seconds=0)
    assert eng.is_active
    eng.cancel()
    eng.cancel()
    assert eng.state is TimerState.IDLE
    assert fired == []


def test_engine_fires_after_deadline() -> None:
    import time

    fired: list[str] = []
    eng = TimerEngine()
    eng.set_callbacks(lambda _t: None, lambda k: fired.append(k))
    eng.start_countdown(1, "lock", local_grace_seconds=0)
    assert eng._mono_deadline is not None
    eng._mono_deadline = time.monotonic() - 1
    eng.tick()
    assert fired == ["lock"]
    assert eng.state is TimerState.IDLE


def test_engine_pause_resume() -> None:
    fired: list[str] = []
    eng = TimerEngine()
    eng.set_callbacks(lambda _t: None, lambda k: fired.append(k))
    eng.start_countdown(60, "lock", local_grace_seconds=0)
    assert eng.pause()
    assert eng.is_paused
    assert eng.state is TimerState.PAUSED
    eng.tick()  # paused: no fire, no progress
    assert fired == []
    assert eng.resume()
    assert not eng.is_paused
    assert eng.is_active


def test_engine_extend() -> None:
    eng = TimerEngine()
    eng.set_callbacks(lambda _t: None, lambda _k: None)
    eng.start_countdown(60, "lock", local_grace_seconds=0)
    before = eng.total_seconds
    assert eng.extend(300)
    assert eng.total_seconds == before + 300
    eng.cancel()
    assert not eng.extend(60)


def test_engine_schedule_target() -> None:
    eng = TimerEngine()
    eng.set_callbacks(lambda _t: None, lambda _k: None)
    target = datetime.now() + timedelta(seconds=90)
    eng.start_schedule(23, 0, "lock", target=target)
    assert eng.is_active and eng.mode == "schedule"
    assert 88 <= eng.total_seconds <= 91
    eng.cancel()
    try:
        eng.start_schedule(23, 0, "lock", target=datetime.now() - timedelta(seconds=1))
    except ValueError:
        pass
    else:
        raise AssertionError("expected ValueError for a past target")


def test_engine_pause_clears_deadline() -> None:
    eng = TimerEngine()
    eng.set_callbacks(lambda _t: None, lambda _k: None)
    eng.start_countdown(60, "lock", local_grace_seconds=0)
    assert eng.pause()
    assert eng.ends_at is None
    assert eng.extend(300)  # extension while paused must not invent a deadline
    assert eng.ends_at is None
    assert eng.remaining_seconds == 360
    assert eng.resume()
    assert eng.ends_at is not None
    eng.cancel()


def test_engine_rejects_bad_durations() -> None:
    eng = TimerEngine()
    for bad in (0, -5):
        try:
            eng.start_countdown(bad, "lock")
        except ValueError:
            pass
        else:
            raise AssertionError(f"expected ValueError for {bad}")
    try:
        eng.start_schedule(25, 0, "lock")
    except ValueError:
        pass
    else:
        raise AssertionError("expected ValueError for hour=25")


def test_settings_coercion() -> None:
    from sleep_timer.settings import Settings

    s = Settings(hours="abc", minutes=999, action="nope", mode="nope")  # type: ignore[arg-type]
    s.clamp()
    assert s.hours == 0
    assert s.minutes == 59
    assert s.action == "shutdown"
    assert s.mode == "countdown"


def test_actions_preflight_no_crash() -> None:
    from sleep_timer import actions as power

    for key in power.ACTION_ORDER:
        ok, msg = power.preflight_check(key)
        assert isinstance(ok, bool) and isinstance(msg, str)
    assert power.action_label("shutdown") == "Shut down"
    assert power.action_label("bogus") == "bogus"
    exe = power.shutdown_exe()
    assert exe is None or exe.lower().endswith("\\system32\\shutdown.exe")


if __name__ == "__main__":
    test_format_hms()
    test_format_compact()
    test_seconds_until_tomorrow_when_past()
    test_seconds_until_today()
    test_seconds_until_rejects_bad()
    test_next_occurrence_rolls_forward()
    test_seconds_until_never_zero_ahead()
    test_engine_cancel_is_idempotent()
    test_engine_fires_after_deadline()
    test_engine_pause_resume()
    test_engine_extend()
    test_engine_schedule_target()
    test_engine_pause_clears_deadline()
    test_engine_rejects_bad_durations()
    test_settings_coercion()
    test_actions_preflight_no_crash()
    print("All checks passed.")
