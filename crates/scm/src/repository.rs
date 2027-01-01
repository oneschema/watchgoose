// SPDX-License-Identifier: MPL-2.0

use crate::{
    blocking::blocking,
    command::{Git, jj, records},
    dot_git::is_git,
    error::ScmError,
    id::{CommitId, ObjectId, Revision},
    tree::{self, Entry},
};
use gander::{Clock, LocalRoot, RelPath};
use std::{
    collections::{BTreeSet, HashSet},
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};
#[cfg(unix)]
use std::{ffi::OsString, os::unix::ffi::OsStringExt};
use watchgoose_sys::read_regular_file;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Git,
    GitAndJj,
    // <llm-prose>
    /// We resolve revisions through jj because its Git store can have old bookmark
    /// positions, and its `HEAD` isn't the working-copy commit.
    // </llm-prose>
    Jj,
}

#[derive(Clone, Debug)]
pub struct Repository {
    // <llm-prose>
    /// Only the watch in this clock is used, not its tick.
    // </llm-prose>
    pub(crate) watch: Clock,
    prefix: RelPath,
    git: Git,
    kind: Kind,
}

impl Repository {
    pub async fn find(root: &LocalRoot) -> Result<Option<Self>, ScmError> {
        let watch = root.view()?.clock();
        let start = root.path().to_owned();
        let found = blocking(move || look_above(&start)).await??;
        let Some((top, kind)) = found else { return Ok(None) };
        let prefix = root.path().strip_prefix(&top).expect("the root is below the top");
        let names: Vec<_> = prefix.iter().map(OsStr::as_encoded_bytes).collect();
        let prefix = RelPath::new(&names.join(&b'/'));
        let prefix = prefix.expect("a watched root's path has only ordinary names");
        let git = match kind {
            Kind::Git | Kind::GitAndJj => Git::in_working_copy(top),
            Kind::Jj => {
                let store = PathBuf::from(jj(&top, ["git", "root"]).await?.line()?);
                Git::with_store(top, store)
            }
        };
        Ok(Some(Self { watch, prefix, git, kind }))
    }

    pub async fn merge_base(&self, with: &Revision) -> Result<CommitId, ScmError> {
        let with_id = self.resolve(with).await?.to_string();
        let head = self.head().await?;
        let found = self.git.run(["merge-base", &with_id, &head], None).await?;
        if found.code == Some(1) {
            return Err(ScmError::NoMergeBase(with.clone()));
        }
        found.commit_id()
    }

    // <llm-prose>
    /// In a jj repository, names mean what they mean in jj. Git is only asked about names
    /// that jj doesn't know, such as `HEAD` or `origin/main`.
    // </llm-prose>
    async fn resolve(&self, name: &Revision) -> Result<CommitId, ScmError> {
        match self.kind {
            Kind::Git => self.resolve_with_git(name).await,
            Kind::GitAndJj => match self.resolve_with_jj(name).await {
                Err(ScmError::UnknownRevision(name)) => {
                    self.resolve_with_git(&name).await
                }
                result => result,
            },
            Kind::Jj => self.resolve_with_jj(name).await,
        }
    }

    async fn resolve_with_git(&self, name: &Revision) -> Result<CommitId, ScmError> {
        let name_text = name.as_str();
        let args = ["rev-parse", "--verify", "--quiet", "--end-of-options", name_text];
        let found = self.git.run(args, None).await?;
        // <llm-prose>
        // Git also exits with 1 when it finds a branch it can't read, printing the error
        // on stderr.
        // </llm-prose>
        if found.code == Some(1) && found.stderr.is_empty() {
            return Err(ScmError::UnknownRevision(name.clone()));
        }
        found.commit_id()
    }

    async fn resolve_with_jj(&self, name: &Revision) -> Result<CommitId, ScmError> {
        Ok(JjCommit::find(self.git.dir(), name).await?.id)
    }

    async fn head(&self) -> Result<String, ScmError> {
        match self.kind {
            Kind::Git => Ok("HEAD".to_owned()),
            Kind::GitAndJj | Kind::Jj => {
                Ok(self.resolve_with_jj(&Revision::working_copy()).await?.to_string())
            }
        }
    }

