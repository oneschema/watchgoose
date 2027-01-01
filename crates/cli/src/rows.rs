// SPDX-License-Identifier: MPL-2.0

use crate::{
    caller::Caller,
    clock::{Clock, Era},
    content::{self, Content, DiskRoot, HashCache},
    error::CommandError,
    fields::{ContentField, Field, FieldList},
    file::{Found, Version},
    filename::FileName,
    query::Audience,
    utf8::{AcceptedStrings, LeftOut},
    value::{Object, Table, Value},
};
use gander::{
    FileKind, PathRef, RelPath, Stat,
    view::{Stamp, Tick},
};
use std::cmp::Reverse;

const S_IFDOOR: u32 = 0o150_000;
const S_IFSOCK: u32 = 0o140_000;
const S_IFLNK: u32 = 0o120_000;
const S_IFREG: u32 = 0o100_000;
const S_IFBLK: u32 = 0o060_000;
const S_IFDIR: u32 = 0o040_000;
const S_IFCHR: u32 = 0o020_000;
const S_IFIFO: u32 = 0o010_000;

#[derive(Debug)]
pub struct Rows<'a> {
    fields: &'a [(&'static str, Field)],
    // <llm-prose>
    /// Stores all rows back to back. When `fields` is empty, each row is an empty object
    /// so there is still one item per file.
    // </llm-prose>
    cells: Vec<Value>,
    changed: Vec<Tick>,
    // <llm-prose>
    /// Trigger file names paired with their change tick. Unlike `cells` and `changed`,
    /// this keeps files left out by `accepted`, so it isn't parallel to them.
    // </llm-prose>
    names: Option<Vec<(Tick, RowName)>>,
    contents: Option<Vec<ContentRow>>,
    accepted: AcceptedStrings,
    left_out: LeftOut,
}

impl<'a> Rows<'a> {
    pub fn new(
        fields: &'a FieldList,
        audience: Audience,
        accepted: AcceptedStrings,
    ) -> Self {
        let has_contents =
            fields.fields.iter().any(|(_, field)| field.content().is_some());
        Self {
            fields: &fields.fields,
            cells: Vec::new(),
            changed: Vec::new(),
            names: match audience {
                Audience::Client => None,
                Audience::Trigger => Some(Vec::new()),
            },
            contents: has_contents.then(Vec::new),
            accepted,
            left_out: LeftOut::default(),
        }
    }

    // <llm-prose>
    /// Pre-allocating saves memory on large answers, because a growing `Vec` can need
    /// three times its old memory while moving its items.
    // </llm-prose>
    pub fn reserve(&mut self, rows: usize) {
        self.cells.reserve_exact(rows * self.fields.len().max(1));
        self.changed.reserve_exact(rows);
    }

    pub fn push(
        &mut self,
        path: PathRef<'_>,
        name: FileName<'_>,
        file: Found<'_>,
        is_new: bool,
        context: &RenderContext<'_>,
    ) {
        let changed = file.changed().tick;
        if let Some(names) = &mut self.names {
            names.push((changed, RowName(name.as_bytes().into())));
        }
        // <llm-prose>
        // We leave the file out regardless of the requested fields, so every answer lists
        // the same files.
        // </llm-prose>
        if !self.accepted.include(name.as_bytes()) {
            self.left_out.files += 1;
            return;
        }
        if self.fields.is_empty() {
            self.cells.push(Value::Object(Object::new()));
        }
        let stat = file.stat();
        let cells = self
            .fields
            .iter()
            .map(|(_, field)| context.render(name, file, stat.as_ref(), is_new, *field));
        self.cells.extend(cells);
        self.changed.push(changed);
        if let Some(contents) = &mut self.contents {
            let version = file.to_version();
            contents.push(ContentRow { path: path.to_path(), version });
        }
    }

    // <llm-prose>
    /// Sorts rows with the latest changes first to match `View::changed_since`. Callers
    /// must push rows in path order beforehand, because ties are broken by row index
    /// rather than path.
    // </llm-prose>
    pub fn sort_by_change(&mut self) {
        let mut order: Vec<usize> = (0..self.changed.len()).collect();
        order.sort_unstable_by_key(|row| (Reverse(self.changed[*row]), Reverse(*row)));
        reorder(&mut self.cells, self.fields.len().max(1), &order);
        reorder(&mut self.changed, 1, &order);
        if let Some(names) = &mut self.names {
            // <llm-prose>
            // Because `names` starts in path order, reversing it before a stable sort
            // matches the row order on ties.
            // </llm-prose>
            names.reverse();
            names.sort_by_key(|(changed, _)| Reverse(*changed));
        }
        if let Some(contents) = &mut self.contents {
            reorder(contents, 1, &order);
        }
    }

