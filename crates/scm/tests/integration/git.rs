// SPDX-License-Identifier: MPL-2.0

use crate::helpers::{Watched, WorkingCopy, found, git, path, run, run_ok};
use gander::FileKind;
use rustix::process::geteuid;
use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::Command,
};
use watchgoose_scm::{Repository, ScmError};

fn committed() -> WorkingCopy {
    let copy = WorkingCopy::git();
    copy.write("a", "a");
    copy.write("dir/b", "b");
    copy.write("dir/c", "c");
    copy.commit("one");
    copy
}

#[test]
fn every_kind_of_difference_is_found() {
    let copy = committed();
    let top = &copy.top;
    for name in ["same", "written", "removed", "executable", "touched"] {
        copy.write(name, "old");
    }
    copy.write("to_dir", "");
    copy.write("to_file/x", "");
    symlink("a", top.join("link")).expect("symlink created");
    symlink("a", top.join("same_link")).expect("symlink created");
    copy.commit("two");
    copy.git_ok(&["switch", "-q", "-c", "work"]);

    copy.write("written", "new");
    copy.write("touched", "old");
    copy.write("new/file", "");
    copy.remove("removed");
    copy.remove("link");
    symlink("b", top.join("link")).expect("symlink created");
    set_mode(&top.join("executable"), 0o755);
    copy.remove("to_dir");
    fs::create_dir(top.join("to_dir")).expect("directory created");
    fs::remove_dir_all(top.join("to_file")).expect("directory removed");
    copy.write("to_file", "");
    fs::rename(top.join("dir/b"), top.join("dir/renamed")).expect("file renamed");

    let watched = Watched::new(top);
    let commit = watched.merge_base("main").expect("there is a merge base");
    let compared = watched.compare(&commit).expect("the tree is there");
    let expected = [
        ("dir/b", Some(FileKind::File)),
        ("dir/renamed", None),
        ("executable", Some(FileKind::File)),
        ("link", Some(FileKind::Symlink)),
        ("new", None),
        ("new/file", None),
        ("removed", Some(FileKind::File)),
        ("to_dir", Some(FileKind::File)),
        ("to_file", Some(FileKind::Dir)),
        ("to_file/x", Some(FileKind::File)),
        ("written", Some(FileKind::File)),
    ];
    let expected = expected.map(|(name, kind)| (path(name), kind));
    assert_eq!(found(&compared), expected.into());
}

#[test]
fn the_merge_base_follows_a_rebase() {
    let copy = committed();
    copy.git_ok(&["switch", "-q", "-c", "work"]);
    copy.write("mine", "");
    copy.commit("mine");
    let first = copy.git_ok(&["rev-parse", "main"]);
    copy.git_ok(&["switch", "-q", "main"]);
    copy.write("theirs", "");
    let second = copy.commit("theirs");
    copy.git_ok(&["switch", "-q", "work"]);

    let watched = Watched::new(&copy.top);
    let base = |name| watched.merge_base(name).expect("there is one").to_string();
    assert_eq!(base("main"), first);
    assert_eq!(watched.differences("main"), ["mine"]);
    copy.git_ok(&["rebase", "-q", "main"]);
    assert_eq!(base("main"), second);
    assert_eq!(watched.differences("main"), ["mine"]);
}

#[test]
fn ignored_files_are_left_out_unless_they_are_tracked() {
    let copy = committed();
    copy.write(".gitignore", "*.log\n/build/\n");
    copy.commit("ignore");
    copy.write("x.log", "");
    copy.write("forced.log", "");
    copy.write("build/out", "");
    copy.write("build/deep/forced", "");
    copy.write("new", "");
    fs::create_dir(copy.top.join("empty")).expect("directory created");
    copy.git_ok(&["add", "-f", "forced.log", "build/deep/forced"]);
    let watched = Watched::new(&copy.top);
    let expected =
        ["build", "build/deep", "build/deep/forced", "empty", "forced.log", "new"];
    assert_eq!(watched.differences("main"), expected);
}

