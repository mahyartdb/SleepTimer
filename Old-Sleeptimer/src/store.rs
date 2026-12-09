//! Persistence: settings, the active plan, and a small diagnostics log.
//!
//! Both files are written to a temp file and renamed, so a power cut can never
//! leave a half-written plan that would silently lose a scheduled shutdown.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::model::{Action, Mode, Plan};

fn app_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("SleepTimer")
}

fn local_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("SleepTimer")
}

fn settings_path() -> PathBuf {
    app_dir().join("settings.json")
}

fn plan_path() -> PathBuf {
    app_dir().join("plan.json")
}

fn log_path() -> PathBuf {
    local_dir().join("sleep_timer.log")
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub hours: u32,
    pub minutes: u32,
    pub seconds: u32,
    pub action: Action,
    pub mode: Mode,
    pub schedule_hour: u32,
    pub schedule_minute: u32,
    pub always_on_top: bool,
    pub start_minimized: bool,
    pub close_to_tray: bool,
    pub prevent_sleep_while_waiting: bool,
    pub force_close_apps: bool,
    pub sound_enabled: bool,
    pub window_pos: Option<[f32; 2]>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hours: 0,
            minutes: 30,
            seconds: 0,
            action: Action::Shutdown,
            mode: Mode::Countdown,
            schedule_hour: 23,
            schedule_minute: 30,
            always_on_top: false,
            start_minimized: false,
            close_to_tray: true,
            prevent_sleep_while_waiting: true,
            force_close_apps: false,
            sound_enabled: true,
            window_pos: None,
        }
    }
}

/// A corrupt or unknown field resets only that field.
pub fn load_settings() -> Settings {
    let mut s = Settings::default();
    let path = settings_path();
    let Ok(text) = fs::read_to_string(&path) else {
        return s;
    };
    let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&text) else {
        backup(&path);
        return s;
    };

    s.hours = num(&m, "hours", s.hours, 0, 99);
    s.minutes = num(&m, "minutes", s.minutes, 0, 59);
    s.seconds = num(&m, "seconds", s.seconds, 0, 59);
    s.schedule_hour = num(&m, "schedule_hour", s.schedule_hour, 0, 23);
    s.schedule_minute = num(&m, "schedule_minute", s.schedule_minute, 0, 59);
    s.action = pick(&m, "action", s.action);
    s.mode = pick(&m, "mode", s.mode);
    s.always_on_top = flag(&m, "always_on_top", s.always_on_top);
    s.start_minimized = flag(&m, "start_minimized", s.start_minimized);
    s.close_to_tray = flag(&m, "close_to_tray", s.close_to_tray);
    s.prevent_sleep_while_waiting =
        flag(&m, "prevent_sleep_while_waiting", s.prevent_sleep_while_waiting);
    s.force_close_apps = flag(&m, "force_close_apps", s.force_close_apps);
    s.sound_enabled = flag(&m, "sound_enabled", s.sound_enabled);
    s.window_pos = m
        .get("window_pos")
        .and_then(|v| v.as_array())
        .and_then(|a| Some([a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32]));
    s
}

pub fn save_settings(s: &Settings) {
    let v = serde_json::json!({
        "hours": s.hours,
        "minutes": s.minutes,
        "seconds": s.seconds,
        "action": s.action,
        "mode": s.mode,
        "schedule_hour": s.schedule_hour,
        "schedule_minute": s.schedule_minute,
        "always_on_top": s.always_on_top,
        "start_minimized": s.start_minimized,
        "close_to_tray": s.close_to_tray,
        "prevent_sleep_while_waiting": s.prevent_sleep_while_waiting,
        "force_close_apps": s.force_close_apps,
        "sound_enabled": s.sound_enabled,
        "window_pos": s.window_pos,
    });
    if let Ok(text) = serde_json::to_string_pretty(&v) {
        write_atomic(&settings_path(), &text);
    }
}

pub fn load_plan() -> Option<Plan> {
    serde_json::from_str(&fs::read_to_string(plan_path()).ok()?).ok()
}

pub fn save_plan(plan: Option<&Plan>) {
    match plan {
        Some(plan) => {
            if let Ok(text) = serde_json::to_string(plan) {
                write_atomic(&plan_path(), &text);
            }
        }
        None => {
            let _ = fs::remove_file(plan_path());
        }
    }
}

pub fn log(msg: &str) {
    let path = log_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if fs::metadata(&path).map(|m| m.len() > 256 * 1024).unwrap_or(false) {
        let _ = fs::remove_file(&path);
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(
            f,
            "{} {msg}",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
        );
    }
}

fn write_atomic(path: &Path, text: &str) {
    let Some(dir) = path.parent() else { return };
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, text).is_err() {
        return;
    }
    let _ = fs::rename(&tmp, path);
}

fn backup(path: &Path) {
    let _ = fs::copy(path, path.with_extension("json.bak"));
}

fn num(m: &Map<String, Value>, key: &str, default: u32, lo: u32, hi: u32) -> u32 {
    let raw = m.get(key);
    let value = raw
        .and_then(Value::as_u64)
        .or_else(|| raw.and_then(Value::as_str).and_then(|s| s.trim().parse().ok()));
    match value {
        Some(n) => n.clamp(lo as u64, hi as u64) as u32,
        None => default,
    }
}

fn flag(m: &Map<String, Value>, key: &str, default: bool) -> bool {
    m.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn pick<T: serde::de::DeserializeOwned>(m: &Map<String, Value>, key: &str, default: T) -> T {
    m.get(key)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or(default)
}