    pub fn read_contents(
        &mut self,
        context: &RenderContext<'_>,
        caller: &Caller,
    ) -> Result<Vec<RelPath>, CommandError> {
        let mut changed_files = Vec::new();
        let Some(contents) = &self.contents else { return Ok(changed_files) };
        let rows = self.cells.chunks_exact_mut(self.fields.len());
        for (row, ContentRow { path, version }) in rows.zip(contents) {
            caller.check()?;
            for (cell, (_, field)) in row.iter_mut().zip(self.fields) {
                let Some(field) = field.content() else { continue };
                let failed =
                    |reason: String| Value::object([("error", Value::Text(reason))]);
                *cell = match context.read(path, version, field, caller) {
                    Content::Read(Value::Bytes(target))
                        if !self.accepted.include(&target) =>
                    {
                        self.left_out.symlink_targets += 1;
                        Value::Null
                    }
                    Content::Read(value) => value,
                    Content::NotApplicable => Value::Null,
                    Content::Failed(reason) => failed(reason),
                    Content::Changed => {
                        changed_files.push(path.clone());
                        match field {
                            ContentField::AccessTime(_) => Value::Null,
                            ContentField::SymlinkTarget | ContentField::Sha1 => failed(
                                "the file changed while the query ran; query again"
                                    .to_owned(),
                            ),
                        }
                    }
                };
            }
        }
        // <llm-prose>
        // The client may have left while we hashed the last file.
        // </llm-prose>
        caller.check()?;
        Ok(changed_files)
    }

    pub fn into_matches(self, changed_files: Vec<RelPath>) -> Matches {
        let files = match self.fields {
            [] | [_] => Files::List(self.cells),
            fields => {
                let columns = fields.iter().map(|(name, _)| (*name).to_owned()).collect();
                Files::Table(Box::new(Table { columns, cells: self.cells }))
            }
        };
        let names = self.names.into_iter().flatten().map(|(_, name)| name).collect();
        Matches { files, names, left_out: self.left_out, changed_files }
    }
}

#[derive(Clone, Debug)]
pub struct Matches {
    pub files: Files,
    // <llm-prose>
    /// Matching file names for a trigger's command, or empty unless the search ran for
    /// `Audience::Trigger`. They follow the order of `files`, but also include files left
    /// out of `files` because of their names.
    // </llm-prose>
    pub names: Vec<RowName>,
    pub left_out: LeftOut,
    // <llm-prose>
    /// Files that changed after the search found them. In `files`, their hash or symlink
    /// target is an error, while their access time is null.
    // </llm-prose>
    pub changed_files: Vec<RelPath>,
}