// <llm-prose>
// Although `git status` omits this file, `git check-ignore` without `--no-index` doesn't
// treat it as ignored.
// </llm-prose>
#[test]
fn an_ignored_file_in_place_of_a_tracked_directory_is_listed() {
    let copy = committed();
    copy.write(".gitignore", "*.log\n");
    copy.commit("ignore");
    copy.git_ok(&["switch", "-q", "-c", "work"]);
    copy.write("x.log/file", "");
    copy.git_ok(&["add", "-f", "x.log/file"]);
    copy.commit("directory");
    fs::remove_dir_all(copy.top.join("x.log")).expect("directory removed");
    copy.write("x.log", "");
    let watched = Watched::new(&copy.top);
    assert_eq!(watched.differences("main"), ["x.log"]);

    copy.git_ok(&["rm", "-rq", "--cached", "x.log"]);
    assert_eq!(watched.differences("main"), [""; 0]);
}

// <llm-prose>
// Tests that strip permissions must restore them before finishing. On illumos,
// `remove_dir_all` fails on unreadable files, leaving the temporary directory behind.
// </llm-prose>
fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("mode set");
}

#[test]
fn ignore_rules_that_git_cant_read_give_a_warning() {
    if geteuid().is_root() {
        println!("skipped: the superuser can read every file");
        return;
    }
    let copy = committed();
    copy.write(".gitignore", "*.log\n");
    copy.write("dir/.gitignore", "!kept.log\n");
    copy.commit("ignore");
    copy.write("dir/kept.log", "");
    set_mode(&copy.top.join("dir/.gitignore"), 0o000);
    let watched = Watched::new(&copy.top);
    let commit = watched.merge_base("main").expect("there is a merge base");
    let compared = watched.compare(&commit).expect("the tree is there");
    assert!(compared.differences.iter().any(|(found, _)| *found == path("dir/kept.log")));
    let [warning, _] = compared.warnings.as_slice() else {
        panic!("the other warning is about the file itself: {:?}", compared.warnings);
    };
    assert!(warning.contains("dir/.gitignore': Permission denied"), "{warning}");
    set_mode(&copy.top.join("dir/.gitignore"), 0o644);
}

#[test]
fn files_that_cant_be_read_give_a_warning() {
    if geteuid().is_root() {
        println!("skipped: the superuser can read every file");
        return;
    }
    let copy = committed();
    let watched = Watched::new(&copy.top);
    for name in ["a", "dir/b"] {
        set_mode(&copy.top.join(name), 0o000);
    }
    let commit = watched.merge_base("main").expect("there is a merge base");
    let compared = watched.compare(&commit).expect("the tree is there");
    let differences: Vec<_> = compared.differences.iter().collect();
    let expected = ["a", "dir/b"].map(path);
    assert_eq!(differences, expected.each_ref().map(|p| (p, Some(FileKind::File))));
    let [warning] = compared.warnings.as_slice() else {
        panic!("there is one warning: {:?}", compared.warnings);
    };
    assert!(warning.contains("Number of files: 2"), "{warning}");
    assert!(warning.contains("Permission denied"), "{warning}");
    for name in ["a", "dir/b"] {
        set_mode(&copy.top.join(name), 0o644);
    }
}

#[test]
fn a_directory_that_looks_like_a_conflict_is_ordinary_in_git() {
    let copy = committed();
    copy.write(".gitignore", "*.log\n");
    copy.commit("ignore");
    let name = ".jjconflict-fixture/x.log";
    copy.write(name, "");
    copy.git_ok(&["add", "-f", name]);
    let expected = [".jjconflict-fixture", name];
    assert_eq!(Watched::new(&copy.top).differences("main"), expected);
}

#[test]
fn a_root_below_the_top_of_the_repository_has_its_own_paths() {
    let copy = committed();
    copy.write(".gitignore", "/dir/ignored\n");
    copy.commit("ignore");
    copy.write("a", "changed outside of the root");
    copy.write("dir/b", "changed");
    copy.write("dir/ignored", "");
    copy.write("dir/new", "");
    copy.remove("dir/c");
    let watched = Watched::new(&copy.top.join("dir"));
    assert_eq!(watched.differences("main"), ["b", "c", "new"]);
}

#[test]
fn odd_names_are_only_names() {
    let copy = committed();
    let odd = [":(top)x", ":!a", "*", "-z", "new\nline", "\\", "\"q\"", " "];
    for name in odd {
        copy.write(&format!("odd/{name}"), "");
        copy.write(name, "");
    }
    copy.write(".gitignore", "*.log\n");
    copy.write("x.log", "");
    let watched = Watched::new(&copy.top);
    let mut expected: Vec<_> = odd.map(str::to_owned).into();
    expected.extend(odd.map(|name| format!("odd/{name}")));
    expected.extend([".gitignore".to_owned(), "odd".to_owned()]);
    expected.sort_unstable();
    assert_eq!(watched.differences("main"), expected);
}

