//! Production clock. `wall_ms` is the UTC epoch; `mono_ms` is unbiased
//! interrupt time, which does not advance while the machine sleeps —
//! "in 45 minutes" therefore means 45 awake minutes, and suspend pauses
//! After-plans instead of firing them into a sleeping machine.

use sleep_timer_core::Clock;
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::SystemInformation::{
    GetLocalTime, GetSystemTimeAsFileTime, GetSystemTimePreciseAsFileTime,
};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, GetTimeZoneInformation, SystemTimeToFileTime,
    SystemTimeToTzSpecificLocalTime, TIME_ZONE_INFORMATION,
};
use windows::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime;

fn filetime_to_ms(ft: i64) -> i64 {
    // FILETIME is 100ns ticks since 1601-01-01.
    (ft / 10_000) - 11_644_473_600_000
}

fn filetime_from_epoch_ms(epoch_ms: i64) -> FILETIME {
    let raw = ((epoch_ms + 11_644_473_600_000) * 10_000) as u64;
    FILETIME {
        dwLowDateTime: raw as u32,
        dwHighDateTime: (raw >> 32) as u32,
    }
}

fn filetime_raw(ft: &FILETIME) -> i64 {
    (((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64) as i64
}

/// Local wall-clock parts of a UTC epoch-ms timestamp, for display.
#[derive(Clone, Copy, Debug)]
pub struct LocalParts {
    pub hour: u32,
    pub minute: u32,
    /// Day count so "tomorrow"/weekday labels can be decided.
    pub days_since_epoch: i64,
    pub weekday: &'static str,
}

/// Days since 1970-01-01 for a proleptic Gregorian calendar date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - if month <= 2 { 1 } else { 0 };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Split a UTC epoch-ms value into local-time display parts using the OS
/// time zone database.
pub fn local_parts(epoch_ms: i64) -> LocalParts {
    unsafe {
        let mut utc_st = SYSTEMTIME::default();
        let _ = FileTimeToSystemTime(&filetime_from_epoch_ms(epoch_ms), &mut utc_st);

        let mut tz = TIME_ZONE_INFORMATION::default();
        let _ = GetTimeZoneInformation(&mut tz);
        let mut local = SYSTEMTIME::default();
        let ok = SystemTimeToTzSpecificLocalTime(Some(&tz), &utc_st, &mut local).is_ok();

        let shown = if ok { &local } else { &utc_st };
        LocalParts {
            hour: shown.wHour as u32,
            minute: shown.wMinute as u32,
            days_since_epoch: days_from_civil(
                shown.wYear as i64,
                shown.wMonth as i64,
                shown.wDay as i64,
            ),
            weekday: weekday_name(shown.wDayOfWeek),
        }
    }
}

fn weekday_name(dow: u16) -> &'static str {
    match dow % 7 {
        0 => "Sun",
        1 => "Mon",
        2 => "Tue",
        3 => "Wed",
        4 => "Thu",
        5 => "Fri",
        _ => "Sat",
    }
}

/// Current UTC offset in ms (local-as-UTC minus true UTC). Both reads
/// happen within microseconds of each other, so the delta is the offset.
fn local_offset_ms() -> i64 {
    unsafe {
        let utc = GetSystemTimePreciseAsFileTime();
        let local = GetLocalTime();
        let mut local_ft = FILETIME::default();
        if SystemTimeToFileTime(&local, &mut local_ft).is_err() {
            return 0;
        }
        filetime_to_ms(filetime_raw(&local_ft)) - filetime_to_ms(filetime_raw(&utc))
    }
}

/// Next occurrence of HH:MM local time after `now_epoch_ms` (UTC epoch ms).
/// Candidate instants are built from the sampled offset; a candidate that
/// does not round-trip through local_parts (DST-shift day) is skipped and
/// the next day is tried.
pub fn next_occurrence_ms(hour: u32, minute: u32, now_epoch_ms: i64) -> i64 {
    let offset = local_offset_ms();
    let local_today_days = local_parts(now_epoch_ms).days_since_epoch;
    for offset_days in 0..3i64 {
        let candidate = (local_today_days + offset_days) * 86_400_000
            + hour as i64 * 3_600_000
            + minute as i64 * 60_000
            - offset;
        if candidate > now_epoch_ms {
            let got = local_parts(candidate);
            if got.hour == hour && got.minute == minute {
                return candidate;
            }
        }
    }
    now_epoch_ms + 24 * 3_600_000
}

#[derive(Clone, Copy, Default)]
pub struct WinClock;

impl Clock for WinClock {
    fn wall_ms(&self) -> i64 {
        unsafe {
            let ft = GetSystemTimeAsFileTime();
            filetime_to_ms(filetime_raw(&ft))
        }
    }

    fn mono_ms(&self) -> i64 {
        // QueryUnbiasedInterruptTime excludes sleep/hibernate by design.
        // S0ix (Modern Standby) counts as working time; drift there is
        // accepted and matches what the user perceives as "awake".
        let mut unbiased_100ns = 0u64;
        if unsafe { QueryUnbiasedInterruptTime(&mut unbiased_100ns) }.as_bool() {
            (unbiased_100ns / 10_000) as i64
        } else {
            0
        }
    }
}

/// GetTickCount64: advances during suspend. Audit-only — never a deadline
/// authority — but useful in forensic lines ("was the machine asleep?").
pub fn biased_tick_ms() -> i64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() as i64 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_from_civil_matches_known_dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(1969, 12, 31), -1);
        assert_eq!(days_from_civil(2000, 1, 1), 10_957);
        assert_eq!(days_from_civil(2024, 2, 29), 19_782);
        assert_eq!(days_from_civil(2026, 12, 31), 20_818);
    }

    #[test]
    fn local_parts_day_agrees_with_local_weekday() {
        for epoch in [0, 1_704_142_800_000, 1_770_000_000_000, 2_524_608_000_000] {
            let p = local_parts(epoch);
            let weekday = match p.weekday {
                "Sun" => 0,
                "Mon" => 1,
                "Tue" => 2,
                "Wed" => 3,
                "Thu" => 4,
                "Fri" => 5,
                _ => 6,
            };
            assert_eq!(
                (p.days_since_epoch + 4).rem_euclid(7),
                weekday,
                "local day {epoch} must match local weekday"
            );
        }
    }
}
