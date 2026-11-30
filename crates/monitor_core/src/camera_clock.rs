//! The wall clocks of cameras reached directly over ONVIF.
//!
//! A camera prints its own local time onto the picture, while the timestamps
//! xgview works with are instants in UTC. To make the corner of a live picture
//! agree with the number burned into it, the device is asked for its wall clock
//! once and the difference between that clock and the client's UTC is kept.
//! The client's own UTC clock then advances the number: changing the client's
//! timezone, or travelling with it, cannot move a clock that never reads the
//! client's local time.
//!
//! Only `LocalDateTime` is trusted. Field cameras report a `UTCDateTime` an
//! hour behind the real one in winter and `TZ` strings with daylight-saving
//! rules that do not hold, while the local fields agree with the picture. The
//! difference is a plain number of seconds, not a timezone: it is copied onto
//! the client's UTC clock and needs no rules of its own.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Datelike, Timelike, Utc};

use crate::blackout::LocalTime;
use crate::discovery::onvif::{OnvifClient, OnvifWallClock};

/// How long a fetched difference is used before the camera is asked again.
///
/// A device may be set forward by NTP, or have its timezone changed by somebody
/// at the box. Asking every frame would be a SOAP request per picture; once
/// every half hour keeps the corner within a few seconds of the picture for
/// weeks on end, and costs one request per camera per half hour. The poll that
/// owns this cadence lives in the application; this module only holds the last
/// answer so a failed read leaves the last good clock showing rather than
/// dropping the corner back to the client's own zone.
pub const REFRESH: Duration = Duration::from_secs(30 * 60);

/// Camera wall clock read as UTC, minus the client's UTC at that moment.
type Difference = i64;

static WALLS: OnceLock<RwLock<HashMap<String, Difference>>> = OnceLock::new();

fn walls() -> &'static RwLock<HashMap<String, Difference>> {
    WALLS.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Remembers the difference between one camera's wall clock and the client's
/// UTC. An unparseable reply is simply not stored, leaving the last good
/// difference in place.
pub fn adopt(id: &str, wall: OnvifWallClock, at: DateTime<Utc>) {
    let Some(wall_seconds) = wall.as_utc_seconds() else {
        return;
    };
    let difference = wall_seconds.saturating_sub(at.timestamp());
    if let Ok(mut map) = walls().write() {
        map.insert(id.to_string(), difference);
    }
}

/// The remembered difference for a camera, once it has answered at least once.
/// Kept indefinitely: a failed refresh must not blank the corner or move it
/// back to the client's zone, and the difference between two clocks does not
/// drift enough in half an hour to be worth throwing away.
pub fn difference_of(id: &str) -> Option<i64> {
    walls().read().ok()?.get(id).copied()
}

/// The camera's wall clock now, by advancing the remembered difference with
/// the client's UTC clock. `None` only until the camera has answered once.
pub fn wall_now(id: &str) -> Option<LocalTime> {
    let difference = difference_of(id)?;
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    let shown = DateTime::from_timestamp(seconds.saturating_add(difference), 0)?;
    Some(LocalTime {
        year: shown.year() as u16,
        month: shown.month() as u8,
        day: shown.day() as u8,
        weekday: shown.weekday().num_days_from_monday() as u8,
        hour: shown.hour() as u8,
        minute: shown.minute() as u8,
        second: shown.second() as u8,
    })
}

/// Asks one camera for its wall clock. The request is timed at its midpoint,
/// so a fraction of the round trip is taken off the difference - on a local
/// network it is a few milliseconds, below the one-second resolution of the
/// device's answer, but it keeps the arithmetic honest.
pub async fn refresh(id: &str, client: &OnvifClient) {
    let sent = Utc::now();
    match client.get_local_time().await {
        Ok(wall) => {
            let got = Utc::now();
            let middle = sent.timestamp_millis().saturating_add(got.timestamp_millis()) / 2;
            let at = DateTime::from_timestamp_millis(middle).unwrap_or(got);
            adopt(id, wall, at);
        }
        Err(err) => {
            tracing::debug!(
                target: "xgview::camera_clock",
                %err,
                "the camera's wall clock could not be read"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_difference_is_carried_across_a_travelling_client() {
        // 07:29 on the camera against 15:29 UTC is a difference of -8h. No
        // local timezone is involved: the numbers are copied onto UTC.
        let wall = OnvifWallClock {
            year: 2026,
            month: 11,
            day: 30,
            hour: 7,
            minute: 29,
            second: 31,
        };
        let at = DateTime::from_timestamp(1_796_052_571, 0).expect("in range");
        assert_eq!(at.format("%Y-%m-%d %H:%M:%S").to_string(), "2026-11-30 15:29:31");
        let wall_seconds = wall.as_utc_seconds().expect("a valid clock");
        let difference = wall_seconds - at.timestamp();
        assert_eq!(difference, -8 * 3600);

        let shown = DateTime::from_timestamp(at.timestamp() + difference, 0).expect("in range");
        assert_eq!(shown.format("%Y-%m-%d %H:%M:%S").to_string(), "2026-11-30 07:29:31");
    }

    #[test]
    fn a_negative_difference_crosses_midnight_backwards() {
        // A camera eight hours behind, read just after midnight UTC: its wall
        // clock is the previous afternoon. The day has to step back with the
        // hour, not stay on the UTC date.
        let utc = DateTime::from_timestamp(1_795_998_600, 0).expect("in range");
        assert_eq!(utc.format("%Y-%m-%d %H:%M:%S").to_string(), "2026-11-30 00:30:00");
        let difference = -8 * 3600;
        let shown = DateTime::from_timestamp(utc.timestamp() + difference, 0).expect("in range");
        assert_eq!(shown.format("%Y-%m-%d %H:%M:%S").to_string(), "2026-11-29 16:30:00");
    }

    #[test]
    fn an_unreadable_answer_keeps_the_last_clock() {
        let id = "a-camera-that-will-not-answer-again";
        let wall = OnvifWallClock {
            year: 2026,
            month: 11,
            day: 30,
            hour: 7,
            minute: 29,
            second: 31,
        };
        let at = DateTime::from_timestamp(1_796_052_571, 0).expect("in range");
        adopt(id, wall, at);
        let first = difference_of(id);
        assert_eq!(first, Some(-8 * 3600));

        // A reply with no month is not a clock; adopting it must not clear the
        // one already showing.
        adopt(id, OnvifWallClock { month: 0, ..wall }, at);
        assert_eq!(difference_of(id), first);
    }
}
