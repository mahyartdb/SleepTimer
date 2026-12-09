//! One-way migration from the v2 app's settings.json. Read once at startup,
//! map explicitly, rename the legacy file so this never runs twice. A
//! corrupt or unrecognized legacy file is left untouched.

use serde_json::Value;

/// Settings that carry over; the caller folds them into its own defaults.
#[derive(Clone, Copy, Debug, Default)]
pub struct V2Prefs {
    pub hours: Option<u32>,
    pub minutes: Option<u32>,
    pub seconds: Option<u32>,
    pub action: Option<&'static str>,
    pub always_on_top: Option<bool>,
    pub start_minimized: Option<bool>,
    pub close_to_tray: Option<bool>,
    pub prevent_sleep_while_waiting: Option<bool>,
    pub force_close_apps: Option<bool>,
    pub sound_enabled: Option<bool>,
}

/// Read + consume the v2 file if present. Returns prefs and whether a
/// migration happened.
pub fn migrate() -> (V2Prefs, bool) {
    let base = std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let legacy = base.join("SleepTimer").join("settings.json");
    if !legacy.is_file() {
        return (V2Prefs::default(), false);
    }
    let Ok(text) = std::fs::read_to_string(&legacy) else {
        return (V2Prefs::default(), false);
    };
    let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&text) else {
        // Unrecognized/corrupt: leave it alone, never delete what we
        // could not read.
        return (V2Prefs::default(), false);
    };

    let prefs = V2Prefs {
        hours: num(&m, "hours", 0, 99),
        minutes: num(&m, "minutes", 0, 59),
        seconds: num(&m, "seconds", 0, 59),
        action: str_action(&m, "action"),
        always_on_top: flag(&m, "always_on_top"),
        start_minimized: flag(&m, "start_minimized"),
        close_to_tray: flag(&m, "close_to_tray"),
        prevent_sleep_while_waiting: flag(&m, "prevent_sleep_while_waiting"),
        force_close_apps: flag(&m, "force_close_apps"),
        sound_enabled: flag(&m, "sound_enabled"),
    };

    // Consume: rename so the next launch doesn't re-migrate user edits
    // made in the v2 app after we already copied them.
    let _ = std::fs::rename(&legacy, legacy.with_extension("migrated.bak"));
    (prefs, true)
}

fn num(m: &serde_json::Map<String, Value>, key: &str, lo: u32, hi: u32) -> Option<u32> {
    let raw = m.get(key)?;
    let v = raw
        .as_u64()
        .or_else(|| raw.as_str().and_then(|s| s.trim().parse().ok()))?;
    let v = v.clamp(lo as u64, hi as u64) as u32;
    Some(v)
}

fn flag(m: &serde_json::Map<String, Value>, key: &str) -> Option<bool> {
    m.get(key)?.as_bool()
}

fn str_action(m: &serde_json::Map<String, Value>, key: &str) -> Option<&'static str> {
    let s = m.get(key)?.as_str()?.trim().to_ascii_lowercase();
    match s.as_str() {
        "shutdown" => Some("shutdown"),
        "restart" => Some("restart"),
        "sleep" => Some("sleep"),
        "hibernate" => Some("hibernate"),
        "lock" => Some("lock"),
        _ => None,
    }
}