#[test]
fn names_that_look_like_options_arent_options() {
    let copy = committed();
    let watched = Watched::new(&copy.top);
    for name in ["--all", "-h", "nothing", "main:a"] {
        let error = watched.merge_base(name).expect_err("there is no such commit");
        assert!(
            matches!(error, ScmError::UnknownRevision(_) | ScmError::Failed { .. }),
            "{name}: {error}"
        );
    }
}

#[test]
fn commits_without_a_common_ancestor_are_an_error() {
    let copy = committed();
    copy.git_ok(&["switch", "-q", "--orphan", "other"]);
    copy.commit("unrelated");
    let watched = Watched::new(&copy.top);
    let error = watched.merge_base("main").expect_err("there is no common ancestor");
    assert!(matches!(error, ScmError::NoMergeBase(_)), "{error}");
}

#[test]
fn a_broken_branch_isnt_only_unknown() {
    let copy = committed();
    copy.git_ok(&["switch", "-q", "-c", "work"]);
    copy.write(".git/refs/heads/main", "");
    let error = Watched::new(&copy.top).merge_base("main").expect_err("it is broken");
    assert!(error.to_string().contains("broken ref"), "{error}");
}

#[test]
fn a_commit_that_is_gone_is_an_error() {
    let copy = committed();
    let watched = Watched::new(&copy.top);
    let head = watched.merge_base("main").expect("there is a merge base");
    fs::remove_dir_all(copy.top.join(".git/objects")).expect("objects removed");
    fs::create_dir(copy.top.join(".git/objects")).expect("directory created");
    let error = watched.compare(&head);
    let error = error.expect_err("the tree is gone");
    assert!(matches!(error, ScmError::Failed { .. }), "{error}");
}

#[test]
fn a_worktree_and_a_sha256_repository_work() {
    let copy = committed();
    copy.git_ok(&["worktree", "add", "-q", "../worktree", "-b", "work"]);
    let worktree = copy.top.with_file_name("worktree");
    fs::write(worktree.join("a"), "changed").expect("file written");
    assert_eq!(Watched::new(&worktree).differences("main"), ["a"]);

    let copy = WorkingCopy::git_with(&["--object-format=sha256"]);
    copy.write("a", "a");
    copy.write("b", "b");
    copy.commit("one");
    copy.write("b", "c");
    assert_eq!(Watched::new(&copy.top).differences("main"), ["b"]);
}

// <llm-prose>
// `git rev-parse` succeeds for `^main`, printing the commit ID with a leading `^`.
// </llm-prose>
#[test]
fn a_name_that_excludes_a_commit_is_an_error() {
    let copy = committed();
    let error = Watched::new(&copy.top).merge_base("^main");
    let error = error.expect_err("this isn't a commit");
    assert!(matches!(error, ScmError::Output { .. }), "{error}");
}

#[test]
fn a_repository_can_be_replaced_by_one_with_another_hash_function() {
    let copy = committed();
    let watched = Watched::new(&copy.top);
    assert_eq!(watched.differences("main"), Vec::<String>::new());
    fs::remove_dir_all(copy.top.join(".git")).expect("directory removed");
    copy.git_ok(&["init", "-q", "-b", "main", "--object-format=sha256"]);
    copy.commit("one");
    assert_eq!(watched.differences("main"), Vec::<String>::new());
}

#[test]
fn a_directory_outside_of_a_repository_has_none() {
    let copy = WorkingCopy::empty();
    let watched = Watched::new(&copy.top);
    let found = watched.block(Repository::find(&watched.root)).expect("it can be read");
    assert!(found.is_none());
}

#[test]
fn hidden_files_arent_deleted() {
    let copy = committed();
    let watched = Watched::hiding(&copy.top, Some("dir"));
    assert_eq!(watched.differences("main"), Vec::<String>::new());
}

fn add_submodule(copy: &WorkingCopy, source: &Path, name: &str) {
    let source = source.to_str().expect("the path is UTF-8");
    let args = ["-c", "protocol.file.allow=always", "submodule", "--quiet", "add"];
    copy.git_ok(&[&args[..], &[source, name]].concat());
}

