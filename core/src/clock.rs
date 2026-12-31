//! Clock access is injected, so tests can jump time without sleeping.

/// The two authorities a timer needs: wall time for `At` plans, unbiased
/// uptime for `After` plans. `mono_ms` excludes sleep/hibernate (Windows
/// `QueryUnbiasedInterruptTime` semantics); `wall_ms` is a UTC epoch value.
pub trait Clock {
    fn wall_ms(&self) -> i64;
    fn mono_ms(&self) -> i64;
}

/// Production clock lives in platform; the shell and tests construct this
/// one.
pub struct TestClock {
    pub wall: i64,
    pub mono: i64,
    /// Wall-vs-mono divergence accumulated by `advance_suspend`.
    pub suspended: i64,
}

impl TestClock {
    pub fn new(wall_ms: i64) -> Self {
        Self {
            wall: wall_ms,
            mono: 0,
            suspended: 0,
        }
    }

    /// A reboot: unbiased uptime restarts from zero, wall time keeps going.
    pub fn reboot(&mut self, uptime_ms: i64) {
        self.mono = uptime_ms;
    }

    pub fn advance(&mut self, ms: i64) {
        self.wall += ms;
        self.mono += ms;
    }

    /// Suspend advances wall time but not unbiased uptime.
    pub fn advance_suspend(&mut self, ms: i64) {
        self.wall += ms;
        self.suspended += ms;
    }

    pub fn resume(&mut self) {
        self.suspended = 0;
    }
}

impl Clock for TestClock {
    fn wall_ms(&self) -> i64 {
        self.wall
    }
    fn mono_ms(&self) -> i64 {
        self.mono
    }
}
