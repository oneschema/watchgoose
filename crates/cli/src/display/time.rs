// SPDX-License-Identifier: MPL-2.0

use super::human;
use jiff::{Timestamp as Instant, tz::TimeZone};
use std::{cmp::Ordering, time::Duration};
use watchgoose_types::stat::Timestamp;

pub const USUAL_DIGITS: usize = 3;

#[derive(Clone, Debug)]
pub struct Clock {
    pub now: Timestamp,
    pub zone: TimeZone,
}

pub fn moment(time: Timestamp, digits: usize, clock: &Clock) -> String {
    let Timestamp { secs, nanos } = time;
    let Some(mut text) = local_time(time, clock) else {
        return format!("{secs} seconds and {nanos} nanoseconds from the start of 1970");
    };
    let fraction = &format!("{nanos:09}")[..digits];
    if fraction.bytes().any(|digit| digit != b'0') || digits > USUAL_DIGITS {
        text.push('.');
        text.push_str(fraction);
    }
    if clock.zone == TimeZone::UTC {
        text.push_str(" UTC");
    }
    let age = match clock.now.cmp(&time) {
        Ordering::Less => {
            let ahead = human::duration(between(clock.now, time));
            format!("{ahead} in the future")
        }
        Ordering::Equal | Ordering::Greater => human::ago(between(time, clock.now)),
    };
    format!("{text} ({age})")
}

pub fn fraction_digits(one: Timestamp, other: Timestamp) -> usize {
    let one_digits = format!("{:09}", one.nanos);
    let other_digits = format!("{:09}", other.nanos);
    let mut pairs = one_digits.bytes().zip(other_digits.bytes());
    match pairs.position(|(one, other)| one != other) {
        Some(first) if one.secs == other.secs => (first + 1).max(USUAL_DIGITS),
        Some(_) | None => USUAL_DIGITS,
    }
}

pub fn local_time(time: Timestamp, clock: &Clock) -> Option<String> {
    let Timestamp { secs, nanos } = time;
    let instant = Instant::new(secs, i32::try_from(nanos).ok()?).ok()?;
    let local = instant.to_zoned(clock.zone.clone());
    Some(local.strftime("%Y-%m-%d %H:%M:%S").to_string())
}

fn between(earlier: Timestamp, later: Timestamp) -> Duration {
    let nanos =
        |time: Timestamp| i128::from(time.secs) * 1_000_000_000 + i128::from(time.nanos);
    let nanos = u128::try_from(nanos(later) - nanos(earlier)).unwrap_or_default();
    let secs = u64::try_from(nanos / 1_000_000_000).unwrap_or(u64::MAX);
    Duration::new(secs, (nanos % 1_000_000_000) as u32)
}