#[test]
fn submodules_are_compared_with_the_commit_that_the_tree_names() {
    let inner = committed();
    let copy = committed();
    inner.write(".gitignore", "*.tmp\n");
    inner.commit("ignore");
    copy.write(".gitignore", "*.log\n");
    add_submodule(&copy, &inner.top, "sub");
    copy.commit("with a submodule");
    let watched = Watched::new(&copy.top);
    let hiding = Watched::hiding(&copy.top, Some("sub/.git"));
    assert_eq!(watched.differences("main"), Vec::<String>::new());

    copy.write("sub/a", "changed");
    copy.write("sub/new", "");
    copy.write("sub/x.log", "");
    copy.write("sub/x.tmp", "");
    copy.remove("sub/dir/b");
    let expected = ["sub/a", "sub/dir/b", "sub/new", "sub/x.log"];
    assert_eq!(watched.differences("main"), expected);
    assert_eq!(hiding.differences("main"), expected);
    let sub = copy.top.join("sub");
    git(&sub, &["add", "-A"]);
    git(&sub, &["commit", "-q", "-m", "inner"]);
    assert_eq!(watched.differences("main"), expected);
}

#[test]
fn a_submodule_whose_commit_is_missing_is_listed_completely() {
    let inner = committed();
    let copy = committed();
    add_submodule(&copy, &inner.top, "sub");
    let missing = "1".repeat(40);
    let entry = format!("160000,{missing},sub");
    copy.git_ok(&["update-index", "--cacheinfo", &entry]);
    copy.commit_index("a commit that nobody has");
    copy.write("sub/.gitignore", "*.log\n");
    copy.write("sub/x.log", "");
    let watched = Watched::new(&copy.top);
    let expected =
        ["sub/.gitignore", "sub/a", "sub/dir", "sub/dir/b", "sub/dir/c", "sub/x.log"];
    assert_eq!(watched.differences("main"), expected);
    let commit = watched.merge_base("main").expect("there is a merge base");
    let compared = watched.compare(&commit).expect("the tree is there");
    let [warning] = compared.warnings.as_slice() else {
        panic!("there is one warning: {:?}", compared.warnings);
    };
    assert!(warning.contains(&missing), "{warning}");
}

#[test]
fn a_submodule_that_git_cant_read_is_an_error() {
    let inner = committed();
    let copy = committed();
    add_submodule(&copy, &inner.top, "sub");
    copy.commit("with a submodule");
    copy.remove("sub/a");
    let watched = Watched::new(&copy.top);
    assert_eq!(watched.differences("main"), ["sub/a"]);
    copy.write(".git/modules/sub/config", "[broken");
    let commit = watched.merge_base("main").expect("the outer repository works");
    let error = watched.compare(&commit);
    let error = error.expect_err("the submodule is broken");
    assert!(matches!(error, ScmError::Failed { .. }), "{error}");
}

#[test]
fn a_repository_inside_of_another_is_listed_unless_it_is_ignored() {
    let copy = committed();
    copy.write(".gitignore", "/ignored/\n*.log\n");
    copy.commit("ignore");
    for name in ["nested", "ignored", "ignored/deeper"] {
        copy.write(&format!("{name}/file"), "");
        copy.write(&format!("{name}/x.log"), "");
        run_ok(&copy.top.join(name), "git", &["init", "-q"]);
    }
    let watched = Watched::new(&copy.top);
    let expected = ["nested", "nested/file", "nested/x.log"];
    assert_eq!(watched.differences("main"), expected);
}

#[test]
fn a_known_hash_is_only_used_for_the_same_change() {
    let copy = committed();
    let watched = Watched::new(&copy.top);
    assert_eq!(watched.differences("main"), [""; 0]);
    copy.write("a", "b");
    assert_eq!(watched.differences("main"), ["a"]);
    copy.write("a", "a");
    assert_eq!(watched.differences("main"), [""; 0]);
}

#[test]
fn a_directory_called_jj_can_be_ordinary() {
    let copy = committed();
    copy.write("fixtures/.jj/a", "a");
    copy.write("fixtures/.jj/b", "b");
    copy.commit("fixtures");
    copy.write("fixtures/.jj/a", "changed");
    copy.remove("fixtures/.jj/b");
    let expected = ["fixtures/.jj/a", "fixtures/.jj/b"];
    assert_eq!(Watched::new(&copy.top).differences("main"), expected);
}

