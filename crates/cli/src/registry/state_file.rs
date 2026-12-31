// SPDX-License-Identifier: MPL-2.0

use crate::{
    bser::{self, Version},
    build::VERSION,
    conversions, filesystem,
    lock::DaemonLock,
    system::OwnFile,
    trigger::TriggerDefinition,
    value::Value,
};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};
use thiserror::Error;
use tracing::{error, info, warn};
use watchy_types::paths::PathBytes;

pub(super) const ENCODING: Version = Version::V2 { capabilities: 0 };
// <llm-prose>
/// Bump this if an older daemon reading and writing the state file as before would lose
/// something, or would run a trigger differently than the user wants.
// </llm-prose>
pub(super) const FORMAT: i64 = 1;
pub(super) const FORMAT_FIELD: &str = "state_version";

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct SavedWatches(pub(super) BTreeMap<PathBuf, Vec<TriggerDefinition>>);

impl SavedWatches {
    fn encode(self) -> Vec<u8> {
        let watched = self.0.into_iter().map(|(path, triggers)| {
            Value::object([
                ("path", Value::path(&path)),
                (
                    "triggers",
                    Value::Array(triggers.into_iter().map(Value::from).collect()),
                ),
            ])
        });
        let state = Value::object([
            (FORMAT_FIELD, Value::Int(FORMAT)),
            ("watched", Value::Array(watched.collect())),
        ]);
        bser::encode(&state, ENCODING)
    }

    fn add(&mut self, state: &Value) -> Result<(), String> {
        let watched = state
            .get("watched")
            .and_then(Value::as_array)
            .ok_or_else(|| "it has no list of watched directories".to_owned())?;
        let mut result = Ok(());
        for entry in watched {
            let Some(path) = entry.get("path").and_then(Value::as_path) else {
                result = Err(format!("this entry has no path: {entry:?}"));
                continue;
            };
            let triggers = match entry.get("triggers") {
                None => &[],
                Some(triggers) => triggers.as_array().unwrap_or_else(|| {
                    result = Err(format!(
                        "the triggers of {} aren't a list: {triggers:?}",
                        path.display()
                    ));
                    &[]
                }),
            };
            let pending = self.0.entry(path.to_path_buf()).or_default();
            for trigger in triggers.iter().cloned().map(TriggerDefinition::new) {
                let name = trigger.name();
                let same_name =
                    pending.iter().find(|other| name.is_some() && other.name() == name);
                match (same_name, &name) {
                    // <llm-prose>
                    // Older daemons could write duplicate trigger names, so we don't
                    // treat this as a damaged file.
                    // </llm-prose>
                    (Some(other), Some(name)) if !other.is_same_as(&trigger) => {
                        trigger.log_dropped(name, &path);
                    }
                    (Some(_), _) => {}
                    (None, _) => pending.push(trigger),
                }
            }
        }
        result
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error(
    "the watches in {} are saved in {found}, from a newer version of watchy. This is watchy \
     {VERSION}, which only knows format {FORMAT}. It hasn't changed the file. Install the newer \
     version again, or move the file away to start without these watches and their triggers",
    path.display()
)]
pub struct NewerState {
    pub path: PathBuf,
    pub found: String,
}

impl NewerState {
    // <llm-prose>
    /// Returns `Ok(())` when the file is missing or damaged, because the daemon starts
    /// then.
    // </llm-prose>
    pub fn check(path: &Path) -> Result<(), Self> {
        fs::read(path).map_or(Ok(()), |bytes| Self::check_contents(path, &bytes))
    }

    fn check_contents(path: &Path, bytes: &[u8]) -> Result<(), Self> {
        let state = bser::read_file(bytes).ok();
        state.and_then(|state| Self::find(path, &state)).map_or(Ok(()), Err)
    }

