// SPDX-License-Identifier: MPL-2.0

use super::imp::{HASH_OF_AND_AFTER, LinkedFile, files_since, has_error, listed};
use crate::{
    caller::Caller,
    clock::MergeBase,
    error::CommandError,
    query::{Audience, Freshness, Query},
    registry::testing::{TestRoot, block, git, write_unnoticed},
    root::{
        Root,
        comparisons::{BaseCommit, ComparisonRequest},
        evaluation::{Evaluation, Scope},
        time_limit::TimeLimit,
    },
    utf8::AcceptedStrings,
    value::{Value, object},
};
use std::{
    fs,
    future::ready,
    pin::pin,
    sync::{Arc, mpsc},
    time::Duration,
};
use tokio::{join, select, sync::oneshot};
use tokio_util::sync::CancellationToken;
use watchgoose_scm::{Comparison, Revision};

pub(super) fn repository_root() -> TestRoot {
    let test = TestRoot::new();
    let path = test.root.path();
    git(path, &["init", "-q", "-b", "main"]);
    for name in ["a", "b"] {
        fs::write(path.join(name), name).expect("file written");
    }
    git(path, &["add", "-A"]);
    git(path, &["commit", "-q", "-m", "one"]);
    block(test.root.sync_fully(None)).expect("the root can be read");
    test
}

pub(super) fn since_main() -> Value {
    let scm = Value::object([("mergebase-with", Value::text("main"))]);
    Value::object([("scm", scm)])
}

#[test]
fn a_contradiction_that_a_comparison_finds_is_reported() {
    let test = TestRoot::new();
    let root = &test.root;
    let linked = LinkedFile::new(root);
    git(root.path(), &["init", "-q", "-b", "main"]);
    git(root.path(), &["add", "file"]);
    git(root.path(), &["commit", "-q", "-m", "one"]);
    block(root.sync_fully(None)).expect("the root can be read");
    fs::write(&linked.link, "new contents").expect("file written");
    block(async { compare(root, main_branch(root).await).await.map(drop) })
        .expect("the comparison works");
    linked.assert_reported(root);
}

#[test]
fn a_change_after_a_comparison_is_in_the_next_answer() {
    let test = repository_root();
    let root = &test.root;
    let ask = |since: Value| {
        let query = files_since(since, "name");
        let output = block(root.query(&query, &Caller::internal()));
        output.expect("the comparison works")
    };
    let changed = root.clone();
    root.hooks().before_search = Some(Box::new(move || {
        fs::write(changed.path().join("late"), "").expect("file written");
        fs::remove_file(changed.path().join("a")).expect("file removed");
        block(changed.sync_fully(None)).expect("the root can be read");
    }));
    let first = ask(since_main());
    assert!(root.hooks().before_search.is_none());
    let clock = first.clock_value();
    assert_eq!(listed(first), Vec::<String>::new());
    let second = ask(clock);
    assert!(!second.is_fresh_instance);
    assert_eq!(listed(second), ["a", "late"]);
}

