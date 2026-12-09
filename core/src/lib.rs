//! Pure timer core for Sleep Timer: plans, clock traits, state machine,
//! journal. No Windows code lives here; platform and shell drive it.

mod clock;
mod journal;
mod plan;
mod reducer;
mod settings;

#[cfg(test)]
mod tests;

pub use clock::{Clock, TestClock};
pub use journal::{Journal, Phase};
pub use plan::{Action, FIRE_LATE_CAP_MS, Kind, MAX_AFTER_MS, MissedPolicy, Plan};
pub use reducer::{Core, Effect, Event, MissedCause, Snapshot, State};
pub use settings::Settings;
