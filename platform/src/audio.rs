//! Master-volume fade-out: ramp the default output device's volume to a
//! floor over the final minutes of a sleep timer. The pre-fade volume is
//! snapshotted and restored when the timer is cancelled or extended.

use std::time::Duration;

use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioMeterInformation};
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, eMultimedia, eRender};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::core::GUID;

#[allow(non_upper_case_globals)]
const CLSID_MMDeviceEnumerator: GUID = GUID::from_u128(0xbcde0395_e52f_467c_8e3d_c4579291692e);

/// A volume snapshot taken before a fade; restore it to undo the fade.
#[derive(Clone, Copy, Debug)]
pub struct VolumeSnapshot {
    level: f32,
}

impl VolumeSnapshot {
    pub fn level(&self) -> f32 {
        self.level
    }
}

/// Thread state: one COM-init'ed thread does the whole ramp.
pub struct Fader {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Fader {
    /// Start a fade from the current volume to `target_level` over
    /// `duration_ms`, stepping every 250ms. Device changes mid-fade are
    /// tolerated: the endpoint is re-acquired each step.
    pub fn start(duration_ms: i64, target_level: f32) -> Option<Self> {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop2 = std::sync::Arc::clone(&stop);
        let done2 = std::sync::Arc::clone(&done);
        std::thread::spawn(move || {
            // MTA: no message pump needed for MMDevice activation.
            ensure_com();
            fade_ramp(&stop2, duration_ms, target_level);
            done2.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        Some(Self { stop, done })
    }

    /// Abort an in-flight fade and restore the pre-fade volume.
    pub fn cancel_and_restore(&self, snapshot: VolumeSnapshot) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        // Give the fader a moment to exit before writing over it.
        for _ in 0..10 {
            if self.done.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        set_master_volume(snapshot.level);
    }
}

/// Read the current master volume (0.0..1.0). None when audio is absent.
pub fn snapshot_master_volume() -> Option<VolumeSnapshot> {
    Some(VolumeSnapshot {
        level: current_volume()?,
    })
}

fn fade_ramp(stop: &std::sync::atomic::AtomicBool, duration_ms: i64, target: f32) {
    let start = match current_volume() {
        Some(v) => v,
        None => return,
    };
    // Where the fade should have ended if we had started on time; the
    // caller starts it `duration_ms` before the deadline.
    let steps = (duration_ms / 250).max(1);
    for step in 1..=steps {
        if stop.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let frac = step as f32 / steps as f32;
        let level = start + (target - start) * frac;
        set_master_volume(level);
        std::thread::sleep(Duration::from_millis(250));
    }
    if !stop.load(std::sync::atomic::Ordering::SeqCst) {
        set_master_volume(target);
    }
}

/// Peak level (0.0..1.0) of the default render endpoint, for audio-idle
/// detection without SMTC. None when there is no device or meter.
pub fn master_peak() -> Option<f32> {
    ensure_com();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&CLSID_MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eMultimedia)
            .ok()?;
        let meter: IAudioMeterInformation = device.Activate(CLSCTX_ALL, None).ok()?;
        meter.GetPeakValue().ok()
    }
}

/// CoInitializeEx is per-thread and idempotent (returns RPC_E_CHANGED_MODE
/// or S_FALSE on repeat, both harmless here). Call it before any COM use.
pub(crate) fn ensure_com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn endpoint() -> Option<IAudioEndpointVolume> {
    ensure_com();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&CLSID_MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eMultimedia)
            .ok()?;
        device
            .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
            .ok()
    }
}

fn current_volume() -> Option<f32> {
    let endpoint = endpoint()?;
    unsafe { endpoint.GetMasterVolumeLevelScalar() }.ok()
}

fn set_master_volume(level: f32) {
    if let Some(endpoint) = endpoint() {
        let level = level.clamp(0.0, 1.0);
        unsafe {
            let _ = endpoint.SetMasterVolumeLevelScalar(level, std::ptr::null());
        }
    }
}
