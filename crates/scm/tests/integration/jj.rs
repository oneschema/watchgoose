// SPDX-License-Identifier: MPL-2.0

use crate::helpers::{Watched, WorkingCopy, run, run_ok};
use std::{env, fs, os::unix::fs::symlink};
use watchgoose_scm::ScmError;

fn is_skipped() -> bool {
    let is_skipped = env::var_os("WATCHGOOSE_SKIP_JJ").is_some();
    if is_skipped {
        println!("skipped: WATCHGOOSE_SKIP_JJ is set");
    }
    is_skipped
}

fn jj(copy: &WorkingCopy, args: &[&str]) -> String {
    let config = ["--config=user.name=Test", "--config=user.email=test@example.com"];
    let output = run_ok(&copy.top, "jj", &[&config[..], args].concat());
    String::from_utf8(output).expect("it is UTF-8").trim_end().to_owned()
}

fn repository(colocation: &str) -> WorkingCopy {
    let copy = WorkingCopy::empty();
    jj(&copy, &["git", "init", colocation]);
    copy.write("a", "a");
    copy.write("dir/b", "b");
    copy.write(".gitignore", "*.log\n");
    jj(&copy, &["commit", "-m", "one"]);
    jj(&copy, &["bookmark", "create", "main", "-r=@-"]);
    copy
}

#[test]
fn both_kinds_of_repositories_work() {
    if is_skipped() {
        return;
    }
    for colocation in ["--colocate", "--no-colocate"] {
        let copy = repository(colocation);
        copy.write("a", "changed");
        copy.write("new", "");
        copy.write("x.log", "");
        copy.remove("dir/b");
        let watched = Watched::new(&copy.top);
        let expected = ["a", "dir", "dir/b", "new"];
        fs::remove_dir(copy.top.join("dir")).expect("directory removed");
        for name in ["main", "description(exact:\"one\\n\")"] {
            assert_eq!(watched.differences(name), expected, "{colocation} {name}");
        }
        for (name, expected) in [
            ("nothing", "no commit is called `nothing`"),
            ("main|@", "`main|@` stands for more than one commit"),
            ("none()", "no commit is called `none()`"),
        ] {
            let error = watched.merge_base(name).expect_err("this isn't one commit");
            assert!(error.to_string().contains(expected), "{error}");
        }
    }
}

#[test]
fn comparing_leaves_the_operation_log_alone() {
    if is_skipped() {
        return;
    }
    let copy = repository("--no-colocate");
    copy.write("a", "changed");
    let operations = || {
        let args = ["op", "log", "--ignore-working-copy", "--no-graph", "-T=id"];
        run(&copy.top, "jj", &args).stdout
    };
    let before = operations();
    assert_eq!(Watched::new(&copy.top).differences("main"), ["a"]);
    assert_eq!(operations(), before);
}

#[test]
fn a_file_that_jj_tracks_is_listed_although_it_is_ignored() {
    if is_skipped() {
        return;
    }
    let copy = repository("--no-colocate");
    copy.write("x.log", "");
    copy.write("y.log", "");
    jj(&copy, &["file", "track", "--include-ignored", "x.log"]);
    // <llm-prose>
    // `jj file track` doesn't add the file to the working-copy commit yet. The next jj
    // snapshot does.
    // </llm-prose>
    jj(&copy, &["status"]);
    assert_eq!(Watched::new(&copy.top).differences("main"), ["x.log"]);
}

#[test]
fn a_merge_base_with_conflicts_is_an_error() {
    if is_skipped() {
        return;
    }
    let copy = repository("--colocate");
    copy.write("a", "one side");
    jj(&copy, &["commit", "-m", "left"]);
    jj(&copy, &["new", "main", "-m", "right"]);
    copy.write("a", "other side");
    jj(&copy, &["new", "description(substring:left)", "@", "-m", "merge"]);
    jj(&copy, &["new"]);
    let watched = Watched::new(&copy.top);
    let commit = watched.merge_base("description(substring:merge)");
    let commit = commit.expect("it is an ancestor");
    let error = watched.compare(&commit);
    let error = error.expect_err("the merge has conflicts");
    assert!(matches!(error, ScmError::Conflicted(_)), "{error}");
}

#[test]
fn a_bookmark_means_what_jj_says() {
    if is_skipped() {
        return;
    }
    let copy = repository("--no-colocate");
    // <llm-prose>
    // This puts `main` in Git's store, where it stays at this commit after jj moves the
    // bookmark below.
    // </llm-prose>
    jj(&copy, &["git", "export"]);
    copy.write("a", "changed");
    jj(&copy, &["commit", "-m", "two"]);
    jj(&copy, &["bookmark", "set", "main", "-r=@-"]);
    let expected = jj(&copy, &["log", "--no-graph", "-r=main", "-T=commit_id"]);
    let watched = Watched::new(&copy.top);
    let found = watched.merge_base("main").expect("there is a merge base");
    assert_eq!(found.to_string(), expected);
    assert_eq!(watched.differences("main"), Vec::<String>::new());
}

#[test]
fn the_working_copy_commit_is_the_one_of_jj() {
    if is_skipped() {
        return;
    }
    for colocation in ["--colocate", "--no-colocate"] {
        let copy = repository(colocation);
        copy.write("a", "changed");
        jj(&copy, &["status"]);
        copy.write("dir/b", "changed");
        let watched = Watched::new(&copy.top);
        assert_eq!(watched.differences("@"), ["dir/b"], "{colocation}");
        assert_eq!(watched.differences("@-"), ["a", "dir/b"], "{colocation}");
    }
}

