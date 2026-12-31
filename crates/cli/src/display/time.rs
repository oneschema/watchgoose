// SPDX-License-Identifier: MPL-2.0

use jiff::{Timestamp as Instant, tz::TimeZone};
use watchy_types::stat::Timestamp;

#[derive(Clone, Debug)]
pub struct Clock {
    pub zone: TimeZone,
}

pub fn local_time(time: Timestamp, clock: &Clock) -> Option<String> {
    let Timestamp { secs, nanos } = time;
    let instant = Instant::new(secs, i32::try_from(nanos).ok()?).ok()?;
    let local = instant.to_zoned(clock.zone.clone());
    Some(local.strftime("%Y-%m-%d %H:%M:%S").to_string())
}
