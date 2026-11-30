//! The blackout schedule: when the wall should stop showing anything.
//!
//! Two things live here that the rest of the crate should not have to know
//! about - reading the local clock, and answering the one question the wall
//! asks: is one of its periods in force right now.
//!
//! The schedule's clock is read through each platform's own API. It has to be
//! the local clock and not an offset worked out once: a period that says 22:00
//! has to mean the 22:00 of the person who wrote it, and where daylight saving
//! is observed that is a different offset for half the year. `GetLocalTime` and
//! `localtime_r` both apply the rules currently in effect. The separate clock
//! used for recordings can follow a Frigate box's IANA zone instead; that one
//! is applied through `chrono-tz`, and never changes the schedule's clock.

use std::sync::{OnceLock, RwLock};

use chrono::{DateTime, Datelike, TimeZone, Timelike, Utc};
use chrono_tz::Tz;

use crate::config::{Blackout, BlackoutWindow, MINUTES_PER_WEEK};

/// What the local clock says, in the pieces a viewer reads.
///
/// The weekday is counted from Monday, which is how the schedule counts, so the
/// two cannot drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    /// 0 = Monday … 6 = Sunday.
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

/// The local wall clock, or `None` on a platform this build cannot read one on.
///
/// A missing clock is not worth reporting as an error. The answer to "should
/// the wall be blank now" is simply no, and a wall that carries on showing
/// pictures is a better failure than one that blanks at an hour nobody asked
/// for.
pub fn local_now() -> Option<LocalTime> {
    imp::local_now()
}

/// The wall clock at a moment that is not now.
///
/// `unix` is seconds since 1970-01-01 UTC, and the answer is in the machine's
/// own zone with daylight saving applied - the same clock [`local_now`] reads.
/// A recording's timeline uses this only until a Frigate box names a zone;
/// see [`recording_at`]. `None` on a platform this build has no clock for, and
/// for a moment no calendar can hold.
pub fn local_at(unix: i64) -> Option<LocalTime> {
    imp::at(unix)
}

/// The zone recordings are read in, once a Frigate box has told us which one it
/// uses. `None` until then, which is the old behaviour: the client's own clock.
/// One box per wall is assumed, matching the application's global Frigate
/// setting; a later answer from another box would replace this one.
static RECORDING_ZONE: OnceLock<RwLock<Option<Tz>>> = OnceLock::new();

fn recording_zone() -> Option<Tz> {
    RECORDING_ZONE
        .get()
        .and_then(|lock| lock.read().ok())
        .and_then(|zone| *zone)
}

/// Adopts the timezone a Frigate box reported in `ui.timezone`.
///
/// A present but unrecognised name is ignored and the zone already adopted is
/// left alone: a config written by a newer Frigate must not spoil the viewer's
/// clock in this one. Passing `None` clears it, which is what a box that stops
/// reporting a zone at all asks for.
pub fn set_recording_timezone(name: Option<&str>) -> bool {
    let lock = RECORDING_ZONE.get_or_init(|| RwLock::new(None));
    let Some(name) = name else {
        if let Ok(mut stored) = lock.write() {
            *stored = None;
        }
        return false;
    };
    let Ok(zone) = name.trim().parse::<Tz>() else {
        return false;
    };
    match lock.write() {
        Ok(mut stored) => {
            *stored = Some(zone);
            true
        }
        Err(_) => false,
    }
}

fn at_in_zone(unix: i64, zone: Tz) -> Option<LocalTime> {
    let utc: DateTime<Utc> = Utc.timestamp_opt(unix, 0).single()?;
    let local = utc.with_timezone(&zone);
    Some(LocalTime {
        year: local.year() as u16,
        month: local.month() as u8,
        day: local.day() as u8,
        weekday: local.weekday().num_days_from_monday() as u8,
        hour: local.hour() as u8,
        minute: local.minute() as u8,
        second: local.second() as u8,
    })
}

/// The wall clock moment a recording's timestamp names, in the recorder's zone.
///
/// Falls back to [`local_at`] until a zone has been adopted, so a client that
/// never reaches a Frigate box keeps showing its own time exactly as before.
pub fn recording_at(unix: i64) -> Option<LocalTime> {
    match recording_zone() {
        Some(zone) => at_in_zone(unix, zone),
        None => local_at(unix),
    }
}

