//! Atomic persistence: settings.json + state.json (the journal). Writes go
//! temp → rename with bounded retry (AV scanners hold handles); a corrupt
//! journal backs itself up and resets clean rather than crash-looping.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::de::DeserializeOwned;
use sleep_timer_core::{Journal, Settings};

pub fn data_dir() -> PathBuf {
    // LOCALAPPDATA, never a OneDrive-redirected roaming path: the journal
    // must live on the machine that armed the timer.
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()));
    base.join("SleepTimer3")
}

fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

fn journal_path() -> PathBuf {
    data_dir().join("state.json")
}

pub fn load_settings() -> Settings {
    read_json(&settings_path()).unwrap_or_default()
}

pub fn save_settings(s: &Settings) {
    if let Ok(text) = serde_json::to_string_pretty(s) {
        write_atomic(&settings_path(), &text);
    }
}

pub fn load_journal() -> Option<Journal> {
    let text = fs::read_to_string(journal_path()).ok()?;
    match serde_json::from_str(&text) {
        Ok(j) => Some(j),
        Err(_) => {
            // Corrupt journal: back it up, start clean. Never crash-loop.
            let _ = fs::copy(journal_path(), journal_path().with_extension("corrupt.bak"));
            None
        }
    }
}

pub fn save_journal(j: &Journal) {
    if let Ok(text) = serde_json::to_string(j) {
        write_atomic(&journal_path(), &text)
    }
}

pub fn clear_journal() {
    let _ = fs::remove_file(journal_path());
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// temp + rename, retrying a few times for AV-locked files, then falling
/// back to a direct write. Failure keeps the in-memory state authoritative.
fn write_atomic(path: &Path, text: &str) {
    let Some(dir) = path.parent() else { return };
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, text).is_err() {
        return;
    }
    for _ in 0..3 {
        if fs::rename(&tmp, path).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Last resort: the rename lost, overwrite in place.
    let _ = fs::copy(&tmp, path);
    let _ = fs::remove_file(&tmp);
}
