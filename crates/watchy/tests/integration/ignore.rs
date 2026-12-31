// SPDX-License-Identifier: MPL-2.0

use crate::backend::watchy;
use crate::helpers::test_dir;
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use watchy::{
    IgnoreRule, IgnoreRules, IgnoreSource, IgnoredPart, ProjectConfig, RelPath,
    WatchedRoot, view::Which,
};

pub(crate) fn project(config: Option<&str>) -> TempDir {
    let dir = test_dir();
    for path in [
        ".git/index.lock",
        ".git/objects/ab/c",
        ".jj/repo/store",
        "src/.git/objects/ab",
        "target/debug",
    ] {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().expect("it is in a directory"))
            .expect("directories created");
        fs::write(path, "").expect("file written");
    }
    if let Some(config) = config {
        fs::write(config_file(dir.path()), config).expect("file written");
    }
    dir
}

pub(crate) fn config_file(root: &Path) -> PathBuf {
    root.join(".watchmanconfig")
}

pub(crate) async fn listed(root: &WatchedRoot) -> Vec<String> {
    root.clock().await.expect("query answered");
    let view = root.local().expect("it is in-process").view().expect("the view is whole");
    let mut files = view.files(&RelPath::root(), Which::Existing);
    let mut paths = Vec::new();
    while let Some((path, _)) = files.next() {
        paths.push(path.to_path().to_string());
    }
    paths
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_watch_leaves_out_what_the_project_ignores() {
    let by_default = [
        ".",
        ".git",
        ".git/index.lock",
        ".git/objects",
        ".jj",
        "src",
        "src/.git",
        "src/.git/objects",
        "src/.git/objects/ab",
        "target",
        "target/debug",
    ];
    let dir = project(None);
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    assert_eq!(listed(&root).await, by_default);
    let rules = ProjectConfig::read(dir.path()).expect("there is no file").rules;
    assert_eq!(root.ignore_rules(), Some(&rules));

    let config = r#"{"ignore_dirs": ["target"], "ignore_vcs": ["src/.git"]}"#;
    let dir = project(Some(config));
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let expected = [
        ".",
        ".git",
        ".git/index.lock",
        ".git/objects",
        ".git/objects/ab",
        ".git/objects/ab/c",
        ".jj",
        ".jj/repo",
        ".jj/repo/store",
        ".watchmanconfig",
        "src",
        "src/.git",
        "src/.git/objects",
    ];
    assert_eq!(listed(&root).await, expected);
    let rule = |directory: &[u8], part, source| IgnoreRule {
        directory: RelPath::new(directory).expect("path is valid"),
        part,
        source,
    };
    let rules = IgnoreRules(vec![
        rule(b"target", IgnoredPart::Directory, IgnoreSource::ProjectIgnoreDirs),
        rule(
            b"src/.git",
            IgnoredPart::SubdirectoryContents,
            IgnoreSource::ProjectIgnoreVcs,
        ),
    ]);
    assert_eq!(root.ignore_rules(), Some(&rules));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_control_directory_can_be_a_root() {
    let dir = project(None);
    let watchy = watchy().await;
    for (path, expected) in [
        (".git", &[".", "index.lock", "objects", "objects/ab", "objects/ab/c"][..]),
        (".git/objects", &[".", "ab", "ab/c"]),
        (".jj", &[".", "repo", "repo/store"]),
    ] {
        let root = watchy.watch(dir.path().join(path)).await.expect("root watched");
        assert_eq!(listed(&root).await, expected, "{path}");
    }
}