#[test]
fn only_the_clock_decides_if_an_answer_is_fresh() {
    let test = repository_root();
    let root = &test.root;
    let path = root.path();
    let sync = || block(root.sync_fully(None)).expect("the root can be read");
    let lost = write_unnoticed(root);
    git(path, &["add", "-A"]);
    git(path, &["commit", "-q", "-m", "two"]);
    sync();
    let forgotten = root.latest_clock();
    fs::remove_file(path.join("b")).expect("file removed");
    sync();
    block(root.forget_deleted(Duration::ZERO)).expect("the root is watched");
    fs::write(path.join("new"), "").expect("file written");
    sync();
    let valid = root.latest_clock();
    fs::write(path.join("late"), "").expect("file written");

    let ask = |query: &Arc<Query>| {
        let output = block(root.query(query, &Caller::internal()));
        output.expect("the query works")
    };
    let everything = listed(ask(&files_since(Value::text("c:0:0"), "name")));
    assert!(everything.contains(&"a".to_owned()), "{everything:?}");
    let commit = git(path, &["rev-parse", "HEAD"]);
    let clocks = [
        (None, true),
        (Some("c:0:0".to_owned()), true),
        (Some("c:1:2:3:4".to_owned()), true),
        (Some(lost.to_string()), true),
        (Some(forgotten.to_string()), true),
        (Some(valid.to_string()), false),
    ];
    for (clock, is_fresh) in clocks {
        for base in [None, Some("another"), Some(commit.as_str())] {
            for is_empty_if_fresh in [false, true] {
                let mut scm = object([("mergebase-with", Value::text("main"))]);
                scm.extend(base.map(|base| ("mergebase".to_owned(), Value::text(base))));
                let mut since = object([("scm", Value::Object(scm))]);
                let text = clock.clone().map(Value::text);
                since.extend(text.map(|clock| ("clock".to_owned(), clock)));
                let mut query = files_since(Value::Object(since), "name");
                Arc::make_mut(&mut query).empty_on_fresh_instance = is_empty_if_fresh;
                root.hooks().before_comparison = Some(Box::new(|| {}));
                let output = ask(&query);
                let has_compared = root.hooks().before_comparison.take().is_none();

                let has_base = base == Some(commit.as_str());
                let is_empty = is_fresh && is_empty_if_fresh;
                let expected = match (is_empty, has_base, is_fresh) {
                    (true, _, _) => Vec::new(),
                    (false, false, _) => ["b", "late", "new"].map(str::to_owned).into(),
                    (false, true, true) => everything.clone(),
                    (false, true, false) => vec!["late".to_owned()],
                };
                let case = format!("{clock:?}, {base:?}, {is_empty_if_fresh}");
                assert_eq!(output.is_fresh_instance, is_fresh, "{case}");
                assert_eq!(has_compared, !has_base && !is_empty, "{case}");
                let checked = output.merge_base.clone().expect("Git works");
                assert_eq!(checked.base.commit.as_ref(), Some(&commit), "{case}");
                assert_eq!(listed(output), expected, "{case}");
            }
        }
    }
}

// <llm-prose>
// Buck2 sends these queries after a daemon restart. No file differs from the merge base
// now, but Buck2 may have seen one that did, so it has to be told it can't rely on what
// it knows.
// </llm-prose>
#[test]
fn a_fresh_answer_says_so_although_no_file_differs() {
    let test = repository_root();
    let root = &test.root;
    let commit = git(root.path(), &["rev-parse", "HEAD"]);
    for base in [Some(commit), None] {
        let has_base = base.is_some();
        let mut scm = object([("mergebase-with", Value::text("main"))]);
        scm.extend(base.map(|base| ("mergebase".to_owned(), Value::text(base))));
        let clock = Value::text("c:1:2:3:4");
        let since = Value::object([("clock", clock), ("scm", Value::Object(scm))]);
        let output = block(root.query(&files_since(since, "name"), &Caller::internal()));
        let output = output.expect("the comparison works");
        assert!(output.is_fresh_instance);
        assert_eq!(listed(output).is_empty(), !has_base);
    }
}

#[test]
fn an_answer_names_the_merge_base_that_was_compared() {
    let test = repository_root();
    let root = &test.root;
    let path = root.path().to_owned();
    let first_base = git(&path, &["rev-parse", "HEAD"]);
    git(&path, &["switch", "-q", "-c", "work"]);
    fs::write(path.join("committed"), "").expect("file written");
    git(&path, &["add", "-A"]);
    git(&path, &["commit", "-q", "-m", "two"]);
    let second_base = git(&path, &["rev-parse", "HEAD"]);
    fs::write(path.join("a"), "edited").expect("file written");
    let ask = |since: Value| {
        let query = files_since(since, "name");
        let output = block(root.query(&query, &Caller::internal()));
        let output = output.expect("the comparison works");
        let base = output.merge_base.clone().and_then(|checked| checked.base.commit);
        (output.clock_value(), base.expect("the answer has a base"), listed(output))
    };
    root.hooks().before_comparison = Some(Box::new(move || {
        git(&path, &["update-ref", "refs/heads/main", "work"]);
    }));
    let (clock, base, files) = ask(since_main());
    assert_eq!((base, files), (first_base, vec!["a".into(), "committed".into()]));
    let (clock, base, files) = ask(clock);
    assert_eq!((base, files), (second_base.clone(), vec!["a".into()]));
    let (_, base, files) = ask(clock);
    assert_eq!((base, files), (second_base, vec![]));
}

