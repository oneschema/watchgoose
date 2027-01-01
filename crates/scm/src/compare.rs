// SPDX-License-Identifier: MPL-2.0

use crate::{
    blocking::{blocking, output_of},
    command::Git,
    dot_git::{is_git, is_inner_git},
    error::ScmError,
    hash::{BlobHashes, FileVersion, hash_like},
    id::{CommitId, ObjectId},
    repository::{Repository, is_jj, list_ignored, list_tree},
    tree::Entry,
};
use gander::{
    Clock, FileKind, LocalRoot, PathState, RelPath, SpellingKey,
    view::{Latest, Tick, View, Which},
};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    mem,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread::available_parallelism,
};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

const MAX_HASHING_JOBS: usize = 8;

#[derive(Debug)]
pub struct Comparison {
    pub view: Arc<View>,
    pub differences: Differences,
    pub warnings: Vec<String>,
    // <llm-prose>
    /// Files that didn't match the view when read. They may still match the commit.
    // </llm-prose>
    pub changed_files: Vec<RelPath>,
}

// <llm-prose>
/// Paths that differ between a commit and a view snapshot, including directories.
///
/// Each path maps to its `FileKind` in the commit, or `None` if it isn't in the commit.
// </llm-prose>
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Differences(BTreeMap<RelPath, Option<FileKind>>);

impl Differences {
    pub fn iter(&self) -> impl Iterator<Item = (&RelPath, Option<FileKind>)> {
        self.0.iter().map(|(path, committed)| (path, *committed))
    }
}

#[derive(Debug)]
pub struct Comparer {
    root: PathBuf,
    // <llm-prose>
    /// Only the watch in this clock is used, not its tick.
    // </llm-prose>
    watch: Clock,
    hashes: Arc<BlobHashes>,
}

impl Comparer {
    // <llm-prose>
    /// Creates a `Comparer` for `root`.
    ///
    /// It caches file hashes across comparisons, so reuse one while the watch lasts. This
    /// fails only if the watch has crashed.
    // </llm-prose>
    pub fn new(root: &LocalRoot) -> Result<Self, ScmError> {
        let watch = root.view()?.clock();
        Ok(Self { root: root.path().to_owned(), watch, hashes: Arc::default() })
    }

    // <llm-prose>
    /// Compares `view` against `commit` in `repository`.
    ///
    /// Both `view` and `repository` must belong to the watch from [`Self::new`], or this
    /// returns [`ScmError::OtherWatch`].
    ///
    /// We don't use `git diff` and `git ls-files` because they read the index at
    /// different times, so a `git add` between them can hide a new file from both.
    // </llm-prose>
    pub async fn compare(
        &mut self,
        view: Arc<View>,
        repository: &Repository,
        commit: &CommitId,
    ) -> Result<Comparison, ScmError> {
        // <llm-prose>
        // Cached hashes are keyed by tick, which another watch can use for a different
        // file version. Clocks from different watches aren't comparable, so `partial_cmp`
        // returns `None`.
        // </llm-prose>
        for clock in [repository.watch, view.clock()] {
            if clock.partial_cmp(&self.watch).is_none() {
                return Err(ScmError::OtherWatch { root: self.root.clone() });
            }
        }
        let entries = repository.tree(commit).await?;
        let (mut tree, mut submodules) =
            add_to_tree(BTreeMap::new(), Vec::new(), RelPath::root(), entries).await?;
        // <llm-prose>
        // When we have no tree for a submodule, all of its files count as new, including
        // ignored ones, because the commit may have them.
        // </llm-prose>
        let mut repositories = BTreeMap::new();
        let mut warnings = Vec::new();
        while let Some((dir, commit)) = submodules.pop() {
            let path = self.root.join(dir.to_path_buf());
            if !blocking(move || is_git(&path)).await?? {
                repositories.insert(dir, Inner::Unrelated);
                continue;
            }
            let git = self.submodule(&dir);
            match list_tree(&git, &commit).await {
                Ok(entries) => {
                    repositories.insert(dir.clone(), Inner::Submodule);
                    (tree, submodules) =
                        add_to_tree(tree, submodules, dir, entries).await?;
                }
                Err(ScmError::Failed { .. }) if !git.has_object(&commit).await? => {
                    warnings.push(format!(
                        "The submodule {} doesn't have the commit {commit}, so files that \
                         were deleted in it aren't listed. Run `git fetch` in the \
                         submodule, and then query or subscribe again without a \
                         `mergebase`. Responses with this response's clock never list them",
                        git.dir().display()
                    ));
                    repositories.insert(dir.clone(), Inner::Unrelated);
                    tree.insert(dir, Entry::Dir);
                }
                Err(error) => return Err(error),
            }
        }

        let surveyed = view.clone();
        let root = self.root.clone();
        let survey =
            blocking(move || Survey::new(&root, &surveyed, tree, repositories)).await?;
        let Survey { mut differences, unsure, new, differing_spellings, undecided } =
            survey;
        if let Some((dirs, first)) = undecided {
            warnings.push(format!(
                "Files that the repository ignores can be listed too, because watchgoose \
                 can't tell whether some directories are jj repositories of their own. \
                 Number of directories: {dirs}. The first error: {first}"
            ));
        }
        let new = self
            .without_ignored(repository, new, differing_spellings, &mut warnings)
            .await?;
        let (changed, changed_files) = self.find_changed(unsure, &mut warnings).await?;
        let differences = blocking(move || {
            differences.extend(new.into_iter().map(|path| (path, None)));
            differences.extend(changed);
            Differences(differences)
        });
        Ok(Comparison { view, differences: differences.await?, warnings, changed_files })
    }

