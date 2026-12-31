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

/// temp + fsync + rename, retrying a few times for AV-locked files. If
/// the rename never lands the old file stays intact and the in-memory
/// state remains authoritative; the next transition retries.
fn write_atomic(path: &Path, text: &str) {
    use std::io::Write;
    let Some(dir) = path.parent() else { return };
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let tmp = path.with_extension("tmp");
    let Ok(mut file) = fs::File::create(&tmp) else {
        return;
    };
    if file.write_all(text.as_bytes()).is_err() || file.sync_all().is_err() {
        return;
    }
    drop(file);
    for _ in 0..5 {
        if fs::rename(&tmp, path).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = fs::remove_file(&tmp);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_content_and_leaves_no_temp_file() {
        let dir = std::env::temp_dir().join(format!("sleep-timer-persist-{}", std::process::id()));
        let path = dir.join("state.json");
        write_atomic(&path, r#"{"phase":"armed"}"#);
        write_atomic(&path, r#"{"phase":"consumed"}"#);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            r#"{"phase":"consumed"}"#
        );
        assert!(!path.with_extension("tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
