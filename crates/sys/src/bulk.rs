// SPDX-License-Identifier: MPL-2.0

use crate::convert::{self, errno, io_errno};
use libc::{
    ATTR_BIT_MAP_COUNT, ATTR_CMN_ACCESSMASK, ATTR_CMN_CHGTIME, ATTR_CMN_DEVID,
    ATTR_CMN_FILEID, ATTR_CMN_GRPID, ATTR_CMN_MODTIME, ATTR_CMN_NAME, ATTR_CMN_OBJTYPE,
    ATTR_CMN_OWNERID, ATTR_CMN_RETURNED_ATTRS, ATTR_FILE_DATALENGTH, ATTR_FILE_LINKCOUNT,
    attrgroup_t, attrlist,
};
use rustix::{
    fd::{AsRawFd, OwnedFd},
    fs::{Dir, Mode, OFlags, SeekFrom, openat, seek},
    io::Errno as RawErrno,
};
use std::{io, sync::Arc};
use watchgoose_core::{
    dirs::{Entry, Found},
    errno::Errno,
    path::Name,
    stat::{DeviceId, FileId, FileKind, Gid, Ino, Permissions, Stat, Timestamp, Uid},
};

const ATTR_CMN_ERROR: attrgroup_t = 0x2000_0000;
const COMMON: attrgroup_t = ATTR_CMN_DEVID
    | ATTR_CMN_OBJTYPE
    | ATTR_CMN_MODTIME
    | ATTR_CMN_CHGTIME
    | ATTR_CMN_OWNERID
    | ATTR_CMN_GRPID
    | ATTR_CMN_ACCESSMASK
    | ATTR_CMN_FILEID;
const FILE: attrgroup_t = ATTR_FILE_LINKCOUNT | ATTR_FILE_DATALENGTH;
const VREG: u32 = 1;
const BUFFER: usize = 128 * 1024;

#[derive(Debug)]
pub struct BulkReader {
    // <llm-prose>
    /// We share this file descriptor instead of duplicating it, so bulk listing still
    /// works when the process has none left.
    // </llm-prose>
    dir: Arc<OwnedFd>,
    state: State,
}

impl BulkReader {
    pub(crate) fn new(dir: Arc<OwnedFd>) -> Result<Self, Errno> {
        // <llm-prose>
        // An earlier listing may have advanced this shared descriptor's offset.
        // </llm-prose>
        seek(&dir, SeekFrom::Start(0)).map_err(errno)?;
        Ok(Self { dir, state: State::Started })
    }

    pub(crate) fn next_batch(&mut self) -> Result<Option<Vec<Entry>>, Errno> {
        match &mut self.state {
            State::Started => {
                let mut buffer = vec![0; BUFFER];
                if let Ok(entries) = read_batch(&self.dir, &mut buffer) {
                    self.state = State::Bulk(buffer);
                    return Ok(entries);
                }
                // <llm-prose>
                // The man page says mixing `getattrlistbulk` and `readdir` on one
                // descriptor is undefined, so we reopen the directory. If that fails,
                // duplicating the descriptor is still safe because without search
                // permission `getattrlistbulk` failed before reading anything.
                // </llm-prose>
                let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
                let mut reader = match openat(&self.dir, c".", flags, Mode::empty()) {
                    Ok(dir) => Dir::new(dir).map_err(errno)?,
                    Err(_) => convert::read_from_start(&self.dir)?,
                };
                let entries = convert::next_names(&mut reader);
                self.state = State::NamesOnly(reader);
                entries
            }
            State::Bulk(buffer) => read_batch(&self.dir, buffer),
            State::NamesOnly(reader) => convert::next_names(reader),
        }
    }
}

#[derive(Debug)]
enum State {
    Started,
    Bulk(Vec<u8>),
    NamesOnly(Dir),
}