    fn submodule(&self, dir: &RelPath) -> Git {
        Git::in_working_copy(self.root.join(dir.to_path_buf()))
    }

    async fn without_ignored(
        &self,
        repository: &Repository,
        new: BTreeMap<RelPath, NewPaths>,
        differing_spellings: HashSet<Vec<SpellingKey>>,
        warnings: &mut Vec<String>,
    ) -> Result<BTreeSet<RelPath>, ScmError> {
        let differing_spellings = Arc::new(differing_spellings);
        let mut kept = BTreeSet::new();
        for (dir, NewPaths { inner, is_dir_new, paths }) in new {
            // <llm-prose>
            // Since `new` is in path order, `dir` was already checked in its outer
            // repository, so a new `dir` absent from `kept` is an ignored inner
            // repository.
            // </llm-prose>
            if is_dir_new && !kept.contains(&dir) {
                continue;
            }
            let ignored = match inner {
                None => repository.ignored(paths.clone(), warnings).await?,
                Some(Inner::Submodule) => {
                    let below = paths.iter().filter_map(|path| path.strip_prefix(&dir));
                    let git = self.submodule(&dir);
                    let ignored =
                        list_ignored(&git, &RelPath::root(), below.collect(), warnings)
                            .await?;
                    ignored.iter().map(|path| dir.join_path(path)).collect()
                }
                Some(Inner::Unrelated) => BTreeSet::new(),
            };
            // <llm-prose>
            // We still keep an ignored path if it differs from a committed one only in
            // case or Unicode normalization, such as `File.log` renamed to `file.log`.
            // </llm-prose>
            let spellings = differing_spellings.clone();
            kept = blocking(move || {
                kept.extend(paths.into_iter().filter(|path| {
                    !ignored.contains(path) || spellings.contains(&path.spelling_key())
                }));
                kept
            })
            .await?;
        }
        Ok(kept)
    }

