"""Countdown / schedule timer engine. One source of mutable timer state.

Design notes (Windows edge cases):
- Countdown mode uses :func:`time.monotonic` so a user tweaking the system
  clock (or an NTP correction / DST flip) cannot shorten or stretch the wait.
- Schedule mode ("at HH:MM") is wall-clock by definition; its deadline is
  computed once at start so later clock tweaks do not move the target.
- Remaining time uses ``ceil`` so the UI never shows 00:00:01 for a full
  second after only 0.1s elapsed, and never fires a second early.
- If the PC sleeps through the deadline (lid closed, Modern Standby), the
  next :meth:`tick` after resume fires immediately instead of hanging.
"""

from __future__ import annotations

import math
import time
from dataclasses import dataclass
from datetime import datetime, timedelta
from enum import Enum, auto
from typing import Callable


class TimerState(Enum):
    IDLE = auto()
    RUNNING = auto()
    PAUSED = auto()
    LOCAL_GRACE = auto()  # sleep/hibernate/lock final seconds before OS call


@dataclass
class TickInfo:
    state: TimerState
    remaining_seconds: int
    total_seconds: int
    in_warn_window: bool
    action_key: str
    mode: str  # countdown | schedule
    paused: bool = False

    @property
    def progress(self) -> float:
        """0.0 (just started) .. 1.0 (done)."""
        if self.total_seconds <= 0:
            return 0.0
        done = self.total_seconds - self.remaining_seconds
        return max(0.0, min(1.0, done / self.total_seconds))


OnTick = Callable[[TickInfo], None]
OnFire = Callable[[str], None]  # action_key