fn read_batch(dir: &OwnedFd, buffer: &mut [u8]) -> Result<Option<Vec<Entry>>, Errno> {
    let mut wanted = attrlist {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: ATTR_CMN_RETURNED_ATTRS | ATTR_CMN_ERROR | ATTR_CMN_NAME | COMMON,
        volattr: 0,
        dirattr: 0,
        fileattr: FILE,
        forkattr: 0,
    };
    let count = loop {
        // <llm-prose>
        // SAFETY: `dir` remains borrowed for the whole call, so its descriptor stays
        // open. `wanted` points to a valid `attrlist`, and `buffer` is valid for writes
        // of `buffer.len()` bytes.
        // </llm-prose>
        let count = unsafe {
            libc::getattrlistbulk(
                dir.as_raw_fd(),
                (&raw mut wanted).cast(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                0,
            )
        };
        match usize::try_from(count) {
            Ok(count) => break count,
            Err(_) => match io_errno(io::Error::last_os_error()) {
                error if error == errno(RawErrno::INTR) => {}
                error => return Err(error),
            },
        }
    };
    if count == 0 {
        return Ok(None);
    }
    let mut rest = &*buffer;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let malformed = errno(RawErrno::IO);
        let length = Fields(rest).u32().ok_or(malformed)?;
        let (entry, after) = usize::try_from(length)
            .ok()
            .and_then(|length| rest.split_at_checked(length))
            .ok_or(malformed)?;
        entries.push(parse(entry).ok_or(malformed)?);
        rest = after;
    }
    Ok(Some(entries))
}

// <llm-prose>
/// `getattrlistbulk` packs attributes in the order read below. Each attribute is aligned
/// to four bytes, and attributes that weren't returned take no space.
// </llm-prose>
fn parse(entry: &[u8]) -> Option<Entry> {
    let mut fields = Fields(entry);
    let _length = fields.u32()?;
    let common = fields.u32()?;
    let _volume = fields.u32()?;
    let _directory = fields.u32()?;
    let file = fields.u32()?;
    let _fork = fields.u32()?;
    let failed = common & ATTR_CMN_ERROR != 0 && fields.u32()? != 0;
    if common & ATTR_CMN_NAME == 0 {
        return None;
    }
    // <llm-prose>
    // Names use `attrreference_t`: the offset is measured from the start of this field,
    // and the length includes the NUL terminator.
    // </llm-prose>
    let from_reference = fields.0;
    let offset = usize::try_from(fields.u32()?).ok()?;
    let length = usize::try_from(fields.u32()?).ok()?;
    let name = from_reference.get(offset..)?.get(..length)?.split_last()?.1;
    let name = Name::new(name).ok()?;
    let is_complete = common & COMMON == COMMON && file & FILE == FILE;
    if failed || !is_complete {
        return Some(Entry { name, found: None });
    }
    let dev = fields.u32()?.cast_signed();
    let kind = fields.u32()?;
    let mtime = fields.timestamp()?;
    let ctime = fields.timestamp()?;
    let uid = Uid(fields.u32()?);
    let gid = Gid(fields.u32()?);
    let permissions = Permissions::new(fields.u32()?);
    let ino = Ino(fields.u64()?);
    let nlink = u64::from(fields.u32()?);
    let size = fields.u64()?;
    // <llm-prose>
    // `Entry::found` must match `stat_in`, and we trust `getattrlistbulk` to match it
    // only for regular files. For example, on a mount point it can return the metadata of
    // the directory underneath the mount.
    // </llm-prose>
    let found = (kind == VREG).then(|| {
        let id = FileId::from_unix(DeviceId(dev as u64), ino);
        let kind = FileKind::File;
        let stat = Stat {
            kind,
            id,
            size,
            permissions,
            uid,
            gid,
            nlink,
            mtime,
            ctime,
            birth: None,
        };
        Found { stat, mount: None }
    });
    Some(Entry { name, found })
}