#[derive(Clone, Debug)]
struct ContentRow {
    path: RelPath,
    version: Version,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowName(Box<[u8]>);

impl RowName {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

// <llm-prose>
/// Moves each row `order[i]` to `i` in place to avoid a second copy of the rows, which
/// would take a lot of memory for a large answer.
///
/// Each row is `width` consecutive items, and `order` must contain every row index once.
// </llm-prose>
fn reorder<T>(cells: &mut [T], width: usize, order: &[usize]) {
    let mut is_done = vec![false; order.len()];
    for first in 0..order.len() {
        let mut to = first;
        while !is_done[to] {
            is_done[to] = true;
            let from = order[to];
            if !is_done[from] {
                for column in 0..width {
                    cells.swap(to * width + column, from * width + column);
                }
                to = from;
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Files {
    List(Vec<Value>),
    Table(Box<Table>),
}

impl Files {
    pub fn len(&self) -> usize {
        match self {
            Self::List(files) => files.len(),
            Self::Table(table) => table.rows().len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Self::List(files) => files.is_empty(),
            Self::Table(table) => table.cells.is_empty(),
        }
    }

    pub fn truncate(&mut self, limit: usize) {
        match self {
            Self::List(files) => files.truncate(limit),
            Self::Table(table) => {
                table.cells.truncate(limit.saturating_mul(table.columns.len()));
            }
        }
    }
}

impl From<Files> for Value {
    fn from(files: Files) -> Self {
        match files {
            Files::List(files) => Self::Array(files),
            Files::Table(table) => Self::Table(table),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RenderContext<'a> {
    pub root: DiskRoot<'a>,
    pub hashes: &'a HashCache,
    pub era: Era,
}

impl RenderContext<'_> {
    fn render(
        &self,
        name: FileName<'_>,
        file: Found<'_>,
        stat: Option<&Stat>,
        is_new: bool,
        field: Field,
    ) -> Value {
        let from_stat = |read: fn(&Stat) -> u64| {
            stat.map_or(Value::Null, |stat| Value::Int(read(stat).cast_signed()))
        };
        match field {
            Field::Name => Value::Bytes(name.as_bytes().to_vec()),
            Field::Exists => Value::Bool(file.exists()),
            Field::New => Value::Bool(is_new),
            Field::Size => from_stat(|stat| stat.size),
            Field::Mode => from_stat(|stat| {
                u64::from(stat.permissions.bits() | type_bits(stat.kind))
            }),
            Field::Uid => from_stat(|stat| stat.uid.0.into()),
            Field::Gid => from_stat(|stat| stat.gid.0.into()),
            Field::Ino => from_stat(|stat| stat.id.ino.0),
            Field::Dev => from_stat(|stat| stat.id.dev.0),
            Field::Nlink => from_stat(|stat| stat.nlink),
            Field::Type => Value::text(type_letter(file.kind())),
            Field::CreatedClock => self.clock(file.created()),
            Field::ObservedClock => self.clock(file.changed()),
            Field::Time(time, unit) => {
                stat.map_or(Value::Null, |stat| unit.convert(time.of(stat)))
            }
            Field::Content(_) => Value::Null,
        }
    }

    fn read(
        &self,
        path: &RelPath,
        version: &Version,
        field: ContentField,
        caller: &Caller,
    ) -> Content {
        match field {
            ContentField::SymlinkTarget => {
                content::symlink_target(self.root, path, version)
            }
            ContentField::Sha1 => self.hashes.sha1(self.root, path, version, caller),
            ContentField::AccessTime(unit) => {
                content::access_time(self.root, path, version, unit)
            }
        }
    }

    fn clock(&self, stamp: Stamp) -> Value {
        Value::text(Clock { era: self.era, tick: stamp.tick }.to_string())
    }
}

fn type_bits(kind: FileKind) -> u32 {
    match kind {
        FileKind::File => S_IFREG,
        FileKind::Dir => S_IFDIR,
        FileKind::Symlink => S_IFLNK,
        FileKind::Fifo => S_IFIFO,
        FileKind::Socket => S_IFSOCK,
        FileKind::CharDevice => S_IFCHR,
        FileKind::BlockDevice => S_IFBLK,
        FileKind::Door => S_IFDOOR,
        FileKind::Unknown => 0,
    }
}

fn type_letter(kind: Option<FileKind>) -> &'static str {
    match kind {
        Some(FileKind::File) => "f",
        Some(FileKind::Dir) => "d",
        Some(FileKind::Symlink) => "l",
        Some(FileKind::Fifo) => "p",
        Some(FileKind::Socket) => "s",
        Some(FileKind::CharDevice) => "c",
        Some(FileKind::BlockDevice) => "b",
        Some(FileKind::Door) => "D",
        Some(FileKind::Unknown) | None => "?",
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use hegel::{TestCase, generators as gs};

    #[hegel::test(test_cases = 1000)]
    fn reordering_moves_whole_rows(tc: TestCase) {
        let keys = tc.draw(gs::vecs(gs::integers::<u8>()).max_size(30));
        let mut order: Vec<usize> = (0..keys.len()).collect();
        order.sort_by_key(|row| keys[*row]);
        for width in 1..4 {
            let mut cells: Vec<_> = (0..keys.len() * width).collect();
            reorder(&mut cells, width, &order);
            let expected = order.iter().flat_map(|row| row * width..(row + 1) * width);
            assert_eq!(cells, expected.collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_limit_counts_files() {
        let table = |height: i64| {
            let columns = vec!["size".to_owned(), "ino".to_owned()];
            let cells = (0..height * 2).map(Value::Int).collect();
            Files::Table(Box::new(Table { columns, cells }))
        };
        let list = |len: i64| Files::List((0..len).map(Value::Int).collect());
        for (limit, left) in [(0, 0), (2, 2), (3, 3), (usize::MAX, 3)] {
            for files in [table as fn(i64) -> Files, list] {
                let mut truncated = files(3);
                truncated.truncate(limit);
                assert_eq!(truncated, files(left));
            }
        }
    }
}
