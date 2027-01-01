// SPDX-License-Identifier: MPL-2.0

use hegel::{TestCase, generators as gs};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    fs::{self, OpenOptions, Permissions},
    io, iter, mem,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
};

pub(super) const LOCK: &str = ".git/index.lock";
pub(super) const MADE: &str = "made";
const PATHS: [&str; 11] =
    ["a", "b.c", "A", "d", "d/a", "d/b.c", "d/A", "d/e", "d/e/a", "e", "e/a"];

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct TreePath(String);

impl TreePath {
    pub(super) fn new(path: &str) -> Self {
        Self(path.to_owned())
    }

    pub(super) fn as_str(&self) -> &str {
        &self.0
    }

    pub(super) fn basename(&self) -> &str {
        self.0.rsplit_once('/').map_or(&self.0, |(_, name)| name)
    }

    pub(super) fn is_made(&self) -> bool {
        self.0 == MADE
    }

    pub(super) fn parent(&self) -> Option<Self> {
        self.0.rsplit_once('/').map(|(dir, _)| Self::new(dir))
    }

    pub(super) fn below(&self, dir: &Self) -> Option<Self> {
        let rest = self.0.strip_prefix(&dir.0)?.strip_prefix('/')?;
        Some(Self::new(rest))
    }

    pub(super) fn ancestor_in(&self, dir: Option<&Self>) -> Option<Self> {
        let below = match dir {
            None => self.clone(),
            Some(dir) => self.below(dir)?,
        };
        let name = below.0.split('/').next().expect("a path has a name");
        Some(Self::joined(dir, name))
    }

    pub(super) fn depth(&self) -> usize {
        self.0.matches('/').count()
    }

    fn joined(dir: Option<&Self>, name: &str) -> Self {
        Self(dir.map_or_else(|| name.to_owned(), |dir| format!("{dir}/{name}")))
    }
}

impl fmt::Debug for TreePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl fmt::Display for TreePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Moment(pub(super) u32);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Entry {
    Dir,
    File { contents: String },
    Symlink,
}