    pub(crate) async fn tree(
        &self,
        commit: &CommitId,
    ) -> Result<Vec<(RelPath, Entry)>, ScmError> {
        let mut entries = list_tree(&self.git, commit).await?;
        // <llm-prose>
        // In Git, jj stores a conflicted commit with a directory per side, such as
        // `.jjconflict-side-0/`. An ordinary directory can have that name too, so we
        // confirm with jj.
        // </llm-prose>
        if self.kind != Kind::Git
            && entries.iter().any(|(path, _)| is_conflict(path))
            && JjCommit::find(self.git.dir(), &(*commit).into()).await?.has_conflicts
        {
            return Err(ScmError::Conflicted(*commit));
        }
        let prefix = self.prefix.clone();
        let kind = self.kind;
        let below = blocking(move || {
            // <llm-prose>
            // jj doesn't check out submodules, so they shouldn't appear as missing.
            // </llm-prose>
            entries.retain(|(_, entry)| kind != Kind::Jj || !entry.is_submodule());
            let below = entries
                .into_iter()
                .filter_map(|(path, entry)| Some((path.strip_prefix(&prefix)?, entry)));
            below.filter(|(path, _)| !path.is_root()).collect()
        });
        below.await
    }

    pub(crate) async fn ignored(
        &self,
        paths: Vec<RelPath>,
        warnings: &mut Vec<String>,
    ) -> Result<BTreeSet<RelPath>, ScmError> {
        list_ignored(&self.git, &self.prefix, paths, warnings).await
    }
}

// <llm-prose>
/// Without `--no-index`, `git check-ignore` takes seconds for 10,000 paths when many
/// files are tracked, so we pass it and filter out tracked files ourselves.
///
/// A path with tracked files below it counts as tracked even if it's now a file.
// </llm-prose>
pub(crate) async fn list_ignored(
    git: &Git,
    prefix: &RelPath,
    paths: Vec<RelPath>,
    warnings: &mut Vec<String>,
) -> Result<BTreeSet<RelPath>, ScmError> {
    let above = prefix.clone();
    let input = blocking(move || {
        let mut input = Vec::new();
        for path in &paths {
            // <llm-prose>
            // Prefixing `./` stops `check-ignore` from interpreting names like `:(top)`
            // as pathspec magic.
            // </llm-prose>
            input.extend_from_slice(b"./");
            input.extend_from_slice(above.join_path(path).as_bytes());
            input.push(0);
        }
        input
    });
    let args = ["check-ignore", "-z", "--stdin", "--no-index"];
    let found = git.run(args, Some(input.await?)).await?;
    // <llm-prose>
    // Any stderr output means Git couldn't decide about every path, so we keep all files
    // rather than risk omitting one. For example, if Git can't read a `.gitignore`
    // containing `!kept.log`, it can report `kept.log` as ignored.
    // </llm-prose>
    let is_complete = match found.code {
        Some(0 | 1) => found.stderr.is_empty(),
        Some(_) => false,
        None => return Err(found.failed()),
    };
    if !is_complete {
        warnings.push(format!(
            "Ignored files in {} are listed too, because Git couldn't decide about all \
             files: {}",
            git.dir().display(),
            found.stderr
        ));
        return Ok(BTreeSet::new());
    }
    let invalid = found.invalid();
    let ignored = blocking(move || {
        let parse = |name: &[u8]| RelPath::new(name.strip_prefix(b"./")?).ok();
        records(&found.stdout).map(parse).collect::<Option<BTreeSet<_>>>()
    });
    let ignored = ignored.await?.ok_or(invalid)?;
    if ignored.is_empty() {
        return Ok(ignored);
    }
    let untracked = remove_tracked(git, ignored).await?;
    let prefix = prefix.clone();
    let below = blocking(move || {
        untracked.iter().filter_map(|path| path.strip_prefix(&prefix)).collect()
    });
    below.await
}

async fn remove_tracked(
    git: &Git,
    mut paths: BTreeSet<RelPath>,
) -> Result<BTreeSet<RelPath>, ScmError> {
    let mut has_conflicts = false;
    let listing = if git.has_own_store() {
        let commit = JjCommit::find(git.dir(), &Revision::working_copy()).await?;
        has_conflicts = commit.has_conflicts;
        let id = commit.id.to_string();
        let args = ["ls-tree", "-rz", "--full-tree", "--name-only", &id];
        git.run(args, None).await?
    } else {
        git.run(["ls-files", "-z"], None).await?
    };
    let listing = listing.output()?;
    blocking(move || {
        // <llm-prose>
        // There can be millions of tracked files, so we store only the keys of `paths` in
        // memory.
        // </llm-prose>
        let mut untracked: HashSet<_> = paths.iter().map(RelPath::spelling_key).collect();
        for mut path in records(&listing).filter_map(|name| RelPath::new(name).ok()) {
            if has_conflicts && is_conflict(&path) {
                let names = path.names().skip(1);
                path = names.fold(RelPath::root(), |path, name| path.join(&name));
            }
            let key = path.spelling_key();
            for len in 0..=key.len() {
                untracked.remove(&key[..len]);
            }
        }
        paths.retain(|path| untracked.contains(&path.spelling_key()));
        paths
    })
    .await
}