    async fn find_changed(
        &mut self,
        unsure: Vec<Unsure>,
        warnings: &mut Vec<String>,
    ) -> Result<(Vec<(RelPath, Option<FileKind>)>, Vec<RelPath>), ScmError> {
        // <llm-prose>
        // Dropping this future doesn't cancel blocking jobs, so they check this token
        // instead.
        // </llm-prose>
        let stop = CancellationToken::new();
        let _stop_when_dropped = stop.clone().drop_guard();
        let unsure = Arc::new(unsure);
        let next = Arc::new(AtomicUsize::new(0));
        let count = available_parallelism().map_or(1, usize::from).min(MAX_HASHING_JOBS);
        let mut jobs = JoinSet::new();
        for _ in 0..count.min(unsure.len()) {
            let root = self.root.clone();
            let unsure = unsure.clone();
            let next = next.clone();
            let known = self.hashes.clone();
            let stop = stop.clone();
            jobs.spawn_blocking(move || {
                Hashed::hash_files(&root, &unsure, &next, &known, &stop)
            });
        }
        // <llm-prose>
        // Freeing large lists takes a while, so we drop `unsure` here for the last
        // hashing job to free, and move `old` into the merge job.
        // </llm-prose>
        drop(unsure);
        let old = mem::take(&mut self.hashes);
        let mut found = Vec::new();
        while let Some(ended) = jobs.join_next().await {
            found.push(output_of(ended)?);
        }
        let merge = blocking(move || {
            drop(old);
            let mut all = Hashed::default();
            for Hashed { changed, not_as_viewed, hashes, errors } in found {
                all.changed.extend(changed);
                all.not_as_viewed.extend(not_as_viewed);
                all.hashes.extend(hashes);
                all.errors.extend(errors);
            }
            (all.changed, all.not_as_viewed, BlobHashes::new(all.hashes), all.errors)
        });
        let (changed, not_as_viewed, hashes, errors) = merge.await?;
        if let Some(first) = errors.first() {
            warnings.push(format!(
                "Files that can't be read are listed as different. Number of files: {}. The \
                 first error is for {first}",
                errors.len()
            ));
        }
        self.hashes = Arc::new(hashes);
        Ok((changed, not_as_viewed))
    }
}

#[derive(Default)]
struct Hashed {
    changed: Vec<(RelPath, Option<FileKind>)>,
    not_as_viewed: Vec<RelPath>,
    hashes: Vec<(FileVersion, ObjectId)>,
    errors: Vec<String>,
}

impl Hashed {
    fn hash_files(
        root: &Path,
        files: &[Unsure],
        next: &AtomicUsize,
        known: &BlobHashes,
        stop: &CancellationToken,
    ) -> Self {
        let mut this = Self::default();
        while !stop.is_cancelled() {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(file) = files.get(index) else { break };
            let version = FileVersion::new(&file.path, file.changed, file.committed);
            let id = known.get(version).or_else(|| {
                let path = root.join(file.path.to_path_buf());
                match hash_like(file.committed, &path, &file.state, stop) {
                    Ok(Some(id)) => Some(id),
                    Ok(None) => {
                        this.not_as_viewed.push(file.path.clone());
                        None
                    }
                    Err(error) => {
                        this.errors.push(format!("{}: {error}", path.display()));
                        None
                    }
                }
            });
            if id != Some(file.committed) {
                let kind = file.state.stat().map(|stat| stat.kind);
                this.changed.push((file.path.clone(), kind));
            }
            this.hashes.extend(id.map(|id| (version, id)));
        }
        this
    }
}