#[test]
fn something_new_called_jj_can_be_ordinary() {
    let copy = committed();
    copy.write("fixtures/.jj/a", "a");
    copy.write("file/.jj", "a");
    let expected = ["file", "file/.jj", "fixtures", "fixtures/.jj", "fixtures/.jj/a"];
    let watched = Watched::new(&copy.top);
    assert_eq!(watched.differences("main"), expected);
    copy.git_ok(&["switch", "-q", "-c", "work"]);
    copy.commit("fixtures");
    assert_eq!(watched.differences("main"), expected);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TakenFor {
    Repository,
    Ordinary,
    // <llm-prose>
    /// Git refuses to work in or below this directory, but treats it as ordinary from
    /// above.
    // </llm-prose>
    Broken,
}

fn create_dot_gits(copy: &WorkingCopy) -> Vec<(&'static str, TakenFor)> {
    let top = &copy.top;
    copy.write("real/file", "");
    let real = top.join("real");
    git(&real, &["init", "-q", "-b", "main"]);
    git(&real, &["commit", "-q", "--allow-empty", "-m", "x"]);
    copy.git_ok(&["worktree", "add", "-q", "--detach", "worktree"]);
    copy.git_ok(&["init", "-q", "--bare", "bare"]);
    let mut created = vec![
        ("real", TakenFor::Repository),
        ("worktree", TakenFor::Repository),
        ("bare", TakenFor::Ordinary),
    ];

    let id = git(&real, &["rev-parse", "HEAD"]);
    for (name, head, expected) in [
        ("detached", id.as_str(), TakenFor::Repository),
        ("ref-without-space", "ref:refs/heads/main", TakenFor::Repository),
        ("head-text", "text", TakenFor::Ordinary),
        ("head-empty", "", TakenFor::Ordinary),
        ("head-short", &id[..39], TakenFor::Ordinary),
        ("head-not-a-ref", "ref: main", TakenFor::Ordinary),
    ] {
        fs::create_dir(top.join(name)).expect("directory created");
        run_ok(top, "cp", &["-r", "real/.git", name]);
        copy.write(&format!("{name}/.git/HEAD"), head);
        created.push((name, expected));
    }
    for (name, missing) in
        [("no-head", "HEAD"), ("no-objects", "objects"), ("no-refs", "refs")]
    {
        fs::create_dir(top.join(name)).expect("directory created");
        run_ok(top, "cp", &["-r", "real/.git", name]);
        let missing = top.join(name).join(".git").join(missing);
        fs::rename(missing, top.join(name).join("moved")).expect("moved away");
        created.push((name, TakenFor::Ordinary));
    }
    fs::create_dir_all(top.join("empty/.git")).expect("directories created");
    created.push(("empty", TakenFor::Ordinary));

    for (name, contents, expected) in [
        ("file", "gitdir: ../real/.git\n", TakenFor::Repository),
        ("file-without-line-end", "gitdir: ../real/.git", TakenFor::Repository),
        ("file-with-crlf", "gitdir: ../real/.git\r\n", TakenFor::Repository),
        ("file-to-nothing", "gitdir: ../nothing\n", TakenFor::Broken),
        ("file-to-empty", "gitdir: ../empty/.git\n", TakenFor::Broken),
        ("file-to-file", "gitdir: ../file/.git\n", TakenFor::Broken),
        ("file-without-space", "gitdir:../real/.git\n", TakenFor::Broken),
        ("file-without-path", "gitdir: \n", TakenFor::Broken),
        ("file-text", "text", TakenFor::Broken),
        ("file-empty", "", TakenFor::Broken),
    ] {
        copy.write(&format!("{name}/.git"), contents);
        created.push((name, expected));
    }
    for (name, target, expected) in [
        ("link", "../real/.git", TakenFor::Repository),
        ("link-to-file", "../file/.git", TakenFor::Repository),
        ("link-to-nothing", "nothing", TakenFor::Ordinary),
        ("link-to-itself", ".", TakenFor::Ordinary),
    ] {
        fs::create_dir(top.join(name)).expect("directory created");
        symlink(target, top.join(name).join(".git")).expect("symlink created");
        created.push((name, expected));
    }
    created
}

#[test]
fn an_inner_repository_is_one_that_git_would_use() {
    let copy = committed();
    copy.write(".gitignore", "*.log\n");
    copy.commit("ignore");
    let created = create_dot_gits(&copy);
    for (name, _) in &created {
        copy.write(&format!("{name}/kept"), "");
        copy.write(&format!("{name}/x.log"), "");
    }
    let found = Watched::new(&copy.top).differences("main");
    assert!(!found.iter().any(|path| path.ends_with("/.git")), "{found:?}");
    for (name, taken_for) in created {
        let args = ["ls-files", "--others", "--exclude-standard", "--", name];
        let listed = copy.git_ok(&args);
        let is_repository = listed == format!("{name}/");
        assert_eq!(is_repository, taken_for == TakenFor::Repository, "{name}: {listed}");
        assert!(found.contains(&format!("{name}/kept")), "{name}");
        assert_eq!(found.contains(&format!("{name}/x.log")), is_repository, "{name}");
    }
}

#[test]
fn a_root_belongs_to_the_repository_that_git_would_use() {
    let copy = committed();
    for (name, taken_for) in create_dot_gits(&copy) {
        if name == "bare" {
            // <llm-prose>
            // Git would use the bare repository here, which has no working copy to
            // compare.
            // </llm-prose>
            continue;
        }
        let root = copy.top.join(name).join("root");
        fs::create_dir(&root).expect("directory created");
        let head = run(&root, "git", &["rev-parse", "--show-toplevel", "HEAD"]);
        let found = Watched::new(&root).merge_base("HEAD");
        if taken_for == TakenFor::Broken {
            assert!(!head.status.success(), "{name}");
            let error = found.expect_err("Git doesn't work here either");
            assert!(matches!(error, ScmError::InvalidGitFile { .. }), "{name}: {error}");
            continue;
        }
        let head = String::from_utf8(head.stdout).expect("it is UTF-8");
        let (top, head) = head.trim_end().split_once('\n').expect("Git prints two lines");
        let is_repository = Path::new(top) == copy.top.join(name);
        assert_eq!(is_repository, taken_for == TakenFor::Repository, "{name}: {top}");
        let found = found.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(found.to_string(), head, "{name}");
    }
}

#[test]
fn a_git_file_that_names_no_repository_is_explained() {
    let copy = committed();
    copy.write("moved/.git", "gitdir: ../gone\n");
    let error = Watched::new(&copy.top.join("moved")).merge_base("main");
    let top = copy.top.display();
    let expected = format!(
        "the file {top}/moved/.git should name a Git repository, but {top}/moved/../gone isn't \
         a Git repository. Git doesn't work in this directory until the file is repaired or \
         removed"
    );
    assert_eq!(error.expect_err("Git can't work here").to_string(), expected);
}

#[test]
fn a_jj_repository_inside_of_another_is_listed_without_its_store() {
    let copy = committed();
    copy.write("nested/.jj/repo/store/type", "git");
    copy.write("nested/file", "");
    copy.write("second/.jj/repo", "../../nested/.jj/repo");
    copy.write("second/file", "");
    let expected = ["nested", "nested/file", "second", "second/file"];
    for hidden in [None, Some("nested/.jj/repo"), Some("nested/.jj")] {
        let watched = Watched::hiding(&copy.top, hidden);
        assert_eq!(watched.differences("main"), expected, "{hidden:?}");
    }
}

#[test]
fn a_jj_directory_that_cant_be_read_counts_as_a_repository() {
    if geteuid().is_root() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let copy = committed();
    copy.write(".gitignore", "*.log\n/ignored/\n");
    copy.commit("ignore");
    let dirs = ["ignored", "inner", "second"];
    for dir in dirs {
        copy.write(&format!("{dir}/.jj/a"), "");
        copy.write(&format!("{dir}/x.log"), "");
        set_mode(&copy.top.join(dir).join(".jj"), 0o000);
    }
    for hidden in [None, Some("inner/.jj")] {
        let watched = Watched::hiding(&copy.top, hidden);
        let commit = watched.merge_base("main").expect("there is a merge base");
        let compared = watched.compare(&commit).expect("the tree is there");
        let expected = ["inner", "inner/x.log", "second", "second/x.log"];
        let expected = expected.map(|name| (path(name), None));
        assert_eq!(found(&compared), expected.into(), "{hidden:?}");
        let [warning] = compared.warnings.as_slice() else {
            panic!("there is one warning: {:?}", compared.warnings);
        };
        assert!(warning.contains("Number of directories: 3."), "{warning}");
        assert!(warning.contains("/.jj/repo: Permission denied"), "{warning}");
    }
    for dir in dirs {
        set_mode(&copy.top.join(dir).join(".jj"), 0o755);
    }
    let watched = Watched::new(&copy.top);
    assert!(watched.differences("main").contains(&"inner/.jj/a".to_owned()));
}

// <llm-prose>
// Without search permission on a directory, its entry names can be read, but their
// metadata can't.
// </llm-prose>
#[test]
fn a_jj_directory_without_metadata_counts_as_a_repository() {
    if geteuid().is_root() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let copy = committed();
    copy.write("inner/.jj/a", "");
    let inner = copy.top.join("inner");
    set_mode(&inner, 0o444);
    let watched = Watched::new(&copy.top);
    let commit = watched.merge_base("main").expect("there is a merge base");
    let compared = watched.compare(&commit);
    set_mode(&inner, 0o755);
    let compared = compared.expect("the tree is there");
    assert_eq!(found(&compared), [(path("inner"), None)].into());
    let [warning] = compared.warnings.as_slice() else {
        panic!("there is one warning: {:?}", compared.warnings);
    };
    assert!(warning.contains("Number of directories: 1."), "{warning}");
}

#[test]
fn a_hidden_path_doesnt_make_a_repository() {
    let copy = committed();
    copy.write("fixtures/.jj/a", "a");
    let expected = ["fixtures", "fixtures/.jj", "fixtures/.jj/a"];
    let watched = Watched::hiding(&copy.top, Some("fixtures/.jj/repo"));
    assert_eq!(watched.differences("main"), expected);
}

#[test]
fn something_that_looks_like_a_jj_repository_is_listed() {
    let copy = committed();
    copy.write("real/.jj/repo/store/type", "git");
    copy.write("dot/repo", "text");
    copy.commit("before");
    symlink(".", copy.top.join("dot/.jj")).expect("symlink created");
    copy.write("file/.jj/repo", "text");
    copy.write("dir/.jj/repo/a", "a");
    fs::create_dir(copy.top.join("linked")).expect("directory created");
    symlink("../real/.jj", copy.top.join("linked/.jj")).expect("symlink created");
    let expected = [
        "dir/.jj",
        "dir/.jj/repo",
        "dir/.jj/repo/a",
        "dot/.jj",
        "file",
        "file/.jj",
        "file/.jj/repo",
        "linked",
        "linked/.jj",
    ];
    let watched = Watched::new(&copy.top);
    assert_eq!(watched.differences("HEAD"), expected);
    copy.git_ok(&["switch", "-q", "-c", "work"]);
    copy.commit("after");
    assert_eq!(watched.differences("main"), expected);
}

#[test]
fn a_root_with_an_ordinary_jj_belongs_to_the_repository_above_it() {
    let copy = committed();
    copy.write("fixtures/.jj/a", "a");
    copy.write("text/.jj/repo", "text");
    copy.write("dot/repo", "text");
    symlink(".", copy.top.join("dot/.jj")).expect("symlink created");
    for (dir, expected) in [
        ("fixtures", &[".jj", ".jj/a"][..]),
        ("text", &[".jj", ".jj/repo"]),
        ("dot", &[".jj", "repo"]),
    ] {
        let watched = Watched::new(&copy.top.join(dir));
        assert_eq!(watched.differences("main"), expected, "{dir}");
    }
}

#[test]
fn an_inner_repository_can_be_hidden() {
    let copy = committed();
    copy.write(".gitignore", "*.log\n");
    copy.commit("ignore");
    copy.write("nested/x.log", "");
    run_ok(&copy.top.join("nested"), "git", &["init", "-q"]);
    let watched = Watched::hiding(&copy.top, Some("nested/.git"));
    assert_eq!(watched.differences("main"), ["nested", "nested/x.log"]);
}

#[test]
fn a_commit_can_be_named_by_its_message() {
    let copy = committed();
    let first = copy.git_ok(&["rev-parse", "HEAD"]);
    copy.write("a", "changed");
    copy.commit("two");
    copy.git_ok(&["tag", "-a", "-m", "a tag", "tagged", &first]);
    let watched = Watched::new(&copy.top);
    for name in [":/one", "HEAD^{/one}", "tagged", "main~1"] {
        let found = watched.merge_base(name).expect("there is a merge base");
        assert_eq!(found.to_string(), first, "{name}");
    }
}

#[test]
fn an_ignored_file_with_another_spelling_of_a_committed_name_is_listed() {
    let copy = committed();
    copy.write("File.log", "");
    copy.commit("log");
    copy.write(".gitignore", "*.log\n");
    fs::rename(copy.top.join("File.log"), copy.top.join("file.log"))
        .expect("file renamed");
    copy.write("other.log", "");
    let expected = [".gitignore", "File.log", "file.log"];
    assert_eq!(Watched::new(&copy.top).differences("main"), expected);
}

#[test]
fn a_submodule_without_a_repository_counts_as_an_empty_directory() {
    let inner = committed();
    let copy = committed();
    add_submodule(&copy, &inner.top, "sub");
    copy.commit("with a submodule");
    copy.git_ok(&["submodule", "--quiet", "deinit", "--all"]);
    let watched = Watched::new(&copy.top);
    assert_eq!(watched.differences("main"), Vec::<String>::new());
}

#[test]
fn files_left_in_a_submodule_are_all_listed() {
    let inner = committed();
    let copy = committed();
    copy.write(".gitignore", "*.log\n!kept.log\n");
    add_submodule(&copy, &inner.top, "sub");
    copy.commit("with a submodule");
    copy.git_ok(&["submodule", "--quiet", "deinit", "--all"]);
    for name in ["a.log", "kept.log", "sub/dir/deep", "sub/x.log", "x.log", "y"] {
        copy.write(name, "");
    }
    let watched = Watched::new(&copy.top);
    let commit = watched.merge_base("main").expect("there is a merge base");
    let compared = watched.compare(&commit).expect("the tree is there");
    let differences = compared.differences.iter().map(|(path, _)| path.to_string());
    let expected = ["kept.log", "sub/dir", "sub/dir/deep", "sub/x.log", "y"];
    assert_eq!(differences.collect::<Vec<_>>(), expected);
    assert_eq!(compared.warnings, Vec::<String>::new());
}

// <llm-prose>
// Because `dir` became a symlink after the snapshot, `git check-ignore` stops at
// `dir/new` before reaching `x.log`, so we fall back to listing all ignored files.
// </llm-prose>
#[test]
fn a_directory_that_becomes_a_symlink_gives_a_warning() {
    let copy = committed();
    copy.write(".gitignore", "*.log\n");
    copy.commit("ignore");
    for name in ["a.log", "dir/new", "x.log"] {
        copy.write(name, "");
    }
    let watched = Watched::new(&copy.top);
    let commit = watched.merge_base("main").expect("there is a merge base");
    watched.sync();
    let view = watched.view();
    fs::rename(copy.top.join("dir"), copy.top.join("moved")).expect("directory renamed");
    symlink("moved", copy.top.join("dir")).expect("symlink created");
    let compared = watched.compare_view(view, &commit).expect("the tree is there");
    let listed =
        |name| compared.differences.iter().any(|(found, _)| *found == path(name));
    assert_eq!(["a.log", "dir/new", "x.log"].map(listed), [true, true, true]);
    let [warning] = compared.warnings.as_slice() else {
        panic!("there is one warning: {:?}", compared.warnings);
    };
    assert!(warning.contains("is beyond a symbolic link"), "{warning}");
}

#[test]
fn a_file_that_is_tracked_inside_an_ignored_repository_is_listed() {
    let copy = committed();
    copy.write(".gitignore", "/inner/\n");
    copy.commit("ignore");
    copy.write("inner/tracked", "");
    copy.write("inner/other", "");
    copy.git_ok(&["add", "-f", "inner/tracked"]);
    run_ok(&copy.top.join("inner"), "git", &["init", "-q"]);
    let found = Watched::new(&copy.top).differences("main");
    assert!(found.contains(&"inner/tracked".to_owned()), "{found:?}");
}

const IN_A_HOOK: &str = "WATCHGOOSE_TEST_IN_A_HOOK";

#[expect(clippy::disallowed_methods, reason = "this isn't Git")]
#[test]
fn the_tests_leave_the_repository_of_a_hook_alone() {
    if env::var_os(IN_A_HOOK).is_some() {
        WorkingCopy::git().commit("one");
        return;
    }
    let other = WorkingCopy::git();
    let commit = other.commit("one");
    let program = env::current_exe().expect("the test has a path");
    let again = Command::new(program)
        .args(["--exact", "--nocapture"])
        .arg("git::the_tests_leave_the_repository_of_a_hook_alone")
        .env(IN_A_HOOK, "1")
        .env("GIT_DIR", other.top.join(".git"))
        .output()
        .expect("the test runs");
    let stdout = String::from_utf8_lossy(&again.stdout);
    let stderr = String::from_utf8_lossy(&again.stderr);
    assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
    assert_eq!(other.git_ok(&["rev-parse", "HEAD"]), commit);
}