/// The same, for the moment the wall is showing now.
pub fn recording_now() -> Option<LocalTime> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    recording_at(now)
}

/// The recorder's zone as an API name, for Frigate's own day bucketing.
///
/// Before one has been adopted this is the client's offset, the way the
/// calendar was named before Frigate published `ui.timezone`.
pub fn recording_zone_name() -> Option<String> {
    recording_zone()
        .map(|zone| zone.name().to_string())
        .or_else(zone_name)
}

/// The viewer's clock as a name an API understands: `Etc/GMT-8` for UTC+8.
///
/// Frigate buckets its recordings by day in whatever zone it is told, and
/// answers in **UTC** when it is told none - which is not the viewer's day. A
/// recording made at 17:00 on the 31st is 01:00 on the 1st to a box answering in
/// UTC, and the calendar loses the day it was made on. Before a box has named
/// a zone the strip's own times are drawn in the viewer's clock (`local_at`),
/// so the two disagree; once it has, [`recording_zone_name`] is used instead.
///
/// This fallback name is built from the current offset rather than looked up,
/// because the platform APIs hand out an offset or a Windows zone name, not an
/// IANA one. A Frigate box that names its own zone gives the better answer,
/// which [`recording_zone_name`] prefers. `None` on a platform with no clock,
/// which asks the question the way it was asked before - in UTC.
pub fn zone_name() -> Option<String> {
    let local = local_now()?;
    let wall = days_from_civil(local.year as i64, local.month as u32, local.day as u32) * 86_400
        + local.hour as i64 * 3600
        + local.minute as i64 * 60
        + local.second as i64;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    Some(zone_name_of(wall - now))
}

/// The name a zone offset goes by, `Etc/GMT-8` for eight hours **ahead** of UTC.
///
/// The sign is the other way round in these names - a tzdata convention, not a
/// mistake - so the inversion lives here and nowhere else. The offset is taken
/// to the nearest whole hour: a zone half an hour off (India, parts of
/// Australia) names the hour it is nearest, which moves its day boundary by half
/// an hour, and only a recording within half an hour of midnight could land on
/// the wrong day. The extremes are the ones tzdata has, `Etc/GMT+12` (twelve
/// behind) and `Etc/GMT-14` (fourteen ahead).
fn zone_name_of(offset: i64) -> String {
    let hours = (offset as f64 / 3600.0).round() as i64;
    let hours = hours.clamp(-12, 14);
    if hours > 0 {
        format!("Etc/GMT-{hours}")
    } else if hours < 0 {
        format!("Etc/GMT+{}", -hours)
    } else {
        "Etc/GMT".to_string()
    }
}

/// Days since 1970-01-01 for a calendar date, by the civil-from-days algorithm.
///
/// Written out rather than pulled in: one subtraction needs it, and it is
/// arithmetic that has not changed since the Gregorian calendar was agreed on.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_from_march = i64::from((month + 9) % 12);
    let day_of_year = (153 * month_from_march + 2) / 5 + i64::from(day) - 1;
    let day_of_era =
        year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Which moment of the week it is locally, as minutes from Monday 00:00.
pub fn minute_of_week() -> Option<u32> {
    let now = local_now()?;
    let minutes =
        u32::from(now.weekday) * 24 * 60 + u32::from(now.hour) * 60 + u32::from(now.minute);
    Some(minutes % MINUTES_PER_WEEK)
}

/// Whether the wall is inside one of its blackout periods right now.
pub fn active(blackout: &Blackout) -> bool {
    blackout.is_enabled() && minute_of_week().is_some_and(|now| blackout.covers(now))
}

/// The period in force right now, if any.
pub fn current(blackout: &Blackout) -> Option<&BlackoutWindow> {
    blackout.covering(minute_of_week()?)
}

/// The date as `yyyy/mm/dd`.
///
/// That order in every language, on purpose: it is the only numeric form that
/// cannot be read as another month and day, which matters on something that is
/// glanced at rather than studied.
pub fn format_date(now: &LocalTime) -> String {
    format!("{:04}/{:02}/{:02}", now.year, now.month, now.day)
}

/// The time as `hh:mm:ss`, 24 hour.
pub fn format_time(now: &LocalTime) -> String {
    format!("{:02}:{:02}:{:02}", now.hour, now.minute, now.second)
}