#[test]
fn a_file_that_changes_after_a_comparison_is_compared_again() {
    let test = repository_root();
    let root = &test.root;
    let path = root.path().join("a");
    fs::write(&path, "before").expect("file written");
    root.hooks().after_search =
        Some(Box::new(move || fs::write(path, "and after").expect("file written")));
    let query = files_since(since_main(), "content.sha1hex");
    let output = block(root.query(&query, &Caller::internal()));
    let output = output.expect("the comparison works");
    assert!(output.merge_base.is_some());
    let hash = Value::text(HASH_OF_AND_AFTER);
    assert_eq!(Value::from(output.files), Value::Array(vec![hash]));
}

#[test]
fn a_query_without_time_to_compare_again_returns_what_it_has() {
    let test = repository_root();
    let root = &test.root;
    let path = root.path().join("a");
    fs::write(&path, "before").expect("file written");
    block(root.sync_fully(None)).expect("the root can be read");
    let limit = TimeLimit::new(Duration::from_secs(60));
    let (release, released) = mpsc::channel::<()>();
    let searched = root.clone();
    root.hooks().after_search = Some(Box::new(move || {
        fs::write(path, "and after").expect("file written");
        searched.hooks().before_comparison = Some(Box::new(move || {
            limit.end();
            released.recv().expect_err("nothing is sent");
        }));
    }));
    let query = files_since(since_main(), "content.sha1hex");
    let with = Revision::new("main").expect("the name is valid");
    let output = block(root.answer_client(
        &query,
        Some(&MergeBase { with, commit: None }),
        Scope::Requested { cursor: None },
        root.snapshot_for_test(),
        Some(limit),
        &Caller::internal(),
    ));
    drop(release);
    assert!(limit.ended.is_cancelled(), "the second comparison starts");
    let files = Value::from(output.expect("there is an answer already").files);
    let [file] = files.as_array().expect("this is a list") else {
        panic!("there is one file: {files:?}");
    };
    assert!(has_error(file), "{file:?}");
}

#[test]
fn a_lookup_that_takes_too_long_says_what_it_waited_for() {
    let test = repository_root();
    let with = Revision::new("main").expect("the name is valid");
    let limit = Some(TimeLimit::new(Duration::ZERO));
    let caller = Caller::internal();
    let found = block(test.root.find_merge_base(&with, limit, &caller)).map(drop);
    let error = found.expect_err("Git needs some time").to_string();
    let expected = "Git or jj didn't find the merge base within 0 milliseconds";
    assert!(error.contains(expected), "{error}");
}

#[test]
fn a_query_that_compares_again_says_that_git_failed() {
    let test = repository_root();
    let root = &test.root;
    let path = root.path().to_owned();
    fs::write(path.join("a"), "before").expect("file written");
    root.hooks().after_search = Some(Box::new(move || {
        fs::write(path.join("a"), "and after").expect("file written");
        fs::write(path.join(".git/config"), "[broken").expect("file written");
    }));
    let query = files_since(since_main(), "content.sha1hex");
    let error = block(root.query(&query, &Caller::internal())).map(drop);
    let error = error.expect_err("Git can't compare again").to_string();
    assert!(error.contains("bad config line"), "{error}");
}

struct HeldComparison {
    started: oneshot::Receiver<()>,
    _release: mpsc::Sender<()>,
}

impl HeldComparison {
    fn new(root: &Root) -> Self {
        let (start, started) = oneshot::channel();
        let (release, released) = mpsc::channel::<()>();
        root.hooks().before_comparison = Some(Box::new(move || {
            let _ = start.send(());
            released.recv().expect_err("nothing is sent");
        }));
        Self { started, _release: release }
    }

