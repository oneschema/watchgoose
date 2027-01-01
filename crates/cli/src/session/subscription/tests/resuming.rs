// SPDX-License-Identifier: MPL-2.0

use crate::{
    registry::testing::block,
    session::testing::{TestSession, assert_files, fold},
    states::StateId,
    value::{Object, Value, object},
};
use gander::view::Tick;
use hegel::{TestCase, generators as gs};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    slice,
};

const NAMES: [&str; 2] = ["a", "b"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Content {
    Gone,
    Small,
    Large,
    Dir,
}

#[derive(Clone, Copy, Debug)]
enum Filter {
    LargerThanTen,
    Files,
    Dirs,
}

impl Filter {
    fn expression(self) -> Value {
        let size = ["size", "gt"].map(Value::text).into_iter().chain([Value::Int(10)]);
        let is_file = Value::Array(["type", "f"].map(Value::text).to_vec());
        match self {
            Self::LargerThanTen => Value::Array(vec![
                Value::text("allof"),
                is_file,
                Value::Array(size.collect()),
            ]),
            Self::Files => is_file,
            Self::Dirs => Value::Array(["type", "d"].map(Value::text).to_vec()),
        }
    }

    fn matches(self, content: Content) -> bool {
        match (self, content) {
            (_, Content::Gone) => false,
            (Self::LargerThanTen, content) => content == Content::Large,
            (Self::Files, content) => content != Content::Dir,
            (Self::Dirs, content) => content == Content::Dir,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Set(&'static str, Content),
    Flash(&'static str, Content),
    ForgetDeleted,
    Deliver,
    ToggleDeferring,
    ToggleDropping,
}

#[hegel::composite]
fn changes(tc: &TestCase) -> Change {
    let name = gs::sampled_from(NAMES.to_vec());
    let content = gs::sampled_from(vec![
        Content::Gone,
        Content::Small,
        Content::Large,
        Content::Dir,
    ]);
    match tc.draw(gs::integers::<u8>().max_value(12)) {
        0..=4 => Change::Set(tc.draw(name), tc.draw(content)),
        5 => Change::Flash(tc.draw(name), tc.draw(content)),
        6 => Change::ForgetDeleted,
        7..=9 => Change::Deliver,
        10 => Change::ToggleDeferring,
        _ => Change::ToggleDropping,
    }
}

struct LastChange {
    content: Content,
    tick: Tick,
    is_dropped: bool,
}

struct ReceivedList {
    files: BTreeSet<PathBuf>,
    clock: Value,
}

struct Resuming {
    test: TestSession,
    filter: Filter,
    last_changes: BTreeMap<&'static str, LastChange>,
    deferring: Option<StateId>,
    dropping: Option<StateId>,
}

impl Resuming {
    fn new(filter: Filter) -> Self {
        Self {
            test: TestSession::new(),
            filter,
            last_changes: BTreeMap::new(),
            deferring: None,
            dropping: None,
        }
    }

    fn run(&mut self, change: Change) {
        match change {
            Change::Set(name, content) => self.set(name, &[content]),
            Change::Flash(name, content) => self.set(name, &[content, Content::Gone]),
            Change::ForgetDeleted => self.test.forget_deleted(),
            Change::Deliver => block(self.test.root.tell_subscribers()),
            Change::ToggleDeferring => match self.deferring.take() {
                Some(id) => self.test.leave(id),
                None => self.deferring = Some(self.test.enter("build")),
            },
            Change::ToggleDropping => match self.dropping.take() {
                Some(id) => self.test.leave(id),
                None => self.dropping = Some(self.test.enter("checkout")),
            },
        }
    }

    fn set(&mut self, name: &'static str, contents: &[Content]) {
        let path = self.test.root.path().join(name);
        let puts_nothing = contents.iter().all(|content| *content == Content::Gone);
        if puts_nothing && !path.exists() {
            return;
        }
        let mut last = Content::Gone;
        for content in contents {
            let _ = (fs::remove_file(&path), fs::remove_dir(&path));
            match content {
                Content::Gone => {}
                Content::Small => fs::write(&path, "x").expect("file written"),
                Content::Large => fs::write(&path, [0; 20]).expect("file written"),
                Content::Dir => fs::create_dir(&path).expect("directory created"),
            }
            last = *content;
        }
        block(self.test.root.sync_fully(None)).expect("the root can be read");
        let tick = self.test.root.latest_clock().tick;
        let is_dropped = self.dropping.is_some();
        let change = LastChange { content: last, tick, is_dropped };
        self.last_changes.insert(name, change);
    }

    fn subscribe(&mut self, since: Option<&Value>) -> Vec<Object> {
        let fields = ["name", "exists"].map(Value::text).to_vec();
        let mut spec = object([
            ("fields", Value::Array(fields)),
            ("expression", self.filter.expression()),
        ]);
        spec.extend(since.map(|clock| ("since".to_owned(), clock.clone())));
        let first =
            self.test.subscribe_with(&spec, false, false, &["build"], &["checkout"]);
        first.expect("the subscription is valid")
    }

    // <llm-prose>
    /// A client never receives changes dropped at or before its clock, so only the
    /// remaining paths must match.
    // </llm-prose>
    fn check<F>(&self, files: &BTreeSet<PathBuf>, was_dropped: F)
    where
        F: Fn(&LastChange) -> bool,
    {
        for (name, change) in &self.last_changes {
            if !was_dropped(change) {
                let expected = self.filter.matches(change.content);
                assert_eq!(
                    files.contains(Path::new(name)),
                    expected,
                    "{name}: {files:?}"
                );
            }
        }
    }
}

#[hegel::test(test_cases = 1_000)]
fn a_client_can_subscribe_again_after_every_message(tc: TestCase) {
    let filters = vec![Filter::LargerThanTen, Filter::Files, Filter::Dirs];
    let mut resuming = Resuming::new(tc.draw(gs::sampled_from(filters)));
    for change in tc.draw(gs::vecs(changes()).max_size(3)) {
        resuming.run(change);
    }
    let mut files = BTreeSet::new();
    let mut lists = Vec::new();
    let mut follow = |messages: &[Object]| {
        for message in
            messages.iter().filter(|message| message.contains_key("unilateral"))
        {
            fold(&mut files, slice::from_ref(message));
            let clock = message["clock"].clone();
            lists.push(ReceivedList { files: files.clone(), clock });
        }
    };
    follow(&resuming.subscribe(None));
    for change in tc.draw(gs::vecs(changes()).min_size(4).max_size(16)) {
        resuming.run(change);
        if let Change::Deliver = change {
            follow(&resuming.test.handle_events());
        }
    }
    for id in [resuming.deferring.take(), resuming.dropping.take()].into_iter().flatten()
    {
        resuming.test.leave(id);
    }
    block(resuming.test.root.tell_subscribers());
    follow(&resuming.test.handle_events());
    resuming.check(&files, |change| change.is_dropped);

    for ReceivedList { mut files, clock } in lists {
        fold(&mut files, &resuming.subscribe(Some(&clock)));
        let since = clock.as_str().and_then(|clock| clock.rsplit_once(':'));
        let since = since.expect("the tick comes last").1.parse();
        let since = Tick(since.expect("a tick is a number"));
        resuming.check(&files, |change| change.is_dropped && change.tick <= since);
    }
}

#[test]
fn a_message_about_a_state_has_the_clock_of_the_last_files() {
    let mut test = TestSession::new();
    let first = test.subscribe(Value::text("true"), &["build"], &["checkout"]);
    let first = first.expect("the subscription is valid");
    let start = first.last().expect("there is an answer")["clock"].clone();
    let build = test.enter("build");
    test.write_and_announce("deferred");
    let checkout = test.enter("checkout");
    test.write("dropped");
    test.leave(checkout);
    test.leave(build);

    let messages = test.handle_events();
    let (files, states): (Vec<Object>, Vec<Object>) =
        messages.into_iter().partition(|message| message.contains_key("files"));
    assert_files(&files, &["deferred"]);
    let clocks: Vec<&Value> = states.iter().map(|message| &message["clock"]).collect();
    assert_eq!(clocks, [&start; 4]);
}

#[test]
fn a_file_that_was_sent_with_an_older_clock_can_be_removed_later() {
    let mut resuming = Resuming::new(Filter::LargerThanTen);
    resuming.subscribe(None);
    resuming.run(Change::ToggleDropping);
    resuming.run(Change::Set("a", Content::Large));
    resuming.run(Change::Set("a", Content::Large));
    let messages = resuming.test.handle_events();
    let mut files = BTreeSet::new();
    fold(&mut files, &messages);
    assert_eq!(files, BTreeSet::from(["a".into()]));
    let clock = messages[0]["clock"].clone();
    resuming.run(Change::ToggleDropping);
    resuming.run(Change::Set("a", Content::Small));
    fold(&mut files, &resuming.subscribe(Some(&clock)));
    assert_eq!(files, BTreeSet::new());
}
