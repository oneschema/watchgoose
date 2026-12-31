// SPDX-License-Identifier: MPL-2.0

use crate::helpers::{Contents, Watched, WorkingCopy, command, found, run_ok, walk};
use hegel::{TestCase, generators as gs};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};
use watchy::RelPath;

#[derive(Clone, Debug)]
enum Step {
    Write(String, u8),
    Mkdir(String),
    Link(String, String),
    Chmod(String, u32),
    Remove(String),
    Rename(String, String),
    Ignore(Vec<&'static str>),
    Add(String),
    Unstage(String),
    CommitAll,
    CommitIndex,
    MoveMain,
}

#[hegel::composite]
fn names(tc: &TestCase) -> String {
    let names = gs::sampled_from(vec!["a", "b", "c.log", "build"]);
    tc.draw(gs::vecs(names).min_size(1).max_size(3)).join("/")
}

#[hegel::composite]
fn few_dirs(tc: &TestCase) -> &'static str {
    tc.draw(gs::sampled_from(vec!["", "a/", "b/"]))
}

// <llm-prose>
/// Drawing from only a few directories means a test case often puts names like `a/repo`
/// and `a/.jj` side by side.
// </llm-prose>
#[hegel::composite]
fn repository_names(tc: &TestCase) -> String {
    let names = vec![".jj", ".jj/repo", "repo", ".git"];
    format!("{}{}", tc.draw(few_dirs()), tc.draw(gs::sampled_from(names)))
}

#[hegel::composite]
fn steps(tc: &TestCase) -> Step {
    let byte = |tc: &TestCase| tc.draw(gs::integers::<u8>().max_value(2));
    match tc.draw(gs::integers::<u8>().max_value(30)) {
        0..=5 => Step::Write(tc.draw(names()), byte(tc)),
        6 => Step::Mkdir(tc.draw(names())),
        7 | 8 => Step::Link(tc.draw(names()), format!("target{}", byte(tc))),
        9 => Step::Chmod(tc.draw(names()), 0o755),
        10 => Step::Chmod(tc.draw(names()), 0o644),
        11 | 12 => Step::Remove(tc.draw(names())),
        13 | 14 => Step::Rename(tc.draw(names()), tc.draw(names())),
        15 => {
            let patterns = vec!["*.log", "build/", "/a", "!c.log", "b/a", "b/*"];
            Step::Ignore(tc.draw(gs::vecs(gs::sampled_from(patterns)).max_size(3)))
        }
        16 => Step::Add(tc.draw(names())),
        17 => Step::Unstage(tc.draw(names())),
        18 | 19 => Step::CommitAll,
        20 => Step::CommitIndex,
        21 => Step::MoveMain,
        22..=25 => Step::Write(tc.draw(repository_names()), byte(tc)),
        26 => Step::Mkdir(tc.draw(repository_names())),
        27 => Step::Remove(tc.draw(repository_names())),
        28 => Step::Rename(tc.draw(repository_names()), tc.draw(repository_names())),
        _ => Step::Link(format!("{}.jj", tc.draw(few_dirs())), ".".to_owned()),
    }
}

impl Step {
    fn paths(&self) -> Vec<&str> {
        match self {
            Self::Write(path, _)
            | Self::Mkdir(path)
            | Self::Link(path, _)
            | Self::Chmod(path, _)
            | Self::Remove(path)
            | Self::Add(path)
            | Self::Unstage(path) => vec![path],
            Self::Rename(from, to) => vec![from, to],
            Self::Ignore(_) | Self::CommitAll | Self::CommitIndex | Self::MoveMain => {
                Vec::new()
            }
        }
    }

    fn run(&self, copy: &WorkingCopy) {
        let at = |path: &str| copy.top.join(path);
        let make_parent = |path: &str| {
            let _ = fs::create_dir_all(at(path).parent().expect("it has a parent"));
        };
        let git = |args: &[&str]| crate::helpers::run(&copy.top, "git", args);
        if self.paths().iter().any(|path| is_in_repository(copy, path)) {
            return;
        }
        match self {
            Self::Write(path, byte) => {
                make_parent(path);
                let _ = fs::write(at(path), [*byte]);
            }
            Self::Mkdir(path) => {
                let _ = fs::create_dir_all(at(path));
            }
            Self::Link(path, target) => {
                make_parent(path);
                let _ = symlink(target, at(path));
            }
            Self::Chmod(path, mode) => {
                let is_file = fs::symlink_metadata(at(path)).is_ok_and(|m| m.is_file());
                if is_file {
                    let mode = fs::Permissions::from_mode(*mode);
                    fs::set_permissions(at(path), mode).expect("mode set");
                }
            }
            Self::Remove(path) => remove(&at(path)),
            Self::Rename(from, to) => {
                let _ = fs::rename(at(from), at(to));
            }
            Self::Ignore(patterns) => copy.write(".gitignore", &patterns.join("\n")),
            Self::Add(path) => drop(git(&["add", "-f", "--", path])),
            Self::Unstage(path) => {
                drop(git(&["rm", "-rq", "--cached", "--", path]));
            }
            Self::CommitAll => drop(copy.commit("all")),
            Self::CommitIndex => drop(copy.commit_index("index")),
            Self::MoveMain => drop(copy.git_ok(&["branch", "-f", "main", "HEAD"])),
        }
    }
}

