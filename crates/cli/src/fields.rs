// SPDX-License-Identifier: MPL-2.0

use crate::{error::CommandError, value::Value};
use gander::{BirthTime, Stat, Timestamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Name,
    Exists,
    New,
    Size,
    Mode,
    Uid,
    Gid,
    Ino,
    Dev,
    Nlink,
    Type,
    CreatedClock,
    ObservedClock,
    Time(TimeField, TimeUnit),
    Content(ContentField),
}

impl Field {
    pub fn content(self) -> Option<ContentField> {
        if let Self::Content(field) = self { Some(field) } else { None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeField {
    Modified,
    Changed,
}

impl TimeField {
    pub fn of(self, stat: &Stat) -> Timestamp {
        match self {
            Self::Modified => stat.mtime,
            // <llm-prose>
            // To match Watchman, we return the birth time as `ctime` when the system
            // reports one (on Windows).
            // </llm-prose>
            Self::Changed => stat.birth.map_or(stat.ctime, BirthTime::time),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentField {
    SymlinkTarget,
    Sha1,
    AccessTime(TimeUnit),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeUnit {
    Seconds,
    Milliseconds,
    Microseconds,
    Nanoseconds,
    FloatSeconds,
}

impl TimeUnit {
    pub fn convert(self, time: Timestamp) -> Value {
        let Timestamp { secs, nanos } = time;
        let nanos = i64::from(nanos);
        let scale = |per_second: i64| {
            let rest = nanos / (1_000_000_000 / per_second);
            Value::Int(secs.saturating_mul(per_second).saturating_add(rest))
        };
        match self {
            Self::Seconds => Value::Int(secs),
            Self::Milliseconds => scale(1_000),
            Self::Microseconds => scale(1_000_000),
            Self::Nanoseconds => scale(1_000_000_000),
            Self::FloatSeconds => Value::Real(secs as f64 + nanos as f64 * 1e-9),
        }
    }
}

pub const ALL_FIELDS: [(&str, Field); 30] = [
    ("name", Field::Name),
    ("exists", Field::Exists),
    ("new", Field::New),
    ("size", Field::Size),
    ("mode", Field::Mode),
    ("uid", Field::Uid),
    ("gid", Field::Gid),
    ("ino", Field::Ino),
    ("dev", Field::Dev),
    ("nlink", Field::Nlink),
    ("type", Field::Type),
    ("cclock", Field::CreatedClock),
    ("oclock", Field::ObservedClock),
    ("symlink_target", Field::Content(ContentField::SymlinkTarget)),
    ("content.sha1hex", Field::Content(ContentField::Sha1)),
    ("atime", Field::Content(ContentField::AccessTime(TimeUnit::Seconds))),
    ("atime_ms", Field::Content(ContentField::AccessTime(TimeUnit::Milliseconds))),
    ("atime_us", Field::Content(ContentField::AccessTime(TimeUnit::Microseconds))),
    ("atime_ns", Field::Content(ContentField::AccessTime(TimeUnit::Nanoseconds))),
    ("atime_f", Field::Content(ContentField::AccessTime(TimeUnit::FloatSeconds))),
    ("mtime", Field::Time(TimeField::Modified, TimeUnit::Seconds)),
    ("mtime_ms", Field::Time(TimeField::Modified, TimeUnit::Milliseconds)),
    ("mtime_us", Field::Time(TimeField::Modified, TimeUnit::Microseconds)),
    ("mtime_ns", Field::Time(TimeField::Modified, TimeUnit::Nanoseconds)),
    ("mtime_f", Field::Time(TimeField::Modified, TimeUnit::FloatSeconds)),
    ("ctime", Field::Time(TimeField::Changed, TimeUnit::Seconds)),
    ("ctime_ms", Field::Time(TimeField::Changed, TimeUnit::Milliseconds)),
    ("ctime_us", Field::Time(TimeField::Changed, TimeUnit::Microseconds)),
    ("ctime_ns", Field::Time(TimeField::Changed, TimeUnit::Nanoseconds)),
    ("ctime_f", Field::Time(TimeField::Changed, TimeUnit::FloatSeconds)),
];
pub const DEFAULT_FIELDS: [&str; 5] = ["name", "exists", "new", "size", "mode"];
pub const LEGACY_FIELDS: [&str; 14] = [
    "name", "exists", "size", "mode", "uid", "gid", "mtime", "ctime", "ino", "dev",
    "nlink", "new", "cclock", "oclock",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldList {
    pub fields: Vec<(&'static str, Field)>,
}

impl FieldList {
    pub fn parse(value: Option<&Value>) -> Result<Self, CommandError> {
        let Some(value) = value else { return Self::from_names(&DEFAULT_FIELDS) };
        let names = value.as_str_list().ok_or_else(|| {
            CommandError::query_parse("field list must be an array of strings")
        })?;
        Self::from_names(&names)
    }

    pub fn from_names(names: &[&str]) -> Result<Self, CommandError> {
        let mut fields = Vec::new();
        for name in names {
            let field =
                ALL_FIELDS.iter().find(|(known, _)| known == name).ok_or_else(|| {
                    CommandError::query_parse(format!("unknown field name '{name}'"))
                })?;
            if !fields.contains(field) {
                fields.push(*field);
            }
        }
        Ok(Self { fields })
    }

    pub fn contains(&self, wanted: Field) -> bool {
        self.fields.iter().any(|(_, field)| *field == wanted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::testing::empty_stat;
    use gander::FileKind;

    #[test]
    fn ctime_is_the_time_of_the_last_change_without_a_birth_time() {
        let at = |secs| Timestamp { secs, nanos: 0 };
        let stat = Stat { mtime: at(1), ctime: at(2), ..empty_stat(FileKind::File) };
        assert_eq!(TimeField::Changed.of(&stat), at(2));
        assert_eq!(TimeField::Modified.of(&stat), at(1));
    }

    #[cfg(windows)]
    #[test]
    fn ctime_is_the_birth_time() {
        let at = |secs| Timestamp { secs, nanos: 0 };
        let birth = BirthTime::from_windows(116_444_736_030_000_000);
        let stat =
            Stat { mtime: at(1), ctime: at(2), birth, ..empty_stat(FileKind::File) };
        assert_eq!(TimeField::Changed.of(&stat), at(3));
        assert_eq!(TimeField::Modified.of(&stat), at(1));
    }
}