impl Entry {
    pub(super) fn letter(&self) -> &'static str {
        match self {
            Self::Dir => "d",
            Self::File { .. } => "f",
            Self::Symlink => "l",
        }
    }

    pub(super) fn sha1(&self) -> Option<String> {
        match self {
            Self::File { contents } => {
                let digest = Sha1::digest(contents.as_bytes());
                Some(digest.iter().map(|byte| format!("{byte:02x}")).collect())
            }
            Self::Dir | Self::Symlink => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Size {
    Empty,
    Small,
    Large,
}

#[derive(Clone, Debug)]
pub(super) enum Change {
    Write(TreePath, Size),
    MakeDir(TreePath),
    Remove(TreePath),
    Rename(TreePath, TreePath),
    Symlink(TreePath),
    Flash(TreePath),
    MoveOut(TreePath),
    MoveIn(TreePath),
    MoveAwayAndBack(TreePath, Size),
    Link(TreePath, TreePath),
    LinkOutside(TreePath),
    WriteOutside(Size),
    CloseDir(TreePath),
    OpenDir(TreePath),
    LockVcs,
    UnlockVcs,
}

impl Change {
    fn paths(&self) -> Vec<&TreePath> {
        match self {
            Self::Write(path, _)
            | Self::MakeDir(path)
            | Self::Remove(path)
            | Self::Symlink(path)
            | Self::Flash(path)
            | Self::MoveOut(path)
            | Self::MoveIn(path)
            | Self::MoveAwayAndBack(path, _)
            | Self::LinkOutside(path)
            | Self::CloseDir(path)
            | Self::OpenDir(path) => vec![path],
            Self::Rename(from, to) | Self::Link(from, to) => vec![from, to],
            Self::WriteOutside(_) | Self::LockVcs | Self::UnlockVcs => Vec::new(),
        }
    }
}

#[hegel::composite]
pub(super) fn paths(tc: &TestCase) -> TreePath {
    TreePath::new(tc.draw(gs::sampled_from(PATHS.to_vec())))
}

#[hegel::composite]
fn dirs(tc: &TestCase) -> TreePath {
    TreePath::new(tc.draw(gs::sampled_from(vec!["d", "e", "d/e"])))
}

#[hegel::composite]
fn sizes(tc: &TestCase) -> Size {
    tc.draw(gs::sampled_from(vec![Size::Small, Size::Empty, Size::Large]))
}

#[hegel::composite]
pub(super) fn changes(tc: &TestCase) -> Change {
    match tc.draw(gs::integers::<u8>().max_value(29)) {
        0..=8 => Change::Write(tc.draw(paths()), tc.draw(sizes())),
        9..=12 => Change::Remove(tc.draw(paths())),
        13..=15 => Change::Rename(tc.draw(paths()), tc.draw(paths())),
        16 => Change::MakeDir(tc.draw(dirs())),
        17 => Change::Symlink(tc.draw(paths())),
        18 => Change::Flash(tc.draw(paths())),
        19 => Change::MoveOut(tc.draw(paths())),
        20 => Change::MoveIn(tc.draw(paths())),
        21 => Change::MoveAwayAndBack(tc.draw(dirs()), tc.draw(sizes())),
        22 => Change::Link(tc.draw(paths()), tc.draw(paths())),
        23 => Change::LinkOutside(tc.draw(paths())),
        24 => Change::WriteOutside(tc.draw(sizes())),
        25 => Change::CloseDir(tc.draw(dirs())),
        26 => Change::OpenDir(tc.draw(dirs())),
        27 => Change::LockVcs,
        _ => Change::UnlockVcs,
    }
}

#[derive(Debug)]
pub(super) struct PlannedChange {
    change: Change,
    contents: String,
    root: PathBuf,
    outside: PathBuf,
}

impl PlannedChange {
    pub(super) fn make(&self) {
        let at = |path: &TreePath| self.root.join(path.as_str());
        let make_parent = |path: &Path| {
            fs::create_dir_all(path.parent().expect("the root is above this path"))
        };
        let moved = self.outside.join("moved");
        let linked = self.outside.join("linked");
        let write = |path: &Path| fs::write(path, &self.contents);
        let _ = match &self.change {
            Change::Write(path, _) => {
                make_parent(&at(path)).and_then(|()| write(&at(path)))
            }
            Change::MakeDir(path) => fs::create_dir_all(at(path)),
            Change::Remove(path) => remove(&at(path)),
            Change::Rename(from, to) => fs::rename(at(from), at(to)),
            Change::Symlink(path) => symlink("no/where", at(path)),
            Change::Flash(path) => {
                let path = at(path);
                if path.symlink_metadata().is_err() && write(&path).is_ok() {
                    remove(&path)
                } else {
                    Ok(())
                }
            }
            Change::MoveOut(path) => {
                let _ = remove(&moved);
                fs::rename(at(path), &moved)
            }
            Change::MoveIn(path) => fs::rename(&moved, at(path)),
            Change::MoveAwayAndBack(path, _) => {
                let away = self.outside.join("away");
                fs::rename(at(path), &away).and_then(|()| {
                    let _ = write(&away.join("a"));
                    let _ = fs::remove_file(away.join("b.c"));
                    fs::rename(&away, at(path))
                })
            }
            Change::Link(from, to) => link(&at(from), &at(to)),
            Change::LinkOutside(path) => {
                let _ = remove(&linked);
                link(&at(path), &linked)
            }
            Change::WriteOutside(_) => {
                OpenOptions::new().write(true).open(&linked).and_then(|_| write(&linked))
            }
            Change::CloseDir(path) => set_mode_of_dir(&at(path), 0o000),
            Change::OpenDir(path) => set_mode_of_dir(&at(path), 0o755),
            Change::LockVcs => {
                let lock = self.root.join(LOCK);
                make_parent(&lock).and_then(|()| write(&lock))
            }
            Change::UnlockVcs => fs::remove_file(self.root.join(LOCK)),
        };
    }
}

// <llm-prose>
/// `set_permissions` makes watchgoose see the new hard link. Watchgoose can miss writes
/// through a link it never saw (a known limit).
// </llm-prose>
fn link(file: &Path, link: &Path) -> io::Result<()> {
    fs::hard_link(file, link)?;
    fs::set_permissions(file, Permissions::from_mode(0o644))
}

fn remove(path: &Path) -> io::Result<()> {
    if path.symlink_metadata()?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

fn set_mode_of_dir(path: &Path, mode: u32) -> io::Result<()> {
    if path.symlink_metadata()?.is_dir() {
        fs::set_permissions(path, Permissions::from_mode(mode))?;
    }
    Ok(())
}

#[derive(Debug)]
pub(super) struct Disk {
    root: PathBuf,
    outside: PathBuf,
    tree: BTreeMap<TreePath, Entry>,
    // <llm-prose>
    /// Paths stay here even after their other hard links are gone.
    // </llm-prose>
    linked: BTreeSet<TreePath>,
    changed: BTreeMap<TreePath, Moment>,
    next_contents: u32,
    synced: Moment,
    tried: BTreeSet<TreePath>,
    last_tried: BTreeMap<TreePath, Moment>,
}

impl Disk {
    pub(super) fn new(root: &Path, outside: &Path) -> Self {
        let mut disk = Self {
            root: root.to_owned(),
            outside: outside.to_owned(),
            tree: BTreeMap::new(),
            linked: BTreeSet::new(),
            changed: BTreeMap::new(),
            next_contents: 0,
            synced: Moment(0),
            tried: BTreeSet::new(),
            last_tried: BTreeMap::new(),
        };
        disk.look(Moment(0));
        disk
    }

    pub(super) fn tree(&self) -> &BTreeMap<TreePath, Entry> {
        &self.tree
    }

    pub(super) fn is_linked(&self, path: &TreePath) -> bool {
        self.linked.contains(path)
    }

    pub(super) fn has_linked(&self) -> bool {
        !self.linked.is_empty()
    }

    pub(super) fn has_changed_since(&self, path: &TreePath, moment: Moment) -> bool {
        self.changed.get(path).is_some_and(|changed| *changed > moment)
    }

    pub(super) fn synced(&self) -> Moment {
        self.synced
    }

    pub(super) fn note_sync(&mut self, now: Moment) {
        self.synced = now;
    }

    // <llm-prose>
    /// Checks `path` and its ancestor directories for paths differing only in case that
    /// may have changed since `moment`. Watchgoose may report `path` too in case the
    /// volume is case-insensitive, and reports a directory along with everything in it.
    // </llm-prose>
    pub(super) fn has_other_spelling_changed(
        &self,
        path: &TreePath,
        moment: Moment,
    ) -> bool {
        let mut tops = iter::successors(Some(path.clone()), TreePath::parent);
        tops.any(|top| {
            let mut others =
                self.changed.iter().chain(&self.last_tried).filter(|(other, _)| {
                    **other != top && other.0.eq_ignore_ascii_case(&top.0)
                });
            others.any(|(_, changed)| *changed >= moment)
        })
    }

    pub(super) fn is_locked(&self) -> bool {
        self.tree.contains_key(&TreePath::new(LOCK))
    }

    fn is_empty(&self, path: &TreePath) -> bool {
        self.tree.get(path) == Some(&Entry::File { contents: String::new() })
    }

    pub(super) fn note_unnoticed_write(&mut self) {
        self.tried.extend(["dir", "dir/file", "other"].map(TreePath::new));
    }

    pub(super) fn next_number(&mut self) -> u32 {
        self.next_contents += 1;
        self.next_contents
    }

    pub(super) fn plan(&mut self, change: Change) -> PlannedChange {
        let number = self.next_number();
        let size = match &change {
            // <llm-prose>
            // Overwriting an empty file with empty contents wouldn't be a visible change.
            // </llm-prose>
            Change::Write(path, Size::Empty) if self.is_empty(path) => Size::Small,
            Change::Write(_, size)
            | Change::MoveAwayAndBack(_, size)
            | Change::WriteOutside(size) => *size,
            Change::MakeDir(_)
            | Change::Remove(_)
            | Change::Rename(..)
            | Change::Symlink(_)
            | Change::Flash(_)
            | Change::MoveOut(_)
            | Change::MoveIn(_)
            | Change::Link(..)
            | Change::LinkOutside(_)
            | Change::CloseDir(_)
            | Change::OpenDir(_)
            | Change::LockVcs
            | Change::UnlockVcs => Size::Small,
        };
        self.tried.extend(change.paths().into_iter().cloned());
        let contents = match size {
            Size::Empty => String::new(),
            Size::Small => number.to_string(),
            Size::Large => format!("{number:-<20}"),
        };
        PlannedChange {
            change,
            contents,
            root: self.root.clone(),
            outside: self.outside.clone(),
        }
    }

    pub(super) fn look(&mut self, now: Moment) -> Difference {
        self.note(SeenTree::read(&self.root), now)
    }

    // <llm-prose>
    /// Removes the planned change paths so they aren't counted as changed until passed
    /// back to `note_tried`.
    // </llm-prose>
    pub(super) fn take_tried(&mut self) -> BTreeSet<TreePath> {
        mem::take(&mut self.tried)
    }

    pub(super) fn note_tried(&mut self, tried: BTreeSet<TreePath>) {
        self.tried.extend(tried);
    }

    pub(super) fn note(&mut self, seen: SeenTree, now: Moment) -> Difference {
        let SeenTree { tree, linked } = seen;
        let before = mem::replace(&mut self.tree, tree);
        self.linked.retain(|path| self.tree.contains_key(path));
        self.linked.extend(linked);
        let paths: BTreeSet<&TreePath> = before.keys().chain(self.tree.keys()).collect();
        let tried = mem::take(&mut self.tried);
        self.last_tried.extend(tried.iter().map(|path| (path.clone(), now)));
        let mut difference = Difference { tried, ..Difference::default() };
        for path in paths {
            let old = before.get(path);
            let new = self.tree.get(path);
            if old != new {
                difference.paths.insert(path.clone());
                self.changed.insert(path.clone(), now);
            }
            if old.is_some() != new.is_some() {
                difference.came_or_went.insert(path.clone());
            }
        }
        difference
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        let mut dirs = vec![self.root.clone(), self.outside.clone()];
        while let Some(dir) = dirs.pop() {
            let _ = fs::set_permissions(&dir, Permissions::from_mode(0o755));
            let Ok(listing) = fs::read_dir(&dir) else { continue };
            for listed in listing.flatten() {
                if listed.file_type().is_ok_and(|kind| kind.is_dir()) {
                    dirs.push(listed.path());
                }
            }
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct SeenTree {
    tree: BTreeMap<TreePath, Entry>,
    linked: BTreeSet<TreePath>,
}

impl SeenTree {
    pub(super) fn read(root: &Path) -> Self {
        let mut seen = Self::default();
        seen.walk(root, None);
        seen
    }

    fn walk(&mut self, root: &Path, dir: Option<&TreePath>) {
        let on_disk = dir.map_or(root.to_owned(), |dir| root.join(dir.as_str()));
        let Ok(listing) = fs::read_dir(on_disk) else { return };
        for listed in listing {
            let listed = listed.expect("the directory can be read");
            let name = listed.file_name().into_string().expect("names are UTF-8");
            let path = TreePath::joined(dir, &name);
            // <llm-prose>
            // A trigger's command can write to the root while we walk.
            // </llm-prose>
            let Ok(metadata) = listed.path().symlink_metadata() else { continue };
            if !metadata.is_dir() && metadata.nlink() > 1 {
                self.linked.insert(path.clone());
            }
            let entry = if metadata.is_dir() {
                self.walk(root, Some(&path));
                Entry::Dir
            } else if metadata.is_symlink() {
                Entry::Symlink
            } else {
                let Ok(contents) = fs::read_to_string(listed.path()) else { continue };
                Entry::File { contents }
            };
            self.tree.insert(path, entry);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Difference {
    pub(super) paths: BTreeSet<TreePath>,
    pub(super) tried: BTreeSet<TreePath>,
    pub(super) came_or_went: BTreeSet<TreePath>,
}