fn is_in_repository(copy: &WorkingCopy, path: &str) -> bool {
    let git_dir = copy.top.join(".git");
    let path = copy.top.join(path);
    path.ancestors().any(|path| {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return false;
        };
        dir.canonicalize().is_ok_and(|dir| dir.join(name) == git_dir)
    })
}

fn remove(path: &Path) {
    let Ok(metadata) = fs::symlink_metadata(path) else { return };
    let removed =
        if metadata.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) };
    removed.expect("the path was there");
}

fn checked_out(copy: &WorkingCopy, commit: &str) -> BTreeMap<RelPath, Contents> {
    let dir = copy.top.with_file_name("checkout");
    fs::create_dir(&dir).expect("directory created");
    let index = dir.with_file_name("checkout-index");
    let prefix = format!("--prefix={}/", dir.display());
    let output = command(&copy.top, "sh")
        .args(["-c", "git read-tree \"$1\" && git checkout-index -a \"$2\"", "sh"])
        .args([commit, &prefix])
        .env("GIT_INDEX_FILE", &index)
        .output()
        .expect("sh is installed");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let found = walk(&dir);
    fs::remove_dir_all(dir).expect("directory removed");
    fs::remove_file(index).expect("file removed");
    found
}

fn listed_by_git(copy: &WorkingCopy, args: &[&str]) -> BTreeSet<RelPath> {
    let output = run_ok(&copy.top, "git", args);
    let names = output.split(|byte| *byte == 0).filter(|name| !name.is_empty());
    names.map(|name| RelPath::new(name).expect("the path is valid")).collect()
}

#[hegel::test(test_cases = 120, suppress_health_check = hegel::HealthCheck::all())]
fn the_tree_and_the_differences_give_the_working_copy(tc: TestCase) {
    let copy = WorkingCopy::git();
    copy.write("a/a", "0");
    symlink("target0", copy.top.join("b")).expect("symlink created");
    symlink("target0", copy.top.join("a/.jj")).expect("symlink created");
    copy.commit("first");
    copy.git_ok(&["switch", "-q", "-c", "work"]);
    let watched = Watched::new(&copy.top);
    let rounds =
        tc.draw(gs::vecs(gs::vecs(steps()).max_size(12)).min_size(1).max_size(3));
    for steps in rounds {
        for step in &steps {
            step.run(&copy);
        }
        let commit = watched.merge_base("main").expect("there is a merge base");
        assert_eq!(commit.to_string(), copy.git_ok(&["merge-base", "main", "HEAD"]));
        let found = found(&watched.compare(&commit).expect("the tree is there"));

        let tree = checked_out(&copy, &commit.to_string());
        let disk = walk(&copy.top);
        let tracked = listed_by_git(&copy, &["ls-files", "-z"]);
        let others = ["ls-files", "-z", "--others", "--exclude-standard"];
        let mut unignored = listed_by_git(&copy, &others);
        unignored.extend(tracked.iter().cloned());

        let paths: BTreeSet<_> = tree.keys().chain(disk.keys()).cloned().collect();
        for path in &paths {
            let (old, new) = (tree.get(path), disk.get(path));
            let is_found = found.contains_key(path);
            if path.components().any(|name| name == b".git") {
                assert!(!is_found, "{path} can't be tracked");
                continue;
            }
            if old == new {
                assert!(!is_found, "{path} is the same");
                continue;
            }
            // <llm-prose>
            // Because Git doesn't list directories, a new directory counts as unignored
            // if it holds an unignored file, and may be listed or not otherwise.
            // </llm-prose>
            let is_dir = new == Some(&Contents::Dir);
            let is_tracked =
                !is_dir && tracked.iter().any(|file| file.is_at_or_below(path));
            let is_needed = old.is_some()
                || is_tracked
                || unignored.contains(path)
                || unignored.iter().any(|file| {
                    is_dir && file.is_at_or_below(path) && disk.contains_key(file)
                });
            if is_needed {
                assert!(is_found, "{path} differs");
            } else if !is_dir {
                assert!(!is_found, "{path} is ignored");
            }
        }
        for (path, kind) in &found {
            assert!(paths.contains(path), "{path} exists somewhere");
            assert_eq!(*kind, tree.get(path).map(Contents::kind), "{path}");
        }
    }
}