    async fn abandoned(root: &Root, main: BaseCommit) -> Self {
        let mut held = Self::new(root);
        select! {
            _ = compare(root, main) => panic!("the comparison is held"),
            started = &mut held.started => started.expect("the comparison starts"),
        }
        held
    }
}

async fn main_branch(root: &Root) -> BaseCommit {
    let with = Revision::new("main").expect("the name is valid");
    let caller = Caller::internal();
    let found = root.find_merge_base(&with, None, &caller).await;
    found.expect("there is a merge base")
}

async fn compare(root: &Root, base: BaseCommit) -> Result<Comparison, CommandError> {
    let limit = Some(TimeLimit::new(Duration::from_secs(60)));
    let caller = Caller::internal();
    let compared = root.compare(root.snapshot_for_test(), base, limit, &caller).await?;
    Ok(compared.expect("a minute is enough"))
}

// <llm-prose>
// Even while a held sync keeps the library from stopping the watch, waiting queries must
// get their error.
// </llm-prose>
#[test]
fn waiting_queries_hear_that_the_watch_has_ended() {
    let test = repository_root();
    let root = &test.root;
    block(async {
        let main = main_branch(root).await;
        let held = HeldComparison::abandoned(root, main.clone()).await;
        let mut queries =
            pin!(async { join!(compare(root, main.clone()), compare(root, main)) });
        select! {
            biased;
            _ = &mut queries => panic!("the first comparison is held"),
            () = ready(()) => assert_eq!(root.comparison_room.available_permits(), 0),
        }
        let held_syncs = root.hold_syncs();
        fs::write(root.path().join("wakes the library"), "").expect("file written");
        held_syncs.wait_for_sync();
        let mut end = pin!(test.registry.end_watch(root, "enough"));
        let (first, second) = select! {
            _ = &mut end => panic!("the library is busy"),
            results = queries => results,
        };
        for result in [first, second] {
            assert_eq!(result.map(drop), Err(CommandError::query_exec("enough")));
        }
        drop((held_syncs, held));
        assert_eq!(end.await, Ok(true));
    });
}

#[test]
fn a_comparison_that_takes_too_long_says_what_the_cause_can_be() {
    let test = repository_root();
    let main = block(main_branch(&test.root));
    let _held = HeldComparison::new(&test.root);
    let evaluation = Evaluation {
        root: test.root.clone(),
        query: files_since(since_main(), "name"),
        audience: Audience::Client,
        scope: Scope::Requested { cursor: None },
        caller: Caller::internal(),
    };
    let limit = TimeLimit::new(Duration::from_millis(50));
    let snapshot = test.root.snapshot_for_test();
    let error = block(evaluation.answer(snapshot, Some(main), Some(limit))).map(drop);
    let expected = "the working copy wasn't compared with the merge base within 50 \
                    milliseconds. This comparison or an earlier one may still be running, \
                    so try again later";
    assert_eq!(error, Err(CommandError::source_control(expected)));
}

// <llm-prose>
// On a busy machine, the timeout can expire before the comparison. Each step has its own
// error message, but they all name the same timeout.
// </llm-prose>
#[test]
fn a_query_gets_no_more_time_than_its_client_allows() {
    let test = repository_root();
    let _held = HeldComparison::new(&test.root);
    let mut query = files_since(since_main(), "name");
    Arc::make_mut(&mut query).freshness = Freshness::Within(Duration::from_secs(1));
    let error = block(test.root.query(&query, &Caller::internal())).map(drop);
    let error = error.expect_err("the comparison is held").to_string();
    assert!(error.contains("within 1000 milliseconds"), "{error}");
}

#[test]
fn a_comparison_that_panics_doesnt_leave_queries_waiting() {
    let test = repository_root();
    let root = &test.root;
    root.hooks().before_comparison = Some(Box::new(|| panic!("this is a test")));
    let compared = block(async { compare(root, main_branch(root).await).await });
    compared.map(drop).expect_err("the root has crashed");
}