    fn find(path: &Path, state: &Value) -> Option<Self> {
        let found = match state.get(FORMAT_FIELD) {
            // <llm-prose>
            // A format 1 state file may omit `state_version`.
            // </llm-prose>
            None | Some(Value::Int(1..=FORMAT)) => return None,
            Some(Value::Int(format)) => format!("format {format}"),
            Some(_) => "an unknown format".to_owned(),
        };
        Some(Self { path: path.to_owned(), found })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SavedPaths {
    NoFile,
    Paths(Vec<SavedPath>),
    Newer(NewerState),
}

impl SavedPaths {
    pub fn read(state_file: &Path) -> Result<Self, String> {
        let bytes = match fs::read(state_file) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self::NoFile);
            }
            Err(error) => return Err(error.to_string()),
        };
        let state = bser::read_file(&bytes).map_err(|error| error.to_string())?;
        if let Some(newer) = NewerState::find(state_file, &state) {
            return Ok(Self::Newer(newer));
        }
        let mut watches = SavedWatches::default();
        watches.add(&state)?;
        let SavedWatches(watches) = watches;
        let paths = watches.iter().map(|(path, triggers)| SavedPath {
            path: conversions::path(path),
            has_triggers: !triggers.is_empty(),
        });
        Ok(Self::Paths(paths.collect()))
    }