#[derive(Clone, Copy, Debug)]
struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    fn u32(&mut self) -> Option<u32> {
        let (bytes, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(u32::from_ne_bytes(*bytes))
    }

    fn u64(&mut self) -> Option<u64> {
        let (bytes, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(u64::from_ne_bytes(*bytes))
    }

    fn timestamp(&mut self) -> Option<Timestamp> {
        let secs = self.u64()?.cast_signed();
        let nanos = self.u64()?.cast_signed();
        Some(Timestamp::from_raw(secs, nanos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macos::MacDirs;
    use rustix::process::{Resource, Rlimit, geteuid, getrlimit, setrlimit};
    use std::{
        collections::BTreeMap,
        env,
        fs::{self, Permissions as FsPermissions},
        os::unix::fs::{PermissionsExt, symlink},
        path::{Path, PathBuf},
    };
    use watchgoose_core::dirs::DirSys;

    #[derive(Debug, Default)]
    struct Compared {
        with_metadata: usize,
        names_only: usize,
    }

    // <llm-prose>
    // In system directories, another process may modify a file after we list it, so
    // `compare` skips files whose ctime differs.
    // </llm-prose>
    fn compare(dir: &Path, compared: &mut Compared) {
        let mut dirs = MacDirs::for_test(dir.to_owned());
        let Ok(root) = dirs.open_root() else { return };
        let mut reader = dirs.start_reading(&root).expect("the directory is readable");
        while let Some(batch) = dirs.read_dir(&mut reader).expect("the batch is read") {
            for Entry { name, found } in batch {
                let Some(found) = found else {
                    compared.names_only += 1;
                    continue;
                };
                compared.with_metadata += 1;
                match dirs.stat_in(&root, &name) {
                    Ok(single) if single.stat.ctime == found.stat.ctime => {
                        assert_eq!(found, single, "{}: {name:?}", dir.display());
                    }
                    Ok(_) | Err(_) => {}
                }
            }
        }
    }

    #[test]
    fn a_batch_has_the_same_metadata_as_single_lookups() {
        let base = tempfile::tempdir().expect("test directory created");
        // <llm-prose>
        // These 3,000 long names force the listing to take more than one call.
        // </llm-prose>
        for index in 0..3_000 {
            let path = base.path().join(format!("a file with a longer name {index}"));
            fs::write(path, "x".repeat(index % 7)).expect("file written");
        }
        let first = base.path().join("a file with a longer name 1");
        fs::hard_link(&first, base.path().join("link")).expect("link created");
        fs::set_permissions(&first, FsPermissions::from_mode(0o4751))
            .expect("mode changed");
        symlink("link", base.path().join("symlink")).expect("symlink created");
        fs::create_dir(base.path().join("directory")).expect("directory created");
        let mut compared = Compared::default();
        compare(base.path(), &mut compared);
        assert_eq!((compared.with_metadata, compared.names_only), (3_001, 2));
    }

    #[test]
    fn a_directory_that_cannot_be_searched_still_has_names() {
        if geteuid().is_root() {
            println!("skipped: the superuser can search every directory");
            return;
        }
        let base = tempfile::tempdir().expect("test directory created");
        fs::write(base.path().join("file"), "").expect("file written");
        fs::set_permissions(base.path(), FsPermissions::from_mode(0o444))
            .expect("mode changed");
        let mut dirs = MacDirs::for_test(base.path().to_owned());
        let root = dirs.open_root().expect("the directory is readable");
        let mut reader = dirs.start_reading(&root).expect("the directory is readable");
        let mut names = BTreeMap::new();
        while let Some(batch) = dirs.read_dir(&mut reader).expect("the batch is read") {
            names.extend(batch.into_iter().map(|entry| (entry.name, entry.found)));
        }
        fs::set_permissions(base.path(), FsPermissions::from_mode(0o755))
            .expect("mode changed");
        let file = Name::new(b"file").expect("name is valid");
        assert_eq!(names, BTreeMap::from([(file, None)]));
    }

    #[test]
    fn an_open_directory_can_be_read_without_another_descriptor() {
        let base = tempfile::tempdir().expect("test directory created");
        fs::write(base.path().join("file"), "").expect("file written");
        let mut dirs = MacDirs::for_test(base.path().to_owned());
        let root = dirs.open_root().expect("the directory is readable");
        let before = getrlimit(Resource::Nofile);
        setrlimit(Resource::Nofile, Rlimit { current: Some(0), ..before })
            .expect("limit lowered");
        dirs.open_root().expect_err("there are no descriptors left");
        for _ in 0..2 {
            let mut reader = dirs.start_reading(&root).expect("the directory is open");
            let batch = dirs.read_dir(&mut reader).expect("the batch is read");
            assert_eq!(batch.map(|entries| entries.len()), Some(1));
        }
        setrlimit(Resource::Nofile, before).expect("limit restored");
    }

    struct Tree {
        dir: PathBuf,
        levels_below: usize,
    }

    #[test]
    fn system_directories_have_the_same_metadata() {
        let trees = env::var("WATCHGOOSE_COMPARE_TREES")
            .unwrap_or_else(|_| "/bin:/usr/bin:/usr/lib:/System/Library".to_owned());
        let mut compared = Compared::default();
        let levels_below =
            if env::var_os("WATCHGOOSE_COMPARE_TREES").is_some() { 64 } else { 0 };
        let mut waiting: Vec<Tree> =
            env::split_paths(&trees).map(|dir| Tree { dir, levels_below }).collect();
        while let Some(Tree { dir, levels_below }) = waiting.pop() {
            compare(&dir, &mut compared);
            if levels_below == 0 {
                continue;
            }
            for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    let levels_below = levels_below - 1;
                    waiting.push(Tree { dir: entry.path(), levels_below });
                }
            }
        }
        println!("{compared:?}");
        assert!(compared.with_metadata > 100, "{compared:?}");
    }
}
