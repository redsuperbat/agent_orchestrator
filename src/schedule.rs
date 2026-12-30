//! Threads that start later: reading and showing the time.

use crate::config;
use color_eyre::{
    Result,
    eyre::{bail, eyre},
};
use jiff::{
    Span, Timestamp, ZonedDateTime,
    civil::{Date, Time},
    tz::TimeZone,
};

/// The time that is meant by `18:00` (the next time it is), `tomorrow 9:00`, `2026-12-31 09:00` or
/// `2h 30m` (from now). ISO 8601 works too, such as `2026-12-31T09:00:00+01:00` and `PT2H`.
pub fn parse(text: &str) -> Result<i64> {
    let now = ZonedDateTime::now();
    let at = read(text.trim(), &now)?.ok_or_else(|| {
        eyre!("\"{text}\" is not a time: try 18:00, tomorrow 9:00, 2026-12-31 09:00 or 2h")
    })?;
    if at <= now {
        bail!("{text} is in the past");
    }
    Ok(at.timestamp().as_second())
}

/// None when it isn't in a form we know.
fn read(text: &str, now: &ZonedDateTime) -> Result<Option<ZonedDateTime>> {
    // With an offset or a Z, it says itself which moment it is.
    if let Ok(at) = text.parse::<Timestamp>() {
        return Ok(Some(ZonedDateTime::new(at, now.time_zone().clone())));
    }
    let time = |s: &str| {
        let formats = ["%H:%M", "%H:%M:%S%.f"];
        formats.iter().find_map(|f| Time::strptime(f, s).ok())
    };
    let on = |date: Date, time: Time| {
        date.to_datetime(time)
            .to_zoned_datetime(now.time_zone().clone())
    };
    if let Some(time) = time(text) {
        let today = on(now.date(), time)?;
        return Ok(Some(if today > *now {
            today
        } else {
            on(now.date().tomorrow()?, time)?
        }));
    }
    if let Some((day, clock)) = text.rsplit_once([' ', 'T'])
        && let Some(time) = time(clock)
    {
        let date = match day.trim().to_lowercase().as_str() {
            "today" => Some(now.date()),
            "tomorrow" => Some(now.date().tomorrow()?),
            day => day.parse().ok(),
        };
        return Ok(date.map(|date| on(date, time)).transpose()?);
    }
    let span = text.strip_prefix("in ").unwrap_or(text);
    match span.parse::<Span>() {
        Ok(span) => Ok(Some(now.checked_add(span)?)),
        Err(_) => Ok(None),
    }
}

/// `18:00` for today, or else `Thu 31 Dec 09:00`.
pub fn describe(at: i64) -> String {
    let Ok(at) = Timestamp::from_second(at) else {
        return String::new();
    };
    let at = ZonedDateTime::new(at, TimeZone::system());
    let format = if at.date() == ZonedDateTime::now().date() {
        "%H:%M"
    } else {
        "%a %-d %b %H:%M"
    };
    at.strftime(format).to_string()
}

/// Whether a sidebar runs, which starts the threads when it is time.
pub fn sidebar_runs() -> bool {
    let lock = std::fs::File::open(config::data_dir().join("ui.lock"));
    lock.is_ok_and(|lock| lock.try_lock_shared().is_err())
}
