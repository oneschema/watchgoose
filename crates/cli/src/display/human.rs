// SPDX-License-Identifier: MPL-2.0

use std::time::Duration;
use watchgoose_types::units::{ByteSize, ProcessId};

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
const YEAR: u64 = 365 * DAY;

pub fn number(n: u64) -> String {
    let digits = n.to_string();
    let mut text = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

pub fn count(n: u64, singular: &str, plural: &str) -> String {
    format!("{} {}", number(n), if n == 1 { singular } else { plural })
}

// <llm-prose>
/// Rounds down, showing the smaller unit only when it matters: `1 hour 50 minutes`, but
/// `3 hours`.
// </llm-prose>
pub fn duration(duration: Duration) -> String {
    let millis = duration.as_millis();
    let seconds = duration.as_secs();
    if millis == 0 {
        "under 1 ms".to_owned()
    } else if seconds == 0 {
        format!("{millis} ms")
    } else if seconds < 10 {
        match duration.subsec_millis() / 100 {
            0 => count(seconds, "second", "seconds"),
            tenths => format!("{seconds}.{tenths} seconds"),
        }
    } else if seconds < MINUTE {
        count(seconds, "second", "seconds")
    } else if seconds < HOUR {
        two_units(seconds, (MINUTE, "minute", "minutes"), (1, "second", "seconds"))
    } else if seconds < DAY {
        two_units(seconds, (HOUR, "hour", "hours"), (MINUTE, "minute", "minutes"))
    } else if seconds < YEAR {
        two_units(seconds, (DAY, "day", "days"), (HOUR, "hour", "hours"))
    } else {
        two_units(seconds, (YEAR, "year", "years"), (DAY, "day", "days"))
    }
}

pub fn ago(since: Duration) -> String {
    if since < Duration::from_secs(1) {
        "just now".to_owned()
    } else {
        format!("{} ago", duration(since))
    }
}

pub fn size(ByteSize(bytes): ByteSize) -> String {
    if bytes < 1000 {
        return count(bytes, "byte", "bytes");
    }
    let mut unit_size = 1000;
    let mut unit = "KB";
    for larger in ["MB", "GB", "TB", "PB", "EB"] {
        if bytes / unit_size < 1000 {
            break;
        }
        unit_size *= 1000;
        unit = larger;
    }
    let whole = bytes / unit_size;
    let tenths = bytes % unit_size / (unit_size / 10);
    if whole < 10 && tenths > 0 {
        format!("{whole}.{tenths} {unit}")
    } else {
        format!("{whole} {unit}")
    }
}

pub fn in_parentheses(process: Option<ProcessId>) -> String {
    process.map_or_else(String::new, |process| format!(" (process {process})"))
}

type Unit = (u64, &'static str, &'static str);

fn two_units(seconds: u64, large: Unit, small: Unit) -> String {
    let (large_size, singular, plural) = large;
    let large = seconds / large_size;
    let text = count(large, singular, plural);
    let (small_size, singular, plural) = small;
    let small = seconds % large_size / small_size;
    if large == 1 && small > 0 {
        format!("{text} {}", count(small, singular, plural))
    } else {
        text
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use hegel::{TestCase, generators as gs};

    #[hegel::test]
    fn numbers_only_get_commas(tc: TestCase) {
        let n = tc.draw(gs::integers::<u64>());
        let text = number(n);
        assert_eq!(text.replace(',', ""), n.to_string());
        let mut groups = text.split(',');
        let first = groups.next().expect("there is a first group");
        assert!((1..=3).contains(&first.len()), "{text}");
        assert!(groups.all(|group| group.len() == 3), "{text}");
    }

    #[test]
    fn durations_have_the_unit_that_a_person_would_use() {
        let cases = [
            (Duration::ZERO, "under 1 ms"),
            (Duration::from_micros(999), "under 1 ms"),
            (Duration::from_millis(1), "1 ms"),
            (Duration::from_micros(999_999), "999 ms"),
            (Duration::from_secs(1), "1 second"),
            (Duration::from_millis(1050), "1 second"),
            (Duration::from_millis(2350), "2.3 seconds"),
            (Duration::from_millis(59_999), "59 seconds"),
            (Duration::from_secs(MINUTE), "1 minute"),
            (Duration::from_secs(MINUTE + 1), "1 minute 1 second"),
            (Duration::from_secs(2 * MINUTE + 59), "2 minutes"),
            (Duration::from_secs(HOUR + 50 * MINUTE), "1 hour 50 minutes"),
            (Duration::from_secs(DAY + HOUR), "1 day 1 hour"),
            (Duration::from_secs(364 * DAY), "364 days"),
            (Duration::from_secs(1200 * YEAR), "1,200 years"),
        ];
        for (input, expected) in cases {
            assert_eq!(duration(input), expected, "{input:?}");
        }
        assert_eq!(ago(Duration::from_millis(999)), "just now");
        assert_eq!(ago(Duration::from_secs(1)), "1 second ago");
    }

    #[test]
    fn sizes_have_the_unit_that_a_person_would_use() {
        let cases = [
            (0, "0 bytes"),
            (1, "1 byte"),
            (999, "999 bytes"),
            (1000, "1 KB"),
            (1999, "1.9 KB"),
            (999_999, "999 KB"),
            (84_300_000, "84 MB"),
            (u64::MAX, "18 EB"),
        ];
        for (input, expected) in cases {
            assert_eq!(size(ByteSize(input)), expected, "{input}");
        }
    }
}