class TimerEngine:
    """Single mutable timer. UI polls via :meth:`tick` ~4x/sec."""

    def __init__(self) -> None:
        self.state = TimerState.IDLE
        self.action_key = "shutdown"
        self.mode = "countdown"
        self.remaining_seconds = 0
        self.total_seconds = 0
        self.warn_seconds = 60
        self.local_grace_seconds = 0
        self.ends_at: datetime | None = None
        self._mono_deadline: float | None = None
        self._wall_deadline: datetime | None = None
        self._grace_mono_deadline: float | None = None
        self._paused_remaining: float = 0.0
        self._on_tick: OnTick | None = None
        self._on_fire: OnFire | None = None

    def set_callbacks(self, on_tick: OnTick, on_fire: OnFire) -> None:
        self._on_tick = on_tick
        self._on_fire = on_fire

    @property
    def is_active(self) -> bool:
        return self.state in (TimerState.RUNNING, TimerState.LOCAL_GRACE, TimerState.PAUSED)

    @property
    def is_paused(self) -> bool:
        return self.state is TimerState.PAUSED

    @property
    def progress(self) -> float:
        if self.total_seconds <= 0:
            return 0.0
        done = self.total_seconds - self.remaining_seconds
        return max(0.0, min(1.0, done / self.total_seconds))

    # -- start ----------------------------------------------------------

    def start_countdown(
        self,
        seconds: int,
        action_key: str,
        *,
        warn_seconds: int = 60,
        local_grace_seconds: int = 0,
    ) -> None:
        if seconds <= 0:
            raise ValueError("Duration must be positive")
        if seconds > 99 * 3600 + 59 * 60 + 59:
            raise ValueError("Duration is too long (max 99:59:59)")
        self._begin(float(seconds), action_key, "countdown", warn_seconds, local_grace_seconds)

    def start_schedule(
        self,
        hour: int,
        minute: int,
        action_key: str,
        *,
        target: datetime | None = None,
        warn_seconds: int = 60,
        local_grace_seconds: int = 0,
    ) -> None:
        if not (0 <= hour <= 23 and 0 <= minute <= 59):
            raise ValueError("Hour must be 0-23 and minute 0-59")
        # Callers pass the target they showed in the confirm dialog so the
        # deadline cannot roll forward while the user is reading it.
        if target is None:
            target = next_occurrence(hour, minute)
        seconds = (target - datetime.now()).total_seconds()
        if seconds <= 0:
            raise ValueError("That time has already passed")
        self._begin(seconds, action_key, "schedule", warn_seconds, local_grace_seconds)

    def _begin(
        self,
        seconds: float,
        action_key: str,
        mode: str,
        warn_seconds: int,
        local_grace_seconds: int,
    ) -> None:
        self.cancel()
        self.action_key = action_key
        self.mode = mode
        self.warn_seconds = max(1, int(warn_seconds))
        self.local_grace_seconds = max(0, int(local_grace_seconds))
        run_seconds = max(1, int(math.ceil(seconds)))
        self.total_seconds = run_seconds
        self.remaining_seconds = run_seconds
        now_wall = datetime.now()
        self._wall_deadline = now_wall + timedelta(seconds=run_seconds)
        self._mono_deadline = time.monotonic() + run_seconds
        self.ends_at = self._wall_deadline
        self._grace_mono_deadline = None
        self._paused_remaining = 0.0
        self.state = TimerState.RUNNING
        self._emit_tick()

    # -- control ---------------------------------------------------------

    def cancel(self) -> None:
        self.state = TimerState.IDLE
        self._mono_deadline = None
        self._wall_deadline = None
        self._grace_mono_deadline = None
        self._paused_remaining = 0.0
        self.remaining_seconds = 0
        self.ends_at = None

    def pause(self) -> bool:
        """Freeze the timer. Returns True if it actually paused."""
        if self.state is TimerState.RUNNING:
            left = self._mono_left()
            self._paused_remaining = max(0.0, left)
            self.remaining_seconds = int(math.ceil(self._paused_remaining))
            self.ends_at = None  # no deadline while frozen; resume recomputes
            self.state = TimerState.PAUSED
            self._emit_tick()
            return True
        return False

    def resume(self) -> bool:
        """Resume after :meth:`pause`. Returns True if it resumed."""
        if self.state is TimerState.PAUSED:
            remaining = max(1.0, self._paused_remaining) if self._paused_remaining > 0 else 1.0
            self._mono_deadline = time.monotonic() + remaining
            self._wall_deadline = datetime.now() + timedelta(seconds=remaining)
            self.ends_at = self._wall_deadline
            # Keep original total so progress does not jump.
            self._grace_mono_deadline = None
            self.state = TimerState.RUNNING
            self._emit_tick()
            return True
        return False

    def extend(self, seconds: int) -> bool:
        """Add time while running/paused. Returns False when idle."""
        if self.state not in (TimerState.RUNNING, TimerState.PAUSED):
            return False
        if seconds <= 0:
            raise ValueError("Extension must be positive")
        if self.state is TimerState.PAUSED:
            self._paused_remaining += seconds
            self.total_seconds += seconds
            self.remaining_seconds = int(math.ceil(self._paused_remaining))
            # Shift the wall target too so "ends at" stays truthful.
            if self.ends_at is not None:
                self.ends_at = self.ends_at + timedelta(seconds=seconds)
            self._emit_tick()
            return True
        # RUNNING (not grace — extending during final grace is confusing, ignore then)
        if self._mono_deadline is None:
            return False
        self._mono_deadline += seconds
        if self._wall_deadline is not None:
            self._wall_deadline = self._wall_deadline + timedelta(seconds=seconds)
            self.ends_at = self._wall_deadline
        self.total_seconds += seconds
        self.remaining_seconds = int(math.ceil(self._mono_left()))
        self._emit_tick()
        return True

    # -- polling ----------------------------------------------------------

    def tick(self) -> None:
        """Advance state. Call ~4x/sec from the UI thread."""
        if self.state is TimerState.IDLE or self.state is TimerState.PAUSED:
            return

        if self.state is TimerState.RUNNING:
            left = self._mono_left()
            # Wall-clock safety net: if the machine slept through the whole
            # wait (monotonic paused on some platforms) the wall deadline is
            # long past — fire instead of waiting out a second full duration.
            if self._wall_deadline is not None:
                wall_left = (self._wall_deadline - datetime.now()).total_seconds()
                if wall_left <= -5 and left > 5:
                    # Slept past the deadline: collapse to firing now.
                    left = 0.0
            self.remaining_seconds = max(0, int(math.ceil(left)) if left > 0 else 0)
            self._emit_tick()
            if left <= 0:
                self._enter_grace_or_fire()
            return

        if self.state is TimerState.LOCAL_GRACE:
            assert self._grace_mono_deadline is not None
            left = self._grace_mono_deadline - time.monotonic()
            self.remaining_seconds = max(0, int(math.ceil(left)) if left > 0 else 0)
            self._emit_tick()
            if left <= 0:
                self._fire()

    def _mono_left(self) -> float:
        if self._mono_deadline is None:
            return 0.0
        return self._mono_deadline - time.monotonic()

    # -- internals --------------------------------------------------------

    def _enter_grace_or_fire(self) -> None:
        if self.local_grace_seconds > 0:
            self.state = TimerState.LOCAL_GRACE
            self.remaining_seconds = self.local_grace_seconds
            self._grace_mono_deadline = time.monotonic() + self.local_grace_seconds
            self._emit_tick()
            return
        self._fire()

    def _fire(self) -> None:
        key = self.action_key
        self.cancel()
        if self._on_fire:
            self._on_fire(key)

    def _emit_tick(self) -> None:
        if not self._on_tick:
            return
        in_warn = self.is_active and self.remaining_seconds <= self.warn_seconds
        self._on_tick(
            TickInfo(
                state=self.state,
                remaining_seconds=self.remaining_seconds,
                total_seconds=self.total_seconds,
                in_warn_window=in_warn,
                action_key=self.action_key,
                mode=self.mode,
                paused=self.state is TimerState.PAUSED,
            )
        )


def next_occurrence(hour: int, minute: int, *, now: datetime | None = None) -> datetime:
    """Next wall-clock date at HH:MM:00 (today, or tomorrow once passed)."""
    now = now or datetime.now()
    if not (0 <= hour <= 23 and 0 <= minute <= 59):
        raise ValueError("Hour must be 0-23 and minute 0-59")
    target = now.replace(hour=hour, minute=minute, second=0, microsecond=0)
    if target <= now:
        target += timedelta(days=1)
    return target


def seconds_until(hour: int, minute: int, *, now: datetime | None = None) -> int:
    """Whole seconds until the next occurrence of HH:MM (always >= 1)."""
    now = now or datetime.now()
    target = next_occurrence(hour, minute, now=now)
    # ceil: never report 0 while the target is still ahead (which used to
    # make start_schedule reject a time the user had just confirmed).
    return max(1, int(math.ceil((target - now).total_seconds())))


def format_hms(seconds: int) -> str:
    seconds = max(0, int(seconds))
    h, rem = divmod(seconds, 3600)
    m, s = divmod(rem, 60)
    return f"{h:02d}:{m:02d}:{s:02d}"


def format_hms_compact(seconds: int) -> str:
    """1h 5m / 5m 30s / 45s for status lines."""
    seconds = max(0, int(seconds))
    h, rem = divmod(seconds, 3600)
    m, s = divmod(rem, 60)
    if h:
        return f"{h}h {m}m" if m else f"{h}h"
    if m:
        return f"{m}m {s:02d}s" if s else f"{m}m"
    return f"{s}s"
