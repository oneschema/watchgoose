// SPDX-License-Identifier: MPL-2.0

use gander::{
    FileKind, HiddenPaths, Ignore, LocalGander, LocalRoot, RelPath, SyncMode, Visibility,
    WatchOptions, view::View,
};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    env, fs,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::Arc,
    time::Duration,
};
use tempfile::TempDir;
use tokio::runtime::{Builder, Handle, Runtime};
use watchgoose_scm::{CommitId, Comparer, Comparison, Repository, Revision, ScmError};

pub(crate) struct WorkingCopy {
    _dir: TempDir,
    pub(crate) top: PathBuf,
}

impl WorkingCopy {
    pub(crate) fn empty() -> Self {
        let dir = TempDir::new().expect("directory created");
        let top = dir.path().canonicalize().expect("the directory exists").join("top");
        fs::create_dir(&top).expect("directory created");
        Self { _dir: dir, top }
    }

    pub(crate) fn git() -> Self {
        Self::git_with(&[])
    }

    pub(crate) fn git_with(options: &[&str]) -> Self {
        let copy = Self::empty();
        let args = ["init", "-q", "-b", "main"].iter().chain(options);
        git(&copy.top, &args.copied().collect::<Vec<_>>());
        git(&copy.top, &["config", "core.excludesFile", "/dev/null"]);
        copy
    }

    pub(crate) fn write(&self, path: &str, contents: &str) {
        let path = self.top.join(path);
        fs::create_dir_all(path.parent().expect("a file is in a directory"))
            .expect("directories created");
        fs::write(path, contents).expect("file written");
    }

    pub(crate) fn remove(&self, path: &str) {
        fs::remove_file(self.top.join(path)).expect("file removed");
    }

    pub(crate) fn git_ok(&self, args: &[&str]) -> String {
        git(&self.top, args)
    }

    pub(crate) fn commit(&self, message: &str) -> String {
        self.git_ok(&["add", "-A"]);
        self.commit_index(message)
    }

    pub(crate) fn commit_index(&self, message: &str) -> String {
        self.git_ok(&["commit", "-q", "--allow-empty", "-m", message]);
        self.git_ok(&["rev-parse", "HEAD"])
    }
}

#[expect(clippy::disallowed_methods, reason = "this removes the variables")]
pub(crate) fn command(dir: &Path, program: &str) -> Command {
    let mut command = Command::new(program);
    // <llm-prose>
    // Git hooks and `git rebase --exec` set `GIT_DIR`, so tests run from them must clear
    // `GIT_*` variables to avoid modifying that repository.
    // </llm-prose>
    for (name, _) in env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(name);
        }
    }
    command
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("JJ_CONFIG", "/dev/null");
    command
}

pub(crate) fn run(dir: &Path, program: &str, args: &[&str]) -> Output {
    let output = command(dir, program).args(args).output();
    output.unwrap_or_else(|error| panic!("{program} is installed: {error}"))
}

pub(crate) fn run_ok(dir: &Path, program: &str, args: &[&str]) -> Vec<u8> {
    let output = run(dir, program, args);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{program} {args:?} works: {errors}");
    output.stdout
}

pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
    // <llm-prose>
    // Without a name, Git makes one from the host name, which can need the network.
    // </llm-prose>
    let identity = ["-c", "user.name=Test", "-c", "user.email=test@example.com"];
    let output = run_ok(dir, "git", &[&identity, args].concat());
    let output = String::from_utf8(output).expect("it is UTF-8");
    output.trim_end().to_owned()
}

pub(crate) fn path(text: &str) -> RelPath {
    RelPath::new(text.as_bytes()).expect("the path is valid")
}

pub(crate) struct Watched {
    runtime: Runtime,
    pub(crate) root: LocalRoot,
    comparer: RefCell<Comparer>,
}

impl Watched {
    pub(crate) fn new(root: &Path) -> Self {
        Self::hiding(root, None)
    }