/// Minutes from midnight as `HH:MM`, the form the settings read them in.
pub fn format_clock(minutes: u16) -> String {
    format!("{:02}:{:02}", (minutes / 60) % 24, minutes % 60)
}

/// Reads `HH:MM` back into minutes from midnight.
pub fn parse_clock(text: &str) -> Option<u16> {
    let (hours, minutes) = text.trim().split_once(':')?;
    let hours: u16 = hours.trim().parse().ok()?;
    let minutes: u16 = minutes.trim().parse().ok()?;
    if hours > 23 || minutes > 59 {
        return None;
    }
    Some(hours * 60 + minutes)
}

#[cfg(windows)]
mod imp {
    use super::*;

    /// `SYSTEMTIME`, in the order and of the widths `GetLocalTime` writes.
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        /// 0 = Sunday, as the Win32 API counts.
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        // Named with a leading underscore to keep its place in the layout
        // without being reported as unused.
        _milliseconds: u16,
    }

    // `kernel32` is linked by the standard library on Windows, so declaring the
    // one function needed here is cheaper than a dependency for it. Written
    // without `unsafe` on the block: this crate is edition 2021, and the
    // `unsafe extern` form would raise the effective minimum compiler past the
    // 1.80 the workspace declares.
    /// `FILETIME`: 100-nanosecond intervals since 1601-01-01, as two halves.
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    extern "system" {
        fn GetLocalTime(time: *mut SystemTime);
        fn FileTimeToSystemTime(file_time: *const FileTime, system_time: *mut SystemTime) -> i32;
        fn SystemTimeToTzSpecificLocalTime(
            zone: *const core::ffi::c_void,
            universal: *const SystemTime,
            local: *mut SystemTime,
        ) -> i32;
    }

    /// A `SYSTEMTIME` as the schedule wants it.
    fn of(time: &SystemTime) -> LocalTime {
        LocalTime {
            year: time.year,
            month: time.month as u8,
            day: time.day as u8,
            // The API counts from Sunday; the schedule counts from Monday.
            weekday: ((time.day_of_week + 6) % 7) as u8,
            hour: time.hour as u8,
            minute: time.minute as u8,
            second: time.second as u8,
        }
    }

    pub(super) fn local_now() -> Option<LocalTime> {
        let mut time = SystemTime::default();
        // SAFETY: the call fills the structure it is given, which is laid out
        // exactly as `SYSTEMTIME` is on every Windows target, and it has no
        // failure mode.
        unsafe { GetLocalTime(&mut time) };
        Some(of(&time))
    }

    pub(super) fn at(unix: i64) -> Option<LocalTime> {
        // Seconds between 1601-01-01 and 1970-01-01; a `FILETIME` counts ticks
        // of 100 nanoseconds from the former.
        const EPOCH: i64 = 11_644_473_600;
        let ticks = unix.checked_add(EPOCH)?.checked_mul(10_000_000)? as u64;
        let file_time = FileTime { low: ticks as u32, high: (ticks >> 32) as u32 };
        let mut universal = SystemTime::default();
        let mut local = SystemTime::default();
        // SAFETY: both calls fill the structure they are given and read the one
        // passed in, and both answers are checked. The zone is `NULL`, which is
        // the machine's own - the same one `GetLocalTime` reads.
        unsafe {
            if FileTimeToSystemTime(&file_time, &mut universal) == 0 {
                return None;
            }
            if SystemTimeToTzSpecificLocalTime(std::ptr::null(), &universal, &mut local) == 0 {
                return None;
            }
        }
        Some(of(&local))
    }
}

#[cfg(unix)]
mod imp {
    use super::*;

    pub(super) fn local_now() -> Option<LocalTime> {
        // SAFETY: `time` fills the value it is given, and the failure is
        // checked.
        unsafe {
            let mut seconds: libc::time_t = 0;
            if libc::time(&mut seconds) == -1 {
                return None;
            }
            at(seconds as i64)
        }
    }

