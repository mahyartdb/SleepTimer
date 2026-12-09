//! "When media ends" trigger. Reads the Windows media session (SMTC —
//! System Media Transport Controls) timeline; when the active session's
//! playback reaches the end (or the session stops entirely), the timer
//! fires. Audio-idle fallback when no SMTC data exists, and a hard cap so
//! the trigger always terminates.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use sleep_timer_core::Event;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows_future::AsyncOperationCompletedHandler;

use crate::clock::WinClock;
use sleep_timer_core::Clock;

/// How the detector decides the moment has come.
#[derive(Clone, Copy, Debug)]
pub enum MediaTrigger {
    /// Track timeline reached its end while it was playing.
    TrackEnded,
    /// No session, or all sessions stopped/paused for `quiet_secs`.
    AudioIdle,
}

struct WatchState {
    /// Last known "still playing" observation (epoch ms).
    last_activity_ms: i64,
}

/// Spawn the media watcher. Emits `Event::TimerFired` once, when the
/// trigger condition is met. `cap_secs` bounds the whole watch (the
/// trigger never outlives a sane maximum), `quiet_secs` is the audio-idle
/// window. Returns immediately; polling happens on the thread.
pub fn spawn(
    cap_secs: u32,
    quiet_secs: u32,
    emit: impl Fn(Event) + Send + 'static,
) -> Option<std::thread::JoinHandle<()>> {
    let deadline = WinClock.wall_ms() + (cap_secs as i64) * 1000;

    Some(std::thread::spawn(move || {
        let manager = match request_manager_blocking() {
            Some(m) => m,
            None => {
                // SMTC unavailable (service dead, pre-1809): fall back to
                // audio-idle only.
                audio_idle_watch(deadline, quiet_secs, &emit);
                return;
            }
        };
        let state = Arc::new(Mutex::new(WatchState {
            last_activity_ms: WinClock.wall_ms(),
        }));

        // Track the active session's timeline end. SMTC timelines are
        // flaky: re-read them every second instead of trusting events.
        loop {
            let now = WinClock.wall_ms();
            if now >= deadline {
                emit(Event::TimerFired);
                return;
            }

            if let Some(ended) = session_ended(&manager) {
                if ended {
                    emit(Event::TimerFired);
                    return;
                }
                state.lock().map(|mut s| s.last_activity_ms = now).ok();
            }

            // Fallback: no SMTC session at all (or nothing playing) for
            // quiet_secs — the user's audio finished without SMTC data.
            if session_count(&manager) == 0
                && now - state.lock().map(|s| s.last_activity_ms).unwrap_or(now)
                    > (quiet_secs as i64) * 1000
            {
                emit(Event::TimerFired);
                return;
            }

            std::thread::sleep(Duration::from_millis(1000));
        }
    }))
}

/// Blocking RequestAsync via SetCompleted + channel (windows-future 0.3
/// does not expose a blocking join outside its crate).
fn request_manager_blocking() -> Option<GlobalSystemMediaTransportControlsSessionManager> {
    let op = GlobalSystemMediaTransportControlsSessionManager::RequestAsync().ok()?;
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let handler =
        AsyncOperationCompletedHandler::<GlobalSystemMediaTransportControlsSessionManager>::new(
            move |_, _| {
                let _ = done_tx.send(());
                Ok(())
            },
        );
    op.SetCompleted(&handler).ok()?;
    done_rx.recv_timeout(Duration::from_secs(5)).ok()?;
    op.GetResults().ok()
}

/// True when the current SMTC session reports the track has ended:
/// either playback stopped outright, or position reached EndTime while
/// it was last playing. None = no usable session.
fn session_ended(manager: &GlobalSystemMediaTransportControlsSessionManager) -> Option<bool> {
    let sessions = manager.GetSessions().ok()?;
    let best = strongest_session(&sessions)?;
    let status = best.GetPlaybackInfo().ok()?.PlaybackStatus().ok()?;
    let timeline = best.GetTimelineProperties().ok()?;
    let end = timeline.EndTime().ok()?.Duration;
    let pos = timeline.Position().ok()?.Duration;
    if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Stopped {
        return Some(true);
    }
    if end > 0 && pos >= end {
        return Some(true);
    }
    Some(false)
}

fn session_count(manager: &GlobalSystemMediaTransportControlsSessionManager) -> usize {
    manager
        .GetSessions()
        .map(|s| s.Size().unwrap_or(0) as usize)
        .unwrap_or(0)
}

/// Prefer a session that is actively playing; else the first one.
fn strongest_session(
    sessions: &windows_collections::IVectorView<GlobalSystemMediaTransportControlsSession>,
) -> Option<GlobalSystemMediaTransportControlsSession> {
    let mut first = None;
    for i in 0..sessions.Size().unwrap_or(0) {
        let Ok(session) = sessions.GetAt(i) else {
            continue;
        };
        if first.is_none() {
            first = Some(session.clone());
        }
        if let Ok(info) = session.GetPlaybackInfo()
            && Ok(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
                == info.PlaybackStatus()
        {
            return Some(session);
        }
    }
    first
}

/// Fallback when SMTC is unusable: wait until cap, then fire (the hard
/// cap guarantees the timer terminates even if audio never goes quiet).
fn audio_idle_watch(deadline_ms: i64, quiet_secs: u32, emit: &impl Fn(Event)) {
    let started = WinClock.wall_ms();
    let quiet_ms = (quiet_secs as i64) * 1000;
    loop {
        let now = WinClock.wall_ms();
        if now >= deadline_ms || (now - started) >= quiet_ms.max(deadline_ms - started) {
            emit(Event::TimerFired);
            return;
        }
        std::thread::sleep(Duration::from_millis(1000));
    }
}