    pub(crate) fn hiding(root: &Path, hidden: Option<&'static str>) -> Self {
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("the runtime starts");
        let ignore = hidden.map_or(Ignore::Nothing, |hidden| {
            Ignore::Function(HiddenPaths::new(move |path| {
                if path.as_bytes() == hidden.as_bytes() {
                    Visibility::HiddenWithContents
                } else {
                    Visibility::Reported
                }
            }))
        });
        let options = WatchOptions { ignore, ..WatchOptions::default() };
        let watch = async { LocalGander::new().watch_with(root, options).await };
        let root = runtime.block_on(watch).expect("the root can be watched");
        let comparer = RefCell::new(Comparer::new(&root).expect("the root is watched"));
        Self { runtime, root, comparer }
    }

    pub(crate) fn block<F: Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    // <llm-prose>
    /// Events catch every change these tests make only on Linux, so elsewhere we crawl.
    // </llm-prose>
    pub(crate) fn sync(&self) {
        let mode =
            if cfg!(target_os = "linux") { SyncMode::Normal } else { SyncMode::Crawl };
        self.block(self.root.sync(mode, None)).expect("the root is read");
    }

    pub(crate) fn repository(&self) -> Result<Repository, ScmError> {
        let found = self.block(Repository::find(&self.root))?;
        Ok(found.expect("the root is in a repository"))
    }

    pub(crate) fn merge_base(&self, with: &str) -> Result<CommitId, ScmError> {
        let with = Revision::new(with).expect("the name is valid");
        self.block(self.repository()?.merge_base(&with))
    }

    pub(crate) fn view(&self) -> Arc<View> {
        self.root.view().expect("the root is watched")
    }

    pub(crate) fn compare(&self, commit: &CommitId) -> Result<Comparison, ScmError> {
        self.sync();
        self.compare_view(self.view(), commit)
    }

    pub(crate) fn compare_view(
        &self,
        view: Arc<View>,
        commit: &CommitId,
    ) -> Result<Comparison, ScmError> {
        self.compare_with(view, &self.repository()?, commit)
    }

    pub(crate) fn compare_with(
        &self,
        view: Arc<View>,
        repository: &Repository,
        commit: &CommitId,
    ) -> Result<Comparison, ScmError> {
        self.block(self.comparer.borrow_mut().compare(view, repository, commit))
    }

    pub(crate) fn shut_down(self) -> (Handle, LocalRoot, Comparer) {
        let Self { runtime, root, comparer } = self;
        let handle = runtime.handle().clone();
        runtime.shutdown_timeout(Duration::MAX);
        (handle, root, comparer.into_inner())
    }

    pub(crate) fn differences(&self, with: &str) -> Vec<String> {
        let commit = self.merge_base(with).expect("there is a merge base");
        let compared = self.compare(&commit).expect("the tree is there");
        compared.differences.iter().map(|(path, _)| path.to_string()).collect()
    }
}

pub(crate) type Found = BTreeMap<RelPath, Option<FileKind>>;

pub(crate) fn found(compared: &Comparison) -> Found {
    let differences = compared.differences.iter();
    differences.map(|(path, kind)| (path.clone(), kind)).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Contents {
    File { bytes: Vec<u8>, is_executable: bool },
    Symlink(Vec<u8>),
    Dir,
}

impl Contents {
    pub(crate) fn kind(&self) -> FileKind {
        match self {
            Self::File { .. } => FileKind::File,
            Self::Symlink(_) => FileKind::Symlink,
            Self::Dir => FileKind::Dir,
        }
    }
}

pub(crate) fn walk(top: &Path) -> BTreeMap<RelPath, Contents> {
    let git_dir = top.join(".git");
    let mut found = BTreeMap::new();
    let mut dirs = vec![top.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).expect("the directory can be read") {
            let path = entry.expect("nothing else is running").path();
            if path == git_dir {
                continue;
            }
            let metadata = fs::symlink_metadata(&path).expect("the path exists");
            let contents = if metadata.is_dir() {
                dirs.push(path.clone());
                Contents::Dir
            } else if metadata.is_symlink() {
                let target = fs::read_link(&path).expect("it is a symlink");
                Contents::Symlink(target.as_os_str().as_bytes().to_vec())
            } else {
                Contents::File {
                    bytes: fs::read(&path).expect("the file can be read"),
                    is_executable: metadata.permissions().mode() & 0o100 != 0,
                }
            };
            let below = path.strip_prefix(top).expect("the path is below the top");
            let below = RelPath::new(below.as_os_str().as_bytes());
            found.insert(below.expect("the path is valid"), contents);
        }
    }
    found
}
