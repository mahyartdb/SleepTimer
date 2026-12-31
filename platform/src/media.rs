//! "When media ends" trigger. Reads the Windows media session (SMTC —
//! System Media Transport Controls) timeline; when the active session's
//! playback reaches the end (or the session stops entirely), the timer
//! fires. Audio-idle fallback when no SMTC data exists, and a hard cap so
//! the trigger always terminates.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use sleep_timer_core::{Clock, Event};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows_future::AsyncOperationCompletedHandler;

use crate::clock::WinClock;

/// Normalized peak above which the render endpoint counts as playing audio.
const AUDIO_ACTIVE_THRESHOLD: f32 = 0.001;

/// How the detector decides the moment has come.
#[derive(Clone, Copy, Debug)]
pub enum MediaTrigger {
    /// Track timeline reached its end while it was playing.
    TrackEnded,
    /// No session, or all sessions stopped/paused for `quiet_secs`.
    AudioIdle,
}

/// Handle to a running watcher. Dropping it stops the thread.
pub struct MediaWatch {
    stop: Arc<AtomicBool>,
    _thread: std::thread::JoinHandle<()>,
}

impl Drop for MediaWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SessionState {
    Ended,
    Playing,
    Idle,
}

/// Spawn the media watcher. Emits `Event::MediaEnded` once, when the
/// trigger condition is met. `cap_ms` bounds the whole watch in unbiased
/// uptime (matching the plan's cap), `quiet_ms` is the audio-idle window.
pub fn spawn(
    cap_ms: i64,
    quiet_ms: i64,
    emit: impl Fn(Event) + Send + 'static,
) -> MediaWatch {
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = Arc::clone(&stop);
    let thread = std::thread::spawn(move || {
        crate::audio::ensure_com();
        let started = WinClock.mono_ms();
        let deadline = started + cap_ms;
        let manager = request_manager_blocking();
        let mut last_active_ms = started;

        loop {
            if stop2.load(Ordering::SeqCst) {
                return;
            }
            let now = WinClock.mono_ms();
            if now >= deadline {
                emit(Event::MediaEnded);
                return;
            }

            let audio_active = audio_is_active(crate::audio::master_peak());
            match smtc_state(manager.as_ref()) {
                SessionState::Ended if !audio_active => {
                    emit(Event::MediaEnded);
                    return;
                }
                SessionState::Ended | SessionState::Playing => last_active_ms = now,
                SessionState::Idle => {
                    if audio_active {
                        last_active_ms = now;
                    } else if now - last_active_ms >= quiet_ms {
                        emit(Event::MediaEnded);
                        return;
                    }
                }
            }

            std::thread::sleep(Duration::from_millis(1000));
        }
    });
    MediaWatch {
        stop,
        _thread: thread,
    }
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

fn smtc_state(manager: Option<&GlobalSystemMediaTransportControlsSessionManager>) -> SessionState {
    let Some(manager) = manager else {
        return SessionState::Idle;
    };
    let Ok(sessions) = manager.GetSessions() else {
        return SessionState::Idle;
    };
    let Some(best) = strongest_session(&sessions) else {
        return SessionState::Idle;
    };
    let status = best
        .GetPlaybackInfo()
        .ok()
        .and_then(|info| info.PlaybackStatus().ok());
    match status {
        Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Stopped) => {
            SessionState::Ended
        }
        Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing) => {
            let timeline = best.GetTimelineProperties().ok();
            let end = timeline
                .as_ref()
                .and_then(|t| t.EndTime().ok())
                .map(|d| d.Duration)
                .unwrap_or(0);
            let pos = timeline
                .as_ref()
                .and_then(|t| t.Position().ok())
                .map(|d| d.Duration)
                .unwrap_or(0);
            if end > 0 && pos >= end {
                SessionState::Ended
            } else {
                SessionState::Playing
            }
        }
        _ => SessionState::Idle,
    }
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

fn audio_is_active(peak: Option<f32>) -> bool {
    peak.is_some_and(|peak| peak > AUDIO_ACTIVE_THRESHOLD)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_or_missing_meter_counts_as_idle() {
        assert!(!audio_is_active(None));
        assert!(!audio_is_active(Some(0.0)));
        assert!(!audio_is_active(Some(0.0005)));
        assert!(audio_is_active(Some(0.01)));
    }
}