async fn add_to_tree(
    mut tree: BTreeMap<RelPath, Entry>,
    mut submodules: Vec<(RelPath, CommitId)>,
    base: RelPath,
    entries: Vec<(RelPath, Entry)>,
) -> Result<(BTreeMap<RelPath, Entry>, Vec<(RelPath, CommitId)>), ScmError> {
    blocking(move || {
        for (path, entry) in entries {
            let path = base.join_path(&path);
            if let Entry::Submodule { commit } = entry {
                submodules.push((path.clone(), commit));
            }
            for dir in path.ancestors().take_while(|dir| !dir.is_root()) {
                if tree.contains_key(&dir) {
                    break;
                }
                tree.insert(dir, Entry::Dir);
            }
            tree.insert(path, entry);
        }
        (tree, submodules)
    })
    .await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Inner {
    Submodule,
    Unrelated,
}

#[derive(Debug)]
struct Unsure {
    path: RelPath,
    state: PathState,
    changed: Tick,
    committed: ObjectId,
}

struct Survey {
    differences: BTreeMap<RelPath, Option<FileKind>>,
    unsure: Vec<Unsure>,
    new: BTreeMap<RelPath, NewPaths>,
    differing_spellings: HashSet<Vec<SpellingKey>>,
    undecided: Option<(usize, ScmError)>,
}

impl Survey {
    fn new(
        root: &Path,
        view: &View,
        mut tree: BTreeMap<RelPath, Entry>,
        mut repositories: BTreeMap<RelPath, Inner>,
    ) -> Self {
        let mut undecided = None;
        // <llm-prose>
        // On error we treat it as a jj repository so we don't leave out any files.
        // </llm-prose>
        let mut is_inner_jj = |dir: &Path| {
            is_jj(dir).unwrap_or_else(|error| {
                undecided.get_or_insert((0, error)).0 += 1;
                true
            })
        };
        let mut differences = BTreeMap::new();
        let mut unsure = Vec::new();
        let mut new = BTreeSet::new();
        let mut files = view.files(&RelPath::root(), Which::Existing);
        while let Some((path, file)) = files.next() {
            let path = path.to_path();
            let Some(entry) = tree.remove(&path) else {
                // <llm-prose>
                // Git never tracks `.git`, regardless of what it is. It can track a `.jj`
                // symlink no matter where the symlink points, so we check `is_inner_jj`
                // only when `.jj` might be a directory (including when its metadata can't
                // be read).
                // </llm-prose>
                let Some((dir, name)) = path.split_last() else { continue };
                let may_be_dir =
                    file.stat().is_none_or(|stat| stat.kind == FileKind::Dir);
                let on_disk = || root.join(dir.to_path_buf());
                let is_repository = match name.as_bytes() {
                    b".git" => is_inner_git(&on_disk()),
                    b".jj" if may_be_dir && is_inner_jj(&on_disk()) => true,
                    _ => {
                        new.insert(path);
                        continue;
                    }
                };
                if is_repository && !dir.is_root() {
                    repositories.entry(dir).or_insert(Inner::Unrelated);
                }
                files.skip_contents();
                continue;
            };
            let state = match file.state() {
                Latest::Present(state) if entry.can_be(state.stat()) => state,
                Latest::Present(_) | Latest::Deleted { .. } => {
                    differences.insert(path, Some(entry.kind()));
                    continue;
                }
            };
            if let Some(committed) = entry.blob() {
                let changed = file.changed().tick;
                unsure.push(Unsure { path, state, changed, committed });
            }
        }
        // <llm-prose>
        // Hidden paths aren't in the view, even when they still exist on disk.
        // </llm-prose>
        let gone = tree.into_iter().filter(|(path, _)| !view.is_hidden(path));
        differences.extend(gone.map(|(path, entry)| (path, Some(entry.kind()))));
        let differing_spellings = differences.keys().map(RelPath::spelling_key).collect();
        let mut dirs = BTreeSet::new();
        for path in &new {
            for dir in path.ancestors().take_while(|dir| !dir.is_root()) {
                if !dirs.insert(dir) {
                    break;
                }
            }
        }
        for dir in dirs {
            let on_disk = root.join(dir.to_path_buf());
            let is_hidden = |name: &[u8]| {
                let name = RelPath::new(name).expect("the name is valid");
                view.is_hidden(&dir.join_path(&name))
            };
            if !repositories.contains_key(&dir)
                && (is_hidden(b".git") && is_inner_git(&on_disk)
                    || is_hidden(b".jj") && is_inner_jj(&on_disk))
            {
                repositories.insert(dir, Inner::Unrelated);
            }
        }
        let new = NewPaths::by_repository(&new, &repositories);
        Self { differences, unsure, new, differing_spellings, undecided }
    }
}

struct NewPaths {
    inner: Option<Inner>,
    is_dir_new: bool,
    paths: Vec<RelPath>,
}

impl NewPaths {
    fn by_repository(
        new: &BTreeSet<RelPath>,
        repositories: &BTreeMap<RelPath, Inner>,
    ) -> BTreeMap<RelPath, Self> {
        let mut grouped: BTreeMap<RelPath, Self> = BTreeMap::new();
        for path in new {
            let owner = path.ancestors().find(|dir| repositories.contains_key(dir));
            let owner = owner.unwrap_or_else(RelPath::root);
            let owned = grouped.entry(owner).or_insert_with_key(|dir| Self {
                inner: repositories.get(dir).copied(),
                is_dir_new: new.contains(dir),
                paths: Vec::new(),
            });
            owned.paths.push(path.clone());
        }
        grouped
    }
}
