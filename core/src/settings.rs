//! User preferences. Serde with per-field defaults so a corrupt or old
//! file degrades field-by-field instead of resetting everything.

use crate::plan::{Action, MissedPolicy};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    // Last-used timer inputs.
    pub hours: u32,
    pub minutes: u32,
    pub seconds: u32,
    pub action: Action,
    #[serde(default = "default_true")]
    pub sound_enabled: bool,
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    #[serde(default)]
    pub start_minimized: bool,
    #[serde(default)]
    pub always_on_top: bool,
    /// Hold ES_SYSTEM_REQUIRED while a timer runs so idle sleep can't eat
    /// the wait.
    #[serde(default = "default_true")]
    pub prevent_sleep_while_waiting: bool,
    /// Adds /f to shutdown/restart: Windows won't wait for unsaved work.
    #[serde(default)]
    pub force_close_apps: bool,
    /// Seconds of warning beeps before the deadline.
    #[serde(default = "default_warn")]
    pub warn_seconds: u32,
    /// What a resume does when the deadline passed while suspended.
    #[serde(default)]
    pub missed_policy: MissedPolicy,
    /// Battery guard: swap sleep→hibernate below this on battery. 0 = off.
    #[serde(default = "default_battery")]
    pub battery_hibernate_below: u8,
    /// Minutes before the deadline to start fading the master volume to
    /// 10%. 0 = off. Volume restores on cancel/extend.
    #[serde(default = "default_fade")]
    pub fade_minutes: u32,
    /// "When media ends" trigger: fire when the SMTC track ends (with
    /// audio-idle fallback). Cap at 6 hours so it always terminates.
    #[serde(default)]
    pub media_end_trigger: bool,
    #[serde(default)]
    pub window_pos: Option<[f32; 2]>,
}

fn default_true() -> bool {
    true
}

fn default_warn() -> u32 {
    60
}

fn default_battery() -> u8 {
    0
}

fn default_fade() -> u32 {
    0
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hours: 0,
            minutes: 30,
            seconds: 0,
            action: Action::Shutdown,
            sound_enabled: true,
            close_to_tray: true,
            start_minimized: false,
            always_on_top: false,
            prevent_sleep_while_waiting: true,
            force_close_apps: false,
            warn_seconds: 60,
            missed_policy: MissedPolicy::default(),
            battery_hibernate_below: 0,
            fade_minutes: 0,
            media_end_trigger: false,
            window_pos: None,
        }
    }
}
