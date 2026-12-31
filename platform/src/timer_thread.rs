//! The kernel-driven deadline thread. Owns a waitable timer; the UI can
//! stall, freeze, or crash without moving the deadline. Reads a shared
//! command and emits Events through a channel.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use sleep_timer_core::{Clock, Event};

struct TimerState {
    /// 0 = disarmed. Absolute deadline in the domain chosen by `is_wall`.
    deadline_ms: i64,
    is_wall: bool,
}

/// Shared between shell and timer thread. The shell writes a deadline; the
/// thread sleeps on a condition variable until it or a re-arm wakes it.
pub struct TimerShared {
    state: Mutex<TimerState>,
    wake: Condvar,
}

impl TimerShared {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(TimerState {
                deadline_ms: 0,
                is_wall: false,
            }),
            wake: Condvar::new(),
        })
    }

    pub fn arm(&self, deadline_ms: i64, is_wall: bool) {
        let mut state = self.lock();
        state.deadline_ms = deadline_ms.max(0);
        state.is_wall = is_wall;
        self.wake.notify_all();
    }

    pub fn disarm(&self) {
        let mut state = self.lock();
        state.deadline_ms = 0;
        self.wake.notify_all();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TimerState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Longest wait between clock re-checks, so wall-clock steps without a
/// WM_TIMECHANGE notification still get noticed.
const MAX_WAIT_MS: u64 = 60_000;

/// Spawn the deadline thread. It blocks on a condition variable when idle
/// and fires at the deadline; `emit` should poke a repaint so an idle egui
/// app wakes.
pub fn spawn(
    shared: Arc<TimerShared>,
    clock: impl Clock + Send + 'static,
    emit: impl Fn(Event) + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut state = shared.lock();
        loop {
            if state.deadline_ms <= 0 {
                state = shared.wake.wait(state).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            let now = if state.is_wall {
                clock.wall_ms()
            } else {
                clock.mono_ms()
            };
            if now >= state.deadline_ms {
                state.deadline_ms = 0;
                // Emit while holding the lock so a re-arm cannot interleave
                // before this event is queued.
                emit(Event::TimerFired);
                continue;
            }
            let wait_ms = ((state.deadline_ms - now) as u64).clamp(1, MAX_WAIT_MS);
            let (next, _) = shared
                .wake
                .wait_timeout(state, Duration::from_millis(wait_ms))
                .unwrap_or_else(|e| e.into_inner());
            state = next;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn fires_at_deadline_and_disarm_suppresses() {
        let shared = TimerShared::new();
        let (tx, rx) = mpsc::channel();
        spawn(Arc::clone(&shared), crate::WinClock, move |event| {
            let _ = tx.send(event);
        });

        let deadline = crate::WinClock.mono_ms() + 50;
        shared.arm(deadline, false);
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(Event::TimerFired)
        ));

        shared.arm(crate::WinClock.mono_ms() + 50, false);
        shared.disarm();
        assert!(rx.recv_timeout(Duration::from_millis(150)).is_err());
    }
}
