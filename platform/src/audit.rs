//! Append-only forensics: "why did my PC shut down at 3am?" Every line
//! carries both clocks so suspend-vs-fire is reconstructable. Size-capped.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use crate::clock::{WinClock, biased_tick_ms};
use sleep_timer_core::Clock;

const MAX_BYTES: u64 = 256 * 1024;

pub fn log_path() -> PathBuf {
    crate::persistence::data_dir().join("audit.jsonl")
}

pub fn log(event: &str, detail: &str) {
    let path = log_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if fs::metadata(&path)
        .map(|m| m.len() > MAX_BYTES)
        .unwrap_or(false)
    {
        // Rotate: audit.jsonl → audit.1.jsonl (overwrite old rotate).
        let _ = fs::rename(&path, path.with_extension("1.jsonl"));
    }
    let clock = WinClock;
    let line = format!(
        "{}\t{}\t{}\t{}\n",
        chrono_local(),
        clock.wall_ms(),
        biased_tick_ms(),
        if detail.is_empty() {
            event.to_owned()
        } else {
            format!("{event} {detail}")
        }
    );
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(line.as_bytes());
    }
}

fn chrono_local() -> String {
    // Local time for human scanning; the epoch fields are the authority.
    let now = WinClock.wall_ms();
    let secs = now / 1000;
    let ms = now % 1000;
    let days = secs / 86_400;
    let tod = secs % 86_400;
    let (h, m, s) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    format!("{days:05}T{h:02}:{m:02}:{s:02}.{ms:03}")
}