    pub fn as_slice(&self) -> &[SavedPath] {
        match self {
            Self::Paths(paths) => paths,
            Self::NoFile | Self::Newer(_) => &[],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedPath {
    pub path: PathBytes,
    pub has_triggers: bool,
}

// <llm-prose>
/// A state file that the daemon has read, before restoring its watches.
///
/// The daemon reads the state file only once, before clients can connect, so whoever
/// starts the daemon gets the error if the file is from a newer version.
// </llm-prose>
#[derive(Debug)]
pub struct ReadStateFile {
    file: StateFile,
    read: io::Result<Vec<u8>>,
}

impl ReadStateFile {
    pub fn new(path: PathBuf, lock: StateLock) -> Result<Self, NewerState> {
        let mut file = StateFile::new(path, lock);
        // <llm-prose>
        // Locking before reading prevents another daemon from writing the file after we
        // read it. If locking fails, `write` tries again.
        // </llm-prose>
        let _ = file.hold_lock();
        let read = fs::read(&file.path);
        file.may_have_changed = false;
        if let Ok(bytes) = &read {
            NewerState::check_contents(&file.path, bytes)?;
        }
        Ok(Self { file, read })
    }

    // <llm-prose>
    /// This still does disk I/O, so call it on the blocking pool.
    // </llm-prose>
    pub(super) fn into_watches(self) -> (StateFile, io::Result<SavedWatches>) {
        let Self { mut file, read } = self;
        file.remove_temporary_files();
        let mut watches = SavedWatches::default();
        let bytes = match read {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return (file, Ok(watches));
            }
            Err(error) => {
                error!("the watches in {} can't be read: {error}", file.path.display());
                file.contents = SavedContents::Unread;
                let error = io::Error::new(
                    error.kind(),
                    format!(
                        "the watches that are already in it can't be read, and must not be \
                         lost: {error}"
                    ),
                );
                return (file, Err(error));
            }
        };
        let state = bser::read_file(&bytes).map_err(|error| error.to_string());
        file.last_seen = Some(bytes);
        if let Err(problem) = state.and_then(|state| watches.add(&state)) {
            error!("some watches in {} can't be loaded: {problem}", file.path.display());
            file.contents = SavedContents::Damaged;
        }
        (file, Ok(watches))
    }
}

#[derive(Debug)]
pub struct StateFile {
    path: PathBuf,
    lock: StateLock,
    contents: SavedContents,
    last_seen: Option<Vec<u8>>,
    may_have_changed: bool,
}

impl StateFile {
    pub(super) fn new(path: PathBuf, lock: StateLock) -> Self {
        let contents = SavedContents::Known;
        Self { path, lock, contents, last_seen: None, may_have_changed: false }
    }

    pub fn lock_path(path: &Path) -> PathBuf {
        path.with_added_extension("lock")
    }

    pub fn damaged_copy(path: &Path) -> PathBuf {
        path.with_added_extension("bad")
    }

    // <llm-prose>
    /// Temporary files contain trigger commands, and nothing else removes them. Without
    /// the lock, a temporary file could belong to another daemon currently writing it.
    // </llm-prose>
    fn remove_temporary_files(&mut self) {
        if self.hold_lock().is_err() {
            return;
        }
        for path in [&self.path, &Self::damaged_copy(&self.path)] {
            if let Err(error) = filesystem::remove_temporary_files(path) {
                warn!(
                    "temporary files for {} can't be removed: {error}",
                    self.path.display()
                );
            }
        }
    }

    // <llm-prose>
    /// A damaged file is copied to `.bad` instead of moved, because a crash right after
    /// moving it would lose the watches that could still be read.
    // </llm-prose>
    pub(super) fn write(&mut self, watches: SavedWatches) -> Written {
        if let Err(error) = self.hold_lock().and_then(|()| self.check_unchanged()) {
            return Written::Failed(error);
        }
        match self.contents {
            SavedContents::Known => {}
            SavedContents::Unread | SavedContents::Replaced => {
                return Written::NotAllowed;
            }
            SavedContents::Damaged => {
                if let Err(error) = self.copy_damaged_file() {
                    return Written::Failed(error);
                }
            }
        }
        let encoded = watches.encode();
        let written = filesystem::replace_file(&self.path, &encoded);
        // <llm-prose>
        // If `replace_file` fails, the file can hold our new contents, the old ones, or
        // another daemon's contents, which we must not treat as ours.
        // </llm-prose>
        let is_replaced = written.is_ok()
            || fs::read(&self.path).is_ok_and(|contents| contents == encoded);
        if is_replaced {
            self.last_seen = Some(encoded);
        }
        written.map_or_else(Written::Failed, |()| Written::Yes)
    }

    // <llm-prose>
    /// Makes the next `write` fail if the file differs from how this daemon left it (a
    /// missing file is allowed).
    // </llm-prose>
    pub(super) fn expect_changes(&mut self) {
        self.may_have_changed = true;
    }

    fn check_unchanged(&mut self) -> io::Result<()> {
        if !self.may_have_changed {
            return Ok(());
        }
        let is_ours = match fs::read(&self.path) {
            Ok(found) => self.last_seen.as_ref() == Some(&found),
            Err(error) if error.kind() == io::ErrorKind::NotFound => true,
            Err(error) => return Err(error),
        };
        self.may_have_changed = false;
        if is_ours || self.contents == SavedContents::Unread {
            return Ok(());
        }
        self.contents = SavedContents::Replaced;
        Err(io::Error::other("another program has changed the file"))
    }

    fn copy_damaged_file(&mut self) -> io::Result<()> {
        let copy = Self::damaged_copy(&self.path);
        let copied = match fs::read(&self.path) {
            Ok(contents) => filesystem::replace_file(&copy, &contents),
            Err(error) => Err(error),
        };
        match copied {
            Ok(()) => info!("{} has a copy of the damaged file", copy.display()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(io::Error::new(
                    error.kind(),
                    format!(
                        "it is damaged, and can't be copied to {}: {error}",
                        copy.display()
                    ),
                ));
            }
        }
        // <llm-prose>
        // The upcoming `replace_file` can fail in `sync_dir` after placing the new file,
        // so the next retry must not overwrite the `.bad` copy with it.
        // </llm-prose>
        self.contents = SavedContents::Known;
        Ok(())
    }

    fn hold_lock(&mut self) -> io::Result<()> {
        let find_loss = |file: &OwnFile| {
            file.find_loss().map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!(
                        "can't tell whether another daemon is using the file: {error}"
                    ),
                )
            })
        };
        match &self.lock {
            StateLock::OfDaemon(file) => {
                return match find_loss(file)? {
                    None => Ok(()),
                    Some(lost) => Err(io::Error::other(format!(
                        "{lost}, so another daemon can be using the file"
                    ))),
                };
            }
            StateLock::Own(lock) if find_loss(lock.own_file())?.is_none() => {
                return Ok(());
            }
            StateLock::Own(_) | StateLock::Missing => {}
        }
        self.lock = StateLock::Missing;
        let lock = DaemonLock::acquire(&Self::lock_path(&self.path));
        self.lock = StateLock::Own(lock.map_err(io::Error::other)?);
        self.may_have_changed = true;
        Ok(())
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn problem(&self, failure: &io::Error) -> SaveProblem {
        let advice = match self.contents {
            SavedContents::Known | SavedContents::Damaged => {
                "The daemon keeps trying to save them"
            }
            SavedContents::Unread => "Restart the daemon once the file can be read again",
            SavedContents::Replaced => {
                "Restart the daemon to use the watches that are in the file"
            }
        };
        let what = format!(
            "The watches and triggers can't be saved to {}: {failure}",
            self.path.display()
        );
        SaveProblem { what, advice }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SaveProblem {
    what: String,
    advice: &'static str,
}

impl SaveProblem {
    pub(super) fn warning(&self) -> String {
        let Self { what, advice } = self;
        format!(
            "{what}. They work, but if the daemon restarts, the latest changes to them are lost. \
             {advice}"
        )
    }

    pub(super) fn warning_at_exit(&self) -> String {
        format!(
            "{}. The daemon stops anyway. If its last try to save them fails too, the latest \
             changes to them are lost",
            self.what
        )
    }
}

#[derive(Debug)]
pub enum StateLock {
    OfDaemon(OwnFile),
    Own(DaemonLock),
    Missing,
}

#[derive(Debug)]
pub(super) enum Written {
    Yes,
    NotAllowed,
    Failed(io::Error),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SavedContents {
    Known,
    // <llm-prose>
    /// The daemon never overwrites an unread file, because that would lose the watches in
    /// it.
    // </llm-prose>
    Unread,
    Damaged,
    Replaced,
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::value::{
        object,
        testing::{Strings, untabled, values},
    };
    use hegel::{TestCase, generators as gs};
    use rustix::process::geteuid;
    use std::{
        ffi::OsString,
        fs::Permissions,
        os::unix::{
            ffi::OsStringExt,
            fs::{MetadataExt, PermissionsExt},
        },
    };

    #[hegel::composite]
    fn saved_watches(tc: &TestCase) -> SavedWatches {
        let mut watches = BTreeMap::new();
        for _ in 0..tc.draw(gs::integers::<usize>().max_value(3)) {
            let mut path = b"/no such directory/".to_vec();
            path.extend(tc.draw(gs::vecs(gs::integers::<u8>()).max_size(8)));
            let count = tc.draw(gs::integers::<usize>().max_value(3));
            let triggers = (0..count).map(|number| {
                let extra = untabled(tc.draw(values()), Strings::BytesAndText);
                let name = Value::text(number.to_string());
                TriggerDefinition::new(Value::object([("name", name), ("extra", extra)]))
            });
            watches.insert(PathBuf::from(OsString::from_vec(path)), triggers.collect());
        }
        SavedWatches(watches)
    }

    fn read(path: &Path) -> (StateFile, SavedWatches) {
        let read = ReadStateFile::new(path.to_owned(), StateLock::Missing);
        let (file, watches) = read.expect("the format is known").into_watches();
        (file, watches.expect("the file can be read, or isn't there"))
    }

    #[hegel::test(test_cases = 500)]
    fn saved_watches_round_trip(tc: TestCase) {
        let watches = tc.draw(saved_watches());
        let dir = tempfile::tempdir().expect("directory created");
        let mut file = StateFile::new(dir.path().join("state"), StateLock::Missing);
        let written = file.write(watches.clone());
        assert!(matches!(written, Written::Yes), "{written:?}");
        let (file, read) = read(&dir.path().join("state"));
        assert_eq!(read, watches);
        assert_eq!(file.contents, SavedContents::Known);
    }

    fn golden_watches() -> SavedWatches {
        let trigger = Value::object([
            ("name", Value::text("build")),
            ("command", Value::Array(vec![Value::text("make"), Value::text("\u{e4}")])),
            ("expression", Value::Array(vec![Value::text("suffix"), Value::text("c")])),
        ]);
        SavedWatches(BTreeMap::from([
            (PathBuf::from("/home/user/src"), vec![TriggerDefinition::new(trigger)]),
            (OsString::from_vec(b"/home/user/\xff".to_vec()).into(), Vec::new()),
        ]))
    }

    // <llm-prose>
    // Each entry is a hex state file for one format, starting at format 1. Never change a
    // released format's entry. Add a new entry for a new format, and the daemon must
    // still read the old ones.
    // </llm-prose>
    const FORMATS: [&str; FORMAT as usize] = ["\
        00020000000004ba0001030202030d73746174655f76657273696f6e0301020307776174636865\
        640003020103020203047061746802030e2f686f6d652f757365722f7372630203087472696767\
        657273000301010303020307636f6d6d616e640003020d03046d616b650d0302c3a402030a6578\
        7072657373696f6e0003020d03067375666669780d0301630203046e616d650d03056275696c64\
        0103020203047061746802030c2f686f6d652f757365722fff0203087472696767657273000300"];

    #[test]
    fn the_newest_format_is_the_one_that_is_written() {
        let hex = golden_watches().encode();
        let hex = hex.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        assert_eq!(FORMATS.last(), Some(&&*hex));
    }

    #[test]
    fn every_format_can_be_read() {
        for format in FORMATS {
            let bytes = format.as_bytes().chunks(2).map(|digits| {
                let digits = str::from_utf8(digits).expect("it is ASCII");
                u8::from_str_radix(digits, 16).expect("it is hex")
            });
            let dir = tempfile::tempdir().expect("directory created");
            let path = dir.path().join("state");
            fs::write(&path, bytes.collect::<Vec<_>>()).expect("file written");
            assert_eq!(NewerState::check(&path), Ok(()));
            let (file, read) = read(&path);
            assert_eq!(read, golden_watches());
            assert_eq!(file.contents, SavedContents::Known);
        }
    }

    #[test]
    fn a_file_in_a_newer_format_is_left_alone() {
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().join("state");
        let temporary = dir.path().join(".state.watchy-new-0123456789abcDEF");
        fs::write(&temporary, "").expect("file written");
        let next = format!("format {}", FORMAT + 1);
        let newer =
            |found: &str| Err(NewerState { path: path.clone(), found: found.to_owned() });
        for (format, expected) in [
            (None, Ok(())),
            (Some(Value::Int(1)), Ok(())),
            (Some(Value::Int(FORMAT)), Ok(())),
            (Some(Value::Int(FORMAT + 1)), newer(&next)),
            (Some(Value::Int(0)), newer("format 0")),
            (Some(Value::text("2b")), newer("an unknown format")),
        ] {
            let mut state = object([("watched", Value::Array(Vec::new()))]);
            state.extend(format.map(|format| (FORMAT_FIELD.to_owned(), format)));
            let contents = bser::encode(&Value::Object(state), ENCODING);
            fs::write(&path, &contents).expect("file written");
            assert_eq!(NewerState::check(&path), expected);
            if expected.is_ok() {
                continue;
            }
            let read = ReadStateFile::new(path.clone(), StateLock::Missing);
            assert_eq!(read.map(drop), expected);
            assert_eq!(fs::read(&path).expect("file read"), contents);
            assert!(temporary.exists(), "it can belong to a newer daemon");
        }
        fs::write(&path, "damaged").expect("file written");
        assert_eq!(
            NewerState::check(&path),
            Ok(()),
            "the daemon starts and keeps a copy"
        );
        fs::remove_file(&path).expect("file removed");
        assert_eq!(NewerState::check(&path), Ok(()));
    }

    #[test]
    fn only_one_daemon_writes_a_state_file() {
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().join("state");
        let mut files =
            [(); 2].map(|()| StateFile::new(path.clone(), StateLock::Missing));
        let mut write = |index: usize| files[index].write(SavedWatches::default());
        assert!(matches!(write(0), Written::Yes));
        fs::write(&path, "of the first").expect("file written");
        let refused = write(1);
        assert!(matches!(refused, Written::Failed(_)), "{refused:?}");
        assert_eq!(fs::read(&path).expect("file read"), b"of the first");

        fs::remove_file(StateFile::lock_path(&path)).expect("lock deleted");
        let refused = write(1);
        assert!(
            matches!(refused, Written::Failed(_)),
            "it has the lock now: {refused:?}"
        );
        assert!(matches!(write(1), Written::NotAllowed), "it stays like that");
        let refused = write(0);
        assert!(matches!(refused, Written::Failed(_)), "{refused:?}");
        assert_eq!(fs::read(&path).expect("file read"), b"of the first");
    }

    #[test]
    fn after_a_lost_lock_only_an_unchanged_file_is_written() {
        for (change, expected) in [
            (None, golden_watches().encode()),
            (Some(b"of another daemon".to_vec()), b"of another daemon".to_vec()),
        ] {
            let dir = tempfile::tempdir().expect("directory created");
            let path = dir.path().join("state");
            let (mut file, _) = read(&path);
            let written = file.write(SavedWatches::default());
            assert!(matches!(written, Written::Yes), "{written:?}");
            fs::remove_file(StateFile::lock_path(&path)).expect("lock deleted");
            let is_changed = change.is_some();
            if let Some(contents) = change {
                fs::write(&path, contents).expect("file written");
            }
            let written = file.write(golden_watches());
            match written {
                Written::Yes => assert!(!is_changed),
                Written::Failed(error) => {
                    assert!(is_changed, "{error}");
                    let warning = file.problem(&error).warning();
                    assert!(warning.contains("another program has changed"), "{warning}");
                    assert!(warning.contains("Restart the daemon to use"), "{warning}");
                }
                Written::NotAllowed => panic!("the first refusal has a reason"),
            }
            assert_eq!(fs::read(&path).expect("file read"), expected);
        }
    }

    #[test]
    fn a_failed_write_doesnt_make_another_daemons_file_ours() {
        if geteuid().is_root() {
            println!("skipped: the superuser can write to every directory");
            return;
        }
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().join("state");
        let mut file = StateFile::new(path.clone(), StateLock::Missing);
        assert!(matches!(file.write(SavedWatches::default()), Written::Yes));
        fs::write(&path, "of another daemon").expect("file written");
        let set_mode = |mode| {
            let permissions = Permissions::from_mode(mode);
            fs::set_permissions(dir.path(), permissions).expect("mode set");
        };
        set_mode(0o500);
        let failed = file.write(golden_watches());
        assert!(matches!(failed, Written::Failed(_)), "{failed:?}");
        set_mode(0o700);
        fs::remove_file(StateFile::lock_path(&path)).expect("lock deleted");
        let refused = file.write(golden_watches());
        assert!(matches!(refused, Written::Failed(_)), "{refused:?}");
        assert_eq!(fs::read(&path).expect("file read"), b"of another daemon");
    }

    #[test]
    fn a_damaged_file_stays_until_it_is_replaced() {
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().join("state");
        fs::write(&path, "damaged").expect("file written");
        let inode = |path: &Path| fs::metadata(path).expect("file exists").ino();
        let before = inode(&path);
        let (mut file, watches) = read(&path);
        assert_eq!(watches, SavedWatches::default());
        let written = file.write(SavedWatches::default());
        assert!(matches!(written, Written::Yes), "{written:?}");
        let copy = path.with_added_extension("bad");
        assert_eq!(fs::read(&copy).expect("there is a copy"), b"damaged");
        assert_ne!(inode(&copy), before, "it is a copy, and not the file itself");
    }

    #[test]
    fn nothing_is_written_if_the_lock_cant_be_looked_at() {
        if geteuid().is_root() {
            println!("skipped: the superuser can read every directory");
            return;
        }
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().join("state");
        let locks = dir.path().join("locks");
        fs::create_dir(&locks).expect("directory created");
        let lock = |name: &str| {
            DaemonLock::acquire(&locks.join(name)).expect("nobody has the lock")
        };
        let daemon_lock = lock("daemon");
        let state_locks = [
            StateLock::OfDaemon(daemon_lock.own_file().clone()),
            StateLock::Own(lock("own")),
        ];
        for state_lock in state_locks {
            fs::write(&path, "of another daemon").expect("file written");
            let mut file = StateFile::new(path.clone(), state_lock);
            let set_mode = |mode| {
                let permissions = Permissions::from_mode(mode);
                fs::set_permissions(&locks, permissions).expect("mode set");
            };
            set_mode(0);
            let refused = file.write(SavedWatches::default());
            assert!(matches!(refused, Written::Failed(_)), "{refused:?}");
            assert_eq!(fs::read(&path).expect("file read"), b"of another daemon");
            set_mode(0o700);
            let written = file.write(SavedWatches::default());
            assert!(matches!(written, Written::Yes), "{written:?}");
        }
    }

    #[test]
    fn the_copy_of_a_damaged_file_isnt_replaced_by_a_good_one() {
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().join("state");
        fs::write(&path, "damaged").expect("file written");
        let (mut file, _) = read(&path);
        file.copy_damaged_file().expect("the file can be copied");
        fs::write(&path, SavedWatches::default().encode()).expect("file written");
        let written = file.write(SavedWatches::default());
        assert!(matches!(written, Written::Yes), "{written:?}");
        let copy = fs::read(path.with_added_extension("bad")).expect("there is a copy");
        assert_eq!(copy, b"damaged");
    }

    #[test]
    fn temporary_files_of_a_daemon_that_was_killed_are_removed() {
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().join("state");
        for name in ["", ".bad"] {
            let name = format!(".state{name}.watchy-new-0123456789abcDEF");
            fs::write(dir.path().join(name), "").expect("file written");
        }
        assert_eq!(read(&path).1, SavedWatches::default());
        let left = fs::read_dir(dir.path()).expect("directory read");
        let left: Vec<_> =
            left.map(|entry| entry.expect("entry read").file_name()).collect();
        assert_eq!(left, ["state.lock"]);
    }
}
