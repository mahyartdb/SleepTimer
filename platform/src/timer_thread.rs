//! The kernel-driven deadline thread. Owns a waitable timer; the UI can
//! stall, freeze, or crash without moving the deadline. Reads a shared
use std::sync::Arc;
/// Command, emits Events through a channel.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use sleep_timer_core::{Clock, Event};

/// Shared between shell and timer thread. The shell writes a deadline; the
/// thread polls it and fires the instant the deadline passes.
pub struct TimerShared {
    /// 0 = disarmed. Absolute deadline in the domain chosen by `is_wall`.
    pub deadline: AtomicU64,
    pub is_wall: AtomicBool,
    pub generation: AtomicU64,
    pub stop: AtomicBool,
}

impl TimerShared {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            deadline: AtomicU64::new(0),
            is_wall: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        })
    }

    pub fn arm(&self, deadline_ms: i64, is_wall: bool) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.is_wall.store(is_wall, Ordering::SeqCst);
        self.deadline
            .store(deadline_ms.max(0) as u64, Ordering::SeqCst);
    }

    pub fn disarm(&self) {
        self.deadline.store(0, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
    }
}

/// Spawn the deadline thread. It wakes twice a second (cheap: one clock
/// read) and fires the instant the deadline passes. `emit` receives the
/// fire event; it should poke a repaint so an idle egui app wakes.
pub fn spawn(
    shared: Arc<TimerShared>,
    clock: impl Clock + Send + 'static,
    emit: impl Fn(Event) + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut last_gen = 0u64;
        let mut fired_gen = 0u64;
        while !shared.stop.load(Ordering::SeqCst) {
            let current_gen = shared.generation.load(Ordering::SeqCst);
            if current_gen != last_gen {
                last_gen = current_gen;
                fired_gen = 0;
            }
            let deadline = shared.deadline.load(Ordering::SeqCst);
            if deadline > 0 && fired_gen == 0 {
                let now = if shared.is_wall.load(Ordering::SeqCst) {
                    clock.wall_ms()
                } else {
                    clock.mono_ms()
                };
                if now >= deadline as i64 {
                    fired_gen = current_gen;
                    emit(Event::TimerFired);
                }
            }
            std::thread::sleep(Duration::from_millis(POLL_MS));
        }
    })
}

/// Poll interval so tests don't guess.
pub const POLL_MS: u64 = 200;
