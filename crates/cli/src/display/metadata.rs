// SPDX-License-Identifier: MPL-2.0

use super::{
    human,
    page::{Page, Text},
    printable::Printable,
    theme::Level,
    time::{USUAL_DIGITS, fraction_digits, moment},
};
use crate::system::device_name;
use std::collections::BTreeMap;
use watchgoose_types::stat::{
    Access, DeviceId, FileId, FileKind, GroupId, Permissions, Stat, Timestamp,
    UnixAccess, UserId, WindowsAccess,
};

#[derive(Clone, Debug)]
pub struct OwnerNames {
    users: BTreeMap<u32, String>,
    groups: BTreeMap<u32, String>,
}

impl OwnerNames {
    // <llm-prose>
    /// Reads names from `/etc/passwd` and `/etc/group` contents. Asking the system
    /// instead can hit a server that may never respond.
    // </llm-prose>
    pub fn new(passwd: &str, group: &str) -> Self {
        Self { users: names_by_id(passwd), groups: names_by_id(group) }
    }
}

fn names_by_id(file: &str) -> BTreeMap<u32, String> {
    let mut names = BTreeMap::new();
    for line in file.lines() {
        let mut fields = line.split(':');
        if let (Some(name), Some(id)) = (fields.next(), fields.nth(1))
            && let Ok(id) = id.parse()
        {
            names.entry(id).or_insert_with(|| name.to_owned());
        }
    }
    names
}

pub fn kind_name(kind: FileKind) -> &'static str {
    match kind {
        FileKind::File => "file",
        FileKind::Dir => "directory",
        FileKind::Symlink => "symbolic link",
        FileKind::Fifo => "named pipe",
        FileKind::Socket => "socket",
        FileKind::CharDevice => "character device",
        FileKind::BlockDevice => "block device",
        FileKind::Door => "door",
        FileKind::Unknown => "special file",
    }
}

pub type Row = (&'static str, Text);

pub fn rows(page: &Page<'_>, stat: &Stat) -> Vec<Row> {
    values(page, stat, stat)
        .into_iter()
        .map(|Value { label, view, .. }| (label, Text::new().plain(&view)))
        .collect()
}

pub fn compared_rows(page: &Page<'_>, view: &Stat, disk: &Stat) -> Vec<Row> {
    let mut rows = Vec::new();
    if view.kind != disk.kind {
        push_both(page, &mut rows, "Kind", kind_name(view.kind), kind_name(disk.kind));
    }
    for Value { label, view, disk } in values(page, view, disk) {
        if view == disk {
            rows.push((label, Text::new().plain(&view)));
        } else {
            push_both(page, &mut rows, label, &view, &disk);
        }
    }
    rows
}

fn push_both(
    page: &Page<'_>,
    rows: &mut Vec<Row>,
    label: &'static str,
    view: &str,
    disk: &str,
) {
    let styles = page.styles();
    let text = |source: &str, value: &str| {
        let text = Text::new().word(styles.secondary, Printable::new(source));
        text.words(styles.level(Level::Note), value)
    };
    rows.push((label, text("watchgoose", view)));
    rows.push(("", text("disk      ", disk)));
}

struct Value {
    label: &'static str,
    view: String,
    disk: String,
}

fn values(page: &Page<'_>, view: &Stat, disk: &Stat) -> Vec<Value> {
    let clock = page.clock();
    let names = page.owner_names();
    let value = |label, of: &dyn Fn(&Stat) -> String| Value {
        label,
        view: of(view),
        disk: of(disk),
    };
    let time = |label, view: Timestamp, disk: Timestamp| {
        let digits = fraction_digits(view, disk);
        Value {
            label,
            view: moment(view, digits, clock),
            disk: moment(disk, digits, clock),
        }
    };
    let mut values = Vec::new();
    // <llm-prose>
    // Directory sizes vary by file system, so we show them only if `view` and `disk`
    // differ.
    // </llm-prose>
    if view.kind != FileKind::Dir || view.size != disk.size {
        values.push(value("Size", &|stat| size(stat)));
    }
    match (view.access, disk.access) {
        (Access::Unix(_), Access::Unix(_)) => {
            values.push(value("Permissions", &permissions));
            values.push(value("Owner", &|stat| owner(stat, names)));
        }
        (Access::Windows(_), _) | (_, Access::Windows(_)) => {
            values.push(value("Read-only", &permissions));
        }
    }
    values.push(value("Hard links", &|stat| human::number(stat.links)));
    values.push(time("Modified", view.modified, disk.modified));
    values.push(time("Changed", view.changed, disk.changed));
    match (view.created, disk.created) {
        (None, None) => {}
        (Some(view), Some(disk)) => values.push(time("Created", view, disk)),
        (view, disk) => {
            let created = |time: Option<Timestamp>| match time {
                Some(time) => moment(time, USUAL_DIGITS, clock),
                None => "unknown".to_owned(),
            };
            let view = created(view);
            let disk = created(disk);
            values.push(Value { label: "Created", view, disk });
        }
    }
    let label = match disk.access {
        Access::Unix(_) => "Inode",
        Access::Windows(_) => "File ID",
    };
    values.push(value(label, &identity));
    values
}

fn size(stat: &Stat) -> String {
    let bytes = human::count(stat.size.0, "byte", "bytes");
    if stat.size.0 < 1000 {
        bytes
    } else {
        format!("{bytes} ({})", human::size(stat.size))
    }
}

fn permissions(stat: &Stat) -> String {
    match stat.access {
        Access::Unix(UnixAccess { permissions, .. }) => {
            format!("{} ({:03o})", letters(permissions), permissions.0)
        }
        Access::Windows(WindowsAccess { read_only: true }) => "yes".to_owned(),
        Access::Windows(WindowsAccess { read_only: false }) => "no".to_owned(),
    }
}

fn letters(Permissions(mode): Permissions) -> String {
    let mut text = String::new();
    for (shift, special, search_and_special, only_special) in
        [(6, 0o4000, 's', 'S'), (3, 0o2000, 's', 'S'), (0, 0o1000, 't', 'T')]
    {
        let bits = mode >> shift;
        text.push(if bits & 4 != 0 { 'r' } else { '-' });
        text.push(if bits & 2 != 0 { 'w' } else { '-' });
        text.push(match (bits & 1 != 0, mode & special != 0) {
            (true, true) => search_and_special,
            (false, true) => only_special,
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    text
}

fn owner(stat: &Stat, names: &OwnerNames) -> String {
    let Access::Unix(UnixAccess { user, group, .. }) = stat.access else {
        return String::new();
    };
    let named = |names: &BTreeMap<u32, String>, id: u32| match names.get(&id) {
        Some(name) => format!("{name} ({id})"),
        None => id.to_string(),
    };
    let UserId(user) = user;
    let GroupId(group) = group;
    format!("{}, group {}", named(&names.users, user), named(&names.groups, group))
}

fn identity(stat: &Stat) -> String {
    let DeviceId(device) = stat.device;
    let FileId(file) = stat.file;
    match stat.access {
        Access::Unix(_) => format!("{file} on device {}", device_name(device)),
        Access::Windows(_) => format!("{file:x} on volume {device:x}"),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_the_first_line_with_the_id() {
        let file = "root:x:0:0::/root:\ntoor:x:0:0::/:\n# comment\n\n+::::::\nme:x:7\n";
        let expected = [(0, "root".to_owned()), (7, "me".to_owned())];
        assert_eq!(names_by_id(file), BTreeMap::from(expected));
    }
}
