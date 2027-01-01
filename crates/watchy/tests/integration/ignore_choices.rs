// SPDX-License-Identifier: MPL-2.0

use crate::ignore::{config_file, listed, project};
use std::fs;
use watchy::{
    Error, HiddenPaths, Ignore, IgnoreRule, IgnoreRules, IgnoreSource, IgnoredPart,
    LocalWatchy, RelPath, Visibility, WatchOptions,
};

const EVERYTHING: [&str; 15] = [
    ".",
    ".git",
    ".git/index.lock",
    ".git/objects",
    ".git/objects/ab",
    ".git/objects/ab/c",
    ".jj",
    ".jj/repo",
    ".jj/repo/store",
    "src",
    "src/.git",
    "src/.git/objects",
    "src/.git/objects/ab",
    "target",
    "target/debug",
];

fn ignoring(ignore: Ignore) -> WatchOptions {
    WatchOptions { ignore, ..WatchOptions::default() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_program_can_choose_what_to_ignore() {
    let dir = project(Some("no"));
    let mut everything = EVERYTHING.to_vec();
    everything.push(".watchmanconfig");
    everything.sort_unstable();
    let options = ignoring(Ignore::Nothing);
    let root =
        LocalWatchy::new().watch_with(dir.path(), options).await.expect("root watched");
    assert_eq!(listed(&root.clone().into()).await, everything);
    assert_eq!(root.ignore_rules(), Some(&IgnoreRules(Vec::new())));

    let rules = IgnoreRules(vec![IgnoreRule {
        directory: RelPath::new(b".git").expect("path is valid"),
        part: IgnoredPart::Directory,
        source: IgnoreSource::Program,
    }]);
    let options = ignoring(Ignore::Rules(rules.clone()));
    let root =
        LocalWatchy::new().watch_with(dir.path(), options).await.expect("root watched");
    let without_git = everything.iter().filter(|path| !path.starts_with(".git"));
    assert_eq!(
        listed(&root.clone().into()).await,
        without_git.copied().collect::<Vec<_>>()
    );
    assert_eq!(root.ignore_rules(), Some(&rules));

    let only_root = HiddenPaths::new(|path| {
        if path.is_root() { Visibility::ContentsHidden } else { Visibility::Reported }
    });
    let options = ignoring(Ignore::Function(only_root));
    let root =
        LocalWatchy::new().watch_with(dir.path(), options).await.expect("root watched");
    assert_eq!(listed(&root.clone().into()).await, ["."]);
    assert_eq!(root.ignore_rules(), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_directory_is_only_watched_with_one_choice() {
    let dir = project(None);
    let watchy = LocalWatchy::new();
    let first = watchy.watch(dir.path()).await.expect("root watched");
    let resolved = first.path().to_owned();
    let no_rules = || Ignore::Rules(IgnoreRules(Vec::new()));
    let function = || Ignore::Function(HiddenPaths::new(|_| Visibility::Reported));
    let conflict = Error::WatchedWithOtherRules { root: resolved.clone() };
    let equal_rules = first.ignore_rules().expect("the project has rules").clone();
    for other in [Ignore::Nothing, no_rules(), function(), Ignore::Rules(equal_rules)] {
        let error = watchy.watch_with(dir.path(), ignoring(other)).await;
        assert_eq!(error.expect_err("the choices differ"), conflict);
    }
    let other_watchy = LocalWatchy::new();
    let options = ignoring(Ignore::Nothing);
    let everything = other_watchy.watch_with(dir.path(), options).await;
    assert_eq!(listed(&everything.expect("root watched").into()).await, EVERYTHING);

    fs::write(config_file(dir.path()), "no").expect("file written");
    watchy.watch(dir.path()).await.expect("the directory is watched already");

    first.unwatch().await.expect("root is watched");
    let error = watchy.watch(dir.path()).await.expect_err("the file is invalid");
    let expected = Error::CantWatch {
        path: resolved.clone(),
        reason: format!(
            "failed to parse json from {}: expected ident at line 1 column 2",
            config_file(&resolved).display()
        ),
        error: None,
    };
    assert_eq!(error, expected);
    let vcs = r#"{"ignore_vcs": ".git"}"#;
    fs::write(config_file(dir.path()), vcs).expect("file written");
    let error = watchy.watch(dir.path()).await.expect_err("the setting is invalid");
    let expected = Error::CantWatch {
        path: resolved.clone(),
        reason: format!(
            "in {}, ignore_vcs must be an array of strings",
            config_file(&resolved).display()
        ),
        error: None,
    };
    assert_eq!(error, expected);

    let same_function = function();
    for (choice, same, other) in [
        (Ignore::Nothing, no_rules(), Ignore::Project),
        (same_function.clone(), same_function, function()),
    ] {
        let watch = async |ignore| watchy.watch_with(dir.path(), ignoring(ignore)).await;
        let root = watch(choice).await.expect("the file isn't read");
        watch(same).await.expect("this is the same choice");
        assert_eq!(watch(other).await.expect_err("the choices differ"), conflict);
        root.unwatch().await.expect("root is watched");
    }
}