#[test]
fn a_name_goes_to_git_only_if_jj_doesnt_know_it() {
    if is_skipped() {
        return;
    }
    let copy = repository("--colocate");
    copy.write("a", "changed");
    jj(&copy, &["commit", "-m", "two"]);
    run_ok(&copy.top, "git", &["branch", "only-in-git", "HEAD"]);
    run_ok(&copy.top, "git", &["branch", "--force", "main", "HEAD"]);
    let watched = Watched::new(&copy.top);
    assert_eq!(watched.differences("main"), ["a"], "jj hasn't imported the branch yet");
    for name in ["only-in-git", "HEAD"] {
        assert_eq!(watched.differences(name), Vec::<String>::new(), "{name}");
    }
    jj(&copy, &["git", "import"]);
    assert_eq!(watched.differences("main"), Vec::<String>::new());
}

#[test]
fn git_isnt_asked_about_a_bookmark_with_a_conflict() {
    if is_skipped() {
        return;
    }
    let copy = repository("--colocate");
    let latest = ["op", "log", "--no-graph", "--limit=1", "-T=id"];
    let earlier = jj(&copy, &latest);
    jj(&copy, &["bookmark", "set", "main", "-r=@", "--allow-backwards"]);
    let at_earlier = format!("--at-operation={earlier}");
    jj(
        &copy,
        &[&at_earlier, "bookmark", "set", "main", "-r=root()", "--allow-backwards"],
    );
    jj(&copy, &["status"]);
    let error =
        Watched::new(&copy.top).merge_base("main").expect_err("it has a conflict");
    assert!(error.to_string().contains("`main` is conflicted"), "{error}");
}

#[test]
fn a_revset_can_be_in_the_second_parent_of_the_working_copy() {
    if is_skipped() {
        return;
    }
    let copy = repository("--colocate");
    copy.write("left", "");
    jj(&copy, &["commit", "-m", "left"]);
    jj(&copy, &["new", "main", "-m", "right"]);
    copy.write("right", "");
    jj(&copy, &["new", "description(substring:left)", "@"]);
    let watched = Watched::new(&copy.top);
    let right = "description(substring:right)";
    let expected = jj(&copy, &["log", "--no-graph", "-r", right, "-T=commit_id"]);
    let found = watched.merge_base(right).expect("it is an ancestor");
    assert_eq!(found.to_string(), expected);
    assert_eq!(watched.differences(right), ["left"]);
}

#[test]
fn a_jj_repository_inside_of_a_git_repository_is_listed() {
    if is_skipped() {
        return;
    }
    let copy = WorkingCopy::git();
    copy.write(".gitignore", "*.log\n");
    copy.commit("ignore");
    copy.write("inner/x.log", "");
    run_ok(&copy.top.join("inner"), "jj", &["git", "init", "--no-colocate"]);
    let watched = Watched::new(&copy.top);
    assert_eq!(watched.differences("main"), ["inner", "inner/x.log"]);
}

#[test]
fn every_kind_of_workspace_is_found() {
    if is_skipped() {
        return;
    }
    let copy = repository("--no-colocate");
    let dir = tempfile::tempdir().expect("directory created");
    let second = dir.path().join("second");
    let second_path = second.to_str().expect("the path is UTF-8");
    jj(&copy, &["workspace", "add", "--revision=main", second_path]);
    let linked = dir.path().join("linked");
    fs::create_dir(&linked).expect("directory created");
    symlink(copy.top.join(".jj"), linked.join(".jj")).expect("symlink created");
    for top in [&copy.top, &second, &linked] {
        let found = Watched::new(top).merge_base("main");
        found.unwrap_or_else(|error| panic!("{}: {error}", top.display()));
    }
}

#[test]
fn an_ordinary_file_doesnt_look_like_a_conflict() {
    if is_skipped() {
        return;
    }
    let copy = repository("--colocate");
    copy.write(".jjconflict-notes", "");
    jj(&copy, &["commit", "-m", "notes"]);
    jj(&copy, &["bookmark", "set", "main", "-r=@-"]);
    copy.write("a", "changed");
    assert_eq!(Watched::new(&copy.top).differences("main"), ["a"]);
}

#[test]
fn a_tracked_file_in_a_directory_named_like_a_conflict_is_listed() {
    if is_skipped() {
        return;
    }
    let copy = repository("--no-colocate");
    let name = ".jjconflict-fixture/x.log";
    copy.write(name, "");
    jj(&copy, &["file", "track", "--include-ignored", name]);
    jj(&copy, &["status"]);
    let expected = [".jjconflict-fixture", name];
    assert_eq!(Watched::new(&copy.top).differences("main"), expected);
    jj(&copy, &["commit", "-m", "fixture"]);
    jj(&copy, &["bookmark", "set", "main", "-r=@-"]);
    copy.write("a", "changed");
    assert_eq!(Watched::new(&copy.top).differences("main"), ["a"]);
}

#[test]
fn a_tracked_file_with_a_conflict_is_listed() {
    if is_skipped() {
        return;
    }
    let copy = repository("--no-colocate");
    copy.write("x.log", "");
    jj(&copy, &["file", "track", "--include-ignored", "x.log"]);
    jj(&copy, &["commit", "-m", "added"]);
    copy.remove("x.log");
    jj(&copy, &["commit", "-m", "deleted"]);
    jj(&copy, &["new", "description(substring:added)", "-m", "changed"]);
    copy.write("x.log", "changed");
    jj(&copy, &["new", "description(substring:deleted)", "@"]);
    assert_eq!(Watched::new(&copy.top).differences("main"), ["x.log"]);
}