// <llm-prose>
// Both comparisons use the same view even though `a` changes on disk before the second
// one. The second comparison finds zero differences only if it reuses the hash from the
// first.
// </llm-prose>
#[test]
fn a_comparison_uses_the_hashes_of_one_whose_query_has_ended() {
    let test = repository_root();
    let root = &test.root;
    let held_syncs = root.hold_syncs();
    fs::write(root.path().join("wakes the library"), "").expect("file written");
    held_syncs.wait_for_sync();
    let compared = block(async {
        let main = main_branch(root).await;
        let held = HeldComparison::abandoned(root, main.clone()).await;
        let path = root.path().join("a");
        root.hooks().before_comparison = Some(Box::new(move || {
            fs::write(path, "changed").expect("file written");
        }));
        drop(held);
        compare(root, main).await
    });
    let compared = compared.expect("the comparison works");
    assert_eq!(compared.differences.iter().count(), 0);
    assert!(root.hooks().before_comparison.is_none());
    drop(held_syncs);
}

// <llm-prose>
// The first comparison after the held one reinstalls `before_comparison`. Another
// comparison would consume it, so it stays set at the end only if a single comparison
// ran.
// </llm-prose>
#[test]
fn a_comparison_doesnt_start_if_its_query_has_ended() {
    let test = repository_root();
    let root = &test.root;
    block(async {
        let main = main_branch(root).await;
        let held = HeldComparison::abandoned(root, main.clone()).await;
        select! {
            biased;
            _ = compare(root, main.clone()) => panic!("the first comparison is held"),
            () = ready(()) => assert_eq!(root.comparison_room.available_permits(), 0),
        }
        let compared = root.clone();
        root.hooks().before_comparison = Some(Box::new(move || {
            compared.hooks().before_comparison = Some(Box::new(|| {}));
        }));
        drop(held);
        compare(root, main).await.expect("the comparison works");
    });
    assert!(root.hooks().before_comparison.is_some(), "only one comparison starts");
}

#[test]
fn a_query_that_is_over_asks_for_no_comparison() {
    let test = repository_root();
    let root = &test.root;
    block(async {
        let main = main_branch(root).await;
        let _held = HeldComparison::abandoned(root, main.clone()).await;
        let gone = CancellationToken::new();
        gone.cancel();
        let left = Caller::client(gone, AcceptedStrings::Any);
        let error = Err(CommandError::query_exec("the client has left"));
        for (caller, timeout, expected) in [
            (Caller::internal(), Duration::ZERO, Ok(None)),
            (left, Duration::from_secs(60), error),
        ] {
            let limit = Some(TimeLimit::new(timeout));
            let compared = root
                .compare(root.snapshot_for_test(), main.clone(), limit, &caller)
                .await;
            assert_eq!(compared.map(|compared| compared.map(drop)), expected);
            assert_eq!(
                root.comparison_room.available_permits(),
                1,
                "nothing is in the queue"
            );
        }
    });
}

#[test]
fn a_comparison_doesnt_start_after_its_time_limit() {
    let test = repository_root();
    let root = &test.root;
    root.hooks().before_comparison = Some(Box::new(|| {}));
    block(async {
        let base = main_branch(root).await;
        let (reply, result) = oneshot::channel();
        let room = root.comparison_room.clone().acquire_owned().await;
        let request = ComparisonRequest {
            snapshot: root.snapshot_for_test(),
            base,
            limit: TimeLimit::new(Duration::ZERO),
            reply,
            room: room.expect("the semaphore is never closed"),
        };
        root.comparisons.send(request).expect("the root is watched");
        result.await.map(drop).expect_err("the request is dropped");
    });
    assert!(root.hooks().before_comparison.is_some(), "no comparison starts");
}

#[test]
fn a_result_from_after_the_time_limit_doesnt_count() {
    let limit = TimeLimit::new(Duration::from_secs(60));
    let caller = Caller::internal();
    assert_eq!(block(limit.run(async { "in time" }, &caller)), Ok(Some("in time")));
    let late = async { limit.end() };
    assert_eq!(block(limit.run(late, &caller)), Ok(None));
}