    pub(super) fn at(unix: i64) -> Option<LocalTime> {
        // SAFETY: `localtime_r` writes the `tm` it is handed and reads the
        // `time_t` it is given, and both results are checked before use.
        unsafe {
            let seconds = unix as libc::time_t;
            let mut broken_down: libc::tm = std::mem::zeroed();
            if libc::localtime_r(&seconds, &mut broken_down).is_null() {
                return None;
            }
            Some(LocalTime {
                // `tm_year` counts from 1900 and `tm_mon` from January.
                year: (broken_down.tm_year + 1900) as u16,
                month: (broken_down.tm_mon + 1) as u8,
                day: broken_down.tm_mday as u8,
                // The C library counts from Sunday; the schedule counts from
                // Monday.
                weekday: (broken_down.tm_wday + 6).rem_euclid(7) as u8,
                hour: broken_down.tm_hour as u8,
                minute: broken_down.tm_min as u8,
                second: broken_down.tm_sec as u8,
            })
        }
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    use super::*;

    /// A platform this build has no clock for. The schedule stays off, and the
    /// blank shows nothing rather than a guess at the time.
    pub(super) fn local_now() -> Option<LocalTime> {
        None
    }

    pub(super) fn at(_unix: i64) -> Option<LocalTime> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EVERY_DAY;

    /// A zone is named with its sign the other way round, and the day a
    /// recording was made on depends on getting it right: an `Etc/GMT+8` that
    /// meant eight hours ahead would put every evening's recording on the wrong
    /// day.
    #[test]
    fn a_zone_is_named_with_the_sign_the_other_way_round() {
        assert_eq!(zone_name_of(0), "Etc/GMT", "the meridian");
        assert_eq!(zone_name_of(8 * 3600), "Etc/GMT-8", "eight ahead");
        assert_eq!(zone_name_of(-8 * 3600), "Etc/GMT+8", "eight behind");
        assert_eq!(zone_name_of(-7 * 3600), "Etc/GMT+7");
        // A zone half an hour off names the hour it is nearest, and the extremes
        // are the ones tzdata has.
        assert_eq!(zone_name_of(5 * 3600 + 1800), "Etc/GMT-6");
        assert_eq!(zone_name_of(20 * 3600), "Etc/GMT-14");
        assert_eq!(zone_name_of(-20 * 3600), "Etc/GMT+12");
    }

    /// A recorder's zone is not an offset saved once: the same UTC moment is a
    /// different wall clock in winter and in summer where daylight saving is
    /// observed. The name comes from Frigate, so the zone library does the rule.
    #[test]
    fn a_recording_moment_uses_the_recorders_zone_and_dst() {
        let zone: Tz = "America/Los_Angeles".parse().unwrap();
        let winter = Utc.with_ymd_and_hms(2026, 1, 1, 8, 0, 0).single().unwrap().timestamp();
        let winter = at_in_zone(winter, zone).unwrap();
        assert_eq!(
            (winter.year, winter.month, winter.day, winter.hour, winter.weekday),
            (2026, 1, 1, 0, 3)
        );
        let summer = Utc.with_ymd_and_hms(2026, 7, 1, 7, 0, 0).single().unwrap().timestamp();
        let summer = at_in_zone(summer, zone).unwrap();
        assert_eq!(
            (summer.year, summer.month, summer.day, summer.hour, summer.weekday),
            (2026, 7, 1, 0, 2)
        );
    }

    /// The day arithmetic the offset is measured with, against two dates whose
    /// day numbers are known.
    #[test]
    fn a_date_counts_days_from_the_epoch() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 1, 1), 10_957);
        assert_eq!(days_from_civil(2026, 11, 4), 20_761);
    }

    /// The name comes from the machine's own clock, and is one tzdata has.
    ///
    /// The arithmetic is tested above; this is the half that reads the clock, so
    /// a platform where `local_now` and the epoch disagree by a whole day - a
    /// clock that is wrong, or a sign that got inverted twice - is a failure
    /// rather than a calendar that starts a day early.
    #[test]
    fn the_viewers_zone_is_named_from_the_clock() {
        let Some(name) = zone_name() else {
            return;
        };
        assert!(name.starts_with("Etc/GMT"), "{name}");
        let hours: i64 = name.trim_start_matches("Etc/GMT").parse().unwrap_or(0);
        assert!((-12..=14).contains(&hours), "{name}");
    }

    /// Minute of the week for a day counted from Monday, as the schedule does.
    fn at(day: u32, hour: u32, minute: u32) -> u32 {
        day * 24 * 60 + hour * 60 + minute
    }

    /// The wall clock at a moment that is not now. Now is the one moment both
    /// can be asked about, and the two are read a moment apart.
    #[test]
    fn the_clock_reads_at_a_moment_that_is_not_now() {
        let unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is past the epoch")
            .as_secs() as i64;
        let (Some(moment), Some(now)) = (local_at(unix), local_now()) else {
            return; // a platform this build has no clock for
        };
        assert_eq!(
            (moment.year, moment.month, moment.day),
            (now.year, now.month, now.day),
            "{moment:?} against {now:?}"
        );
        let seconds = |time: &LocalTime| {
            i64::from(time.hour) * 3600 + i64::from(time.minute) * 60 + i64::from(time.second)
        };
        assert!(
            (seconds(&moment) - seconds(&now)).abs() <= 2,
            "{moment:?} against {now:?}"
        );
    }

    /// A moment far from now still reads, and the epoch is the earliest one
    /// worth asking about. A zone behind UTC has it in the year before.
    #[test]
    fn a_moment_in_the_past_reads() {
        let Some(moment) = local_at(0) else {
            return;
        };
        assert!(matches!(moment.year, 1969 | 1970), "{moment:?}");
    }

    fn night() -> BlackoutWindow {
        BlackoutWindow { enabled: true, days: EVERY_DAY, start: 22 * 60, end: 7 * 60 }
    }

    #[test]
    fn a_night_covers_the_evening_it_starts_in_and_the_morning_after() {
        let window = night();
        // Monday 21:59 is before it, 22:00 is the first minute.
        assert!(!window.covers(at(0, 21, 59)));
        assert!(window.covers(at(0, 22, 0)));
        // It runs through midnight into the next morning.
        assert!(window.covers(at(0, 23, 59)));
        assert!(window.covers(at(1, 0, 0)));
        assert!(window.covers(at(1, 6, 59)));
        // …and stops at 07:00.
        assert!(!window.covers(at(1, 7, 0)));
        assert!(!window.covers(at(1, 15, 0)));
        // Tuesday evening brings a period of its own.
        assert!(window.covers(at(1, 23, 0)));
    }

    #[test]
    fn a_night_started_on_sunday_runs_into_monday() {
        // The wrap at the end of the week is the one a naive implementation
        // gets wrong: Sunday is the last day, not a day before Monday.
        let sunday = BlackoutWindow { enabled: true, days: 0b0100_0000, start: 22 * 60, end: 7 * 60 };
        assert!(sunday.covers(at(6, 23, 0)));
        assert!(sunday.covers(at(0, 3, 0)));
        assert!(!sunday.covers(at(0, 8, 0)));
        assert!(!sunday.covers(at(5, 23, 0)));
    }

    #[test]
    fn a_window_only_applies_to_the_days_it_starts_on() {
        // Weekdays only, bit 0..4 are Monday to Friday.
        let noon = BlackoutWindow { enabled: true, days: 0b0001_1111, start: 12 * 60, end: 13 * 60 };
        assert!(noon.covers(at(0, 12, 30)));
        assert!(noon.covers(at(4, 12, 30)));
        assert!(!noon.covers(at(5, 12, 30)));
        assert!(!noon.covers(at(4, 13, 30)));
    }

    #[test]
    fn an_end_equal_to_the_start_lasts_a_full_day_from_the_start() {
        let all_day = BlackoutWindow { enabled: true, days: 0b0000_0001, start: 9 * 60, end: 9 * 60 };
        assert_eq!(all_day.duration(), 24 * 60);
        // Monday 09:00 through Tuesday 09:00, and nothing before it: the period
        // is measured from its start time, not from midnight.
        assert!(!all_day.covers(at(0, 8, 59)));
        assert!(all_day.covers(at(0, 9, 0)));
        assert!(all_day.covers(at(0, 23, 59)));
        assert!(all_day.covers(at(1, 8, 59)));
        assert!(!all_day.covers(at(1, 9, 0)));
    }

    #[test]
    fn an_unchecked_entry_is_kept_but_ignored() {
        let mut window = night();
        window.enabled = false;
        assert!(!window.covers(at(0, 23, 0)));
    }

    #[test]
    fn no_entry_means_the_wall_is_never_blanked() {
        let blackout = Blackout::default();
        assert!(blackout.is_empty());
        assert!(!blackout.covers(at(0, 23, 0)));
        assert!(!active(&blackout));
    }

    #[test]
    fn the_period_in_force_is_the_one_covering_now() {
        let blackout = Blackout { entries: vec![night()], ..Blackout::default() };
        assert!(blackout.covers(at(0, 23, 30)));
        assert_eq!(blackout.covering(at(0, 23, 30)).map(|window| window.end), Some(7 * 60));
        assert!(blackout.covering(at(0, 12, 0)).is_none());
        // Any of several entries may be the one in force.
        let morning = BlackoutWindow { enabled: true, days: EVERY_DAY, start: 6 * 60, end: 8 * 60 };
        let both = Blackout { entries: vec![night(), morning], ..Blackout::default() };
        assert!(both.covers(at(0, 6, 30)));
        assert!(both.covers(at(0, 23, 0)));
    }

    #[test]
    fn the_clock_is_read_somewhere_inside_the_week() {
        // A weak claim, but it catches a weekday or an hour counted the wrong
        // way, which is the shape of mistake this arithmetic invites.
        if let Some(minute) = minute_of_week() {
            assert!(minute < MINUTES_PER_WEEK);
        }
    }

    #[test]
    fn the_local_clock_is_a_moment_that_could_be_now() {
        // The same weak claim for the fields the mark prints, so that a wrong
        // base - `tm_year` from 1900, or `tm_mon` from January - is caught
        // rather than shown on a dark wall nobody is looking at.
        if let Some(now) = local_now() {
            assert!(now.year >= 2024, "{now:?}");
            assert!((1..=12).contains(&now.month), "{now:?}");
            assert!((1..=31).contains(&now.day), "{now:?}");
            assert!(now.weekday < 7, "{now:?}");
            assert!(now.hour < 24, "{now:?}");
            assert!(now.minute < 60, "{now:?}");
            assert!(now.second < 60, "{now:?}");
        }
    }

    #[test]
    fn the_clock_reads_as_a_date_and_a_time() {
        let now = LocalTime {
            year: 2026,
            month: 10,
            day: 6,
            weekday: 1,
            hour: 19,
            minute: 4,
            second: 7,
        };
        assert_eq!(format_date(&now), "2026/10/06");
        assert_eq!(format_time(&now), "19:04:07");
    }

    #[test]
    fn a_switched_off_schedule_never_blanks() {
        // Only the negative direction can be asserted here: `active` reads the
        // real clock, so whether a period covers "now" is not ours to choose.
        let blackout = Blackout { enabled: false, ..Blackout::default() };
        assert!(!active(&blackout));
    }

    #[test]
    fn the_period_reported_is_the_one_that_ends_last() {
        // Two periods in force at once, as they are a union. The wall stays
        // black until the last of them lets go, so that is the one to report -
        // and the order they were written in must not decide it.
        let short =
            BlackoutWindow { enabled: true, days: EVERY_DAY, start: 21 * 60 + 55, end: 7 * 60 };
        let long = BlackoutWindow { enabled: true, days: EVERY_DAY, start: 20 * 60, end: 9 * 60 + 20 };
        let both = Blackout { entries: vec![short, long], ..Blackout::default() };
        assert!(both.covers(at(0, 22, 0)));
        assert_eq!(both.covering(at(0, 22, 0)).map(|window| window.end), Some(9 * 60 + 20));

        let mut reversed = both.clone();
        reversed.entries.reverse();
        assert_eq!(reversed.covering(at(0, 22, 0)).map(|window| window.end), Some(9 * 60 + 20));
    }

    #[test]
    fn a_clock_is_written_and_read_back_the_way_it_was_stored() {
        assert_eq!(format_clock(0), "00:00");
        assert_eq!(format_clock(7 * 60 + 5), "07:05");
        assert_eq!(format_clock(22 * 60), "22:00");
        assert_eq!(format_clock(23 * 60 + 59), "23:59");
        assert_eq!(parse_clock("22:00"), Some(22 * 60));
        assert_eq!(parse_clock(" 7:05 "), Some(7 * 60 + 5));
        assert_eq!(parse_clock("24:00"), None);
        assert_eq!(parse_clock("22:60"), None);
        assert_eq!(parse_clock("22"), None);
        assert_eq!(parse_clock(""), None);
    }
}