pub(crate) async fn list_tree(
    git: &Git,
    commit: &CommitId,
) -> Result<Vec<(RelPath, Entry)>, ScmError> {
    let id = commit.to_string();
    let found = git.run(["ls-tree", "-rz", "--full-tree", &id], None).await?;
    let invalid = found.invalid();
    let listing = found.output()?;
    blocking(move || tree::parse(&listing)).await?.ok_or(invalid)
}

struct JjCommit {
    id: CommitId,
    has_conflicts: bool,
}

impl JjCommit {
    async fn find(dir: &Path, name: &Revision) -> Result<Self, ScmError> {
        // <llm-prose>
        // `present` returns nothing if jj doesn't know `name`. All other problems, such as
        // a conflicted bookmark, are still errors.
        // </llm-prose>
        let revision = format!("-r=present({name})");
        let template = "-T=commit_id ++ \" \" ++ conflict ++ \"\\n\"";
        let found =
            jj(dir, ["log", "--no-graph", "--limit=2", template, &revision]).await?;
        let invalid = found.invalid();
        let lines = found.line()?;
        let mut lines = lines.lines();
        let line = lines.next().ok_or_else(|| ScmError::UnknownRevision(name.clone()))?;
        if lines.next().is_some() {
            return Err(ScmError::SeveralCommits(name.clone()));
        }
        let parse = || {
            let (id, has_conflicts) = line.split_once(' ')?;
            let id = CommitId(ObjectId::parse(id)?);
            Some(Self { id, has_conflicts: has_conflicts.parse().ok()? })
        };
        parse().ok_or(invalid)
    }
}

fn is_conflict(path: &RelPath) -> bool {
    let mut names = path.components();
    let first = names.next().is_some_and(|name| name.starts_with(b".jjconflict-"));
    first && names.next().is_some()
}

fn look_above(root: &Path) -> Result<Option<(PathBuf, Kind)>, ScmError> {
    for top in root.ancestors() {
        let kind = match (is_git(top)?, is_jj(top)?) {
            (true, false) => Kind::Git,
            (true, true) => Kind::GitAndJj,
            (false, true) => Kind::Jj,
            (false, false) => continue,
        };
        return Ok(Some((top.to_owned(), kind)));
    }
    Ok(None)
}

pub(crate) fn is_jj(dir: &Path) -> Result<bool, ScmError> {
    let dot_jj = dir.join(".jj");
    let mut repo = dot_jj.join("repo");
    let Some(metadata) = look_up(&repo, fs::metadata)? else { return Ok(false) };
    if metadata.is_file() {
        if metadata.len() > MAX_PATH_LEN {
            return Ok(false);
        }
        let Some(contents) = look_up(&repo, read_path_file)? else { return Ok(false) };
        let Some(path) = path_from(contents) else { return Ok(false) };
        repo = dot_jj.join(path);
    }
    let store = look_up(&repo.join("store"), fs::metadata)?;
    Ok(store.is_some_and(|store| store.is_dir()))
}

pub(crate) const MAX_PATH_LEN: u64 = 64 * 1024;

pub(crate) fn read_path_file(path: &Path) -> io::Result<Vec<u8>> {
    read_regular_file(path, MAX_PATH_LEN)
}

#[cfg(unix)]
pub(crate) fn path_from(contents: Vec<u8>) -> Option<PathBuf> {
    (!contents.contains(&0)).then(|| OsString::from_vec(contents).into())
}

#[cfg(windows)]
pub(crate) fn path_from(contents: Vec<u8>) -> Option<PathBuf> {
    let path = String::from_utf8(contents).ok()?;
    (!path.contains('\0')).then(|| path.into())
}

pub(crate) fn look_up<'a, T, F>(path: &'a Path, look: F) -> Result<Option<T>, ScmError>
where
    F: FnOnce(&'a Path) -> io::Result<T>,
{
    match look(path) {
        Ok(found) => Ok(Some(found)),
        Err(error) => {
            let is_absent = [
                io::ErrorKind::NotFound,
                io::ErrorKind::NotADirectory,
                io::ErrorKind::InvalidFilename,
            ];
            if is_absent.contains(&error.kind()) {
                Ok(None)
            } else {
                Err(ScmError::Lookup { path: path.to_owned(), error })
            }
        }
    }
}
