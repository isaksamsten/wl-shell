//! Local, relative timestamps and the next instant their label changes.

use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};

pub fn unix_now() -> i64 {
    Timestamp::now().as_second()
}

pub(super) fn label(at: i64, now: &ZonedDateTime) -> (String, Option<i64>) {
    let Ok(timestamp) = Timestamp::from_second(at) else {
        return (String::new(), None);
    };
    let local = timestamp.to_zoned_datetime(now.time_zone().clone());
    let sec = now.timestamp().as_second();
    let age = sec - at;
    if (0..60).contains(&age) {
        return ("now".into(), Some(at + 60));
    }
    if (60..3600).contains(&age) {
        return (format!("{} min", age / 60), Some(at + (age / 60 + 1) * 60));
    }
    let midnight = || {
        now.tomorrow()
            .ok()?
            .start_of_day()
            .ok()
            .map(|t| t.timestamp().as_second())
            .filter(|&t| t > sec)
    };
    let (label, next) = if local.date() == now.date() {
        (local.strftime("%H:%M").to_string(), midnight())
    } else if now.date().yesterday().ok() == Some(local.date()) {
        ("Yesterday".into(), midnight())
    } else {
        (local.strftime("%Y-%m-%d").to_string(), None)
    };
    (
        label,
        if age < 0 {
            Some(next.map_or(at, |t| t.min(at)))
        } else {
            next
        },
    )
}

pub(super) fn local_now() -> ZonedDateTime {
    Timestamp::now().to_zoned_datetime(TimeZone::system())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_and_local_labels_have_their_own_deadlines() {
        let now: ZonedDateTime = "2026-12-05T18:35:00+01:00[Europe/Oslo]".parse().unwrap();
        let sec = now.timestamp().as_second();
        assert_eq!(label(sec - 25, &now), ("now".into(), Some(sec + 35)));
        assert_eq!(label(sec - 125, &now), ("2 min".into(), Some(sec + 55)));
        assert_eq!(label(sec - 3600, &now).0, "17:35");
        assert_eq!(label(sec - 86400, &now).0, "Yesterday");
        assert_eq!(label(sec - 172800, &now), ("2026-12-03".into(), None));
    }
}
