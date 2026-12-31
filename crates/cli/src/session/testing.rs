// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::{
    events::EventReceiver,
    names::SubscriptionName,
    query::Query,
    registry::testing::{TestRoot, block, runtime},
    root::{RequestedSync, Root, TimeLimit},
    states::{Departure, StateId},
};
use std::{collections::BTreeSet, fs, iter, path::PathBuf};
use subscription::{FlushOutcome, NewSubscription, Policy, StatePolicy};
use watchy_sys::CaseSensitivity;

pub(super) struct TestSession {
    pub(super) session: Session,
    pub(super) events: EventReceiver,
    pub(super) root: Arc<Root>,
    pub(super) test_root: TestRoot,
}

impl TestSession {
    pub(super) fn new() -> Self {
        Self::on(TestRoot::new())
    }

    pub(super) fn on(test_root: TestRoot) -> Self {
        let root = test_root.root.clone();
        let (sender, events) = EventSender::new();
        let session = session(&test_root, sender);
        Self { session, events, root, test_root }
    }

    pub(super) fn other_session(&self) -> Session {
        session(&self.test_root, EventSender::new().0)
    }

    pub(super) fn subscribe(
        &mut self,
        expression: Value,
        defer: &[&str],
        drop: &[&str],
    ) -> Result<Vec<Object>, CommandError> {
        self.subscribe_to_fields(&["name"], expression, defer, drop)
    }

    pub(super) fn subscribe_to_fields(
        &mut self,
        fields: &[&str],
        expression: Value,
        defer: &[&str],
        drop: &[&str],
    ) -> Result<Vec<Object>, CommandError> {
        let fields = fields.iter().map(|field| Value::text(*field)).collect();
        let spec = object([("fields", Value::Array(fields)), ("expression", expression)]);
        self.subscribe_with(&spec, false, false, defer, drop)
    }

    pub(super) fn subscribe_below(
        &mut self,
        relative_root: &str,
        directory_changes: bool,
    ) {
        let suffix = ["suffix", "c"].map(Value::text).to_vec();
        let spec = object([
            ("expression", Value::Array(suffix)),
            ("relative_root", Value::text(relative_root)),
        ]);
        self.subscribe_with(&spec, false, directory_changes, &[], &["checkout"])
            .expect("the subscription is valid");
    }

    pub(super) fn subscribe_with(
        &mut self,
        spec: &Object,
        defer_vcs: bool,
        directory_changes: bool,
        defer: &[&str],
        drop: &[&str],
    ) -> Result<Vec<Object>, CommandError> {
        let policy = |policy| {
            move |state: &&str| StatePolicy {
                state: StateName::new(state).expect("the name is short"),
                policy,
            }
        };
        let policies = defer.iter().map(policy(Policy::Defer));
        let new = NewSubscription {
            query: Query::parse(spec, CaseSensitivity::Sensitive)?,
            policies: policies.chain(drop.iter().map(policy(Policy::Drop))).collect(),
            defer_vcs,
            directory_changes,
            spec: Value::Null,
        };
        block(self.session.subscribe(&self.root, sub(), new))
    }

    pub(super) fn subscribe_to_files(&mut self, defer: &[&str], drop: &[&str]) {
        let files = Value::Array(vec![Value::text("type"), Value::text("f")]);
        self.subscribe(files, defer, drop).expect("the subscription is valid");
    }

    pub(super) fn write(&self, name: &str) {
        fs::write(self.root.path().join(name), "").expect("file written");
        block(self.root.sync_fully(None)).expect("the root can be read");
    }

    pub(super) fn write_and_announce(&self, name: &str) {
        self.write(name);
        block(self.root.tell_subscribers());
    }

    pub(super) fn forget_deleted(&self) {
        block(self.root.forget_deleted(Duration::ZERO)).expect("the root is watched");
    }

    pub(super) fn enter(&self, state: &str) -> StateId {
        let name = StateName::new(state).expect("the name is short");
        block(self.root.inspect(move |actor| {
            let id = actor.begin_state(&name).expect("the state isn't asserted");
            actor.finish_begin_state(id, None, || {});
            id
        }))
    }

    pub(super) fn leave(&self, id: StateId) {
        let departure = Departure::Left { metadata: None };
        block(self.root.inspect(move |actor| actor.leave_state(id, departure)));
    }

    pub(super) fn handle_events(&mut self) -> Vec<Object> {
        let events = iter::from_fn(|| self.events.try_receive());
        let events: Vec<_> = events.collect();
        let messages =
            events.into_iter().flat_map(|e| block(self.session.handle_event(e)));
        messages.collect()
    }

    pub(super) fn answer(&mut self, request: Vec<Value>) -> Object {
        let mut messages =
            block(self.session.answer(&Value::Array(request))).into_messages();
        assert_eq!(messages.len(), 1, "{messages:?}");
        messages.remove(0)
    }

    pub(super) fn file_messages(&mut self) -> Vec<Object> {
        let mut messages = self.handle_events();
        messages.retain(|message| message.contains_key("files"));
        messages
    }

    pub(super) fn flush_with_command(&mut self, sync_timeout: i64) -> Vec<Object> {
        let request = [
            Value::text("flush-subscriptions"),
            Value::path(self.root.path()),
            Value::object([("sync_timeout", Value::Int(sync_timeout))]),
        ];
        block(self.session.answer(&Value::Array(request.to_vec()))).into_messages()
    }

    pub(super) fn flush(
        &mut self,
        limit: TimeLimit,
    ) -> Result<FlushOutcome, CommandError> {
        let snapshot = self.root.snapshot_for_test();
        block(self.session.flush(&sub(), RequestedSync { snapshot, limit }))
    }

    pub(super) fn take_messages(&mut self) -> Vec<Object> {
        let mut messages = self.handle_events();
        match self.flush(a_minute()).expect("the subscription exists") {
            FlushOutcome::Synced(message) | FlushOutcome::Failed(message) => {
                messages.push(message);
            }
            FlushOutcome::Dropped { earlier } => messages.extend(earlier),
            FlushOutcome::NothingToSend => {}
        }
        messages
    }
}

pub(super) fn session(test_root: &TestRoot, events: EventSender) -> Session {
    let (stop, _stop_requests) = StopRequest::new();
    let log = Log::start(&runtime(), Threshold::Off);
    let host = test_root.host(Mode::Daemon {
        stop,
        log,
        clients: ClientList::new().0,
        start: DaemonStart::now(),
    });
    let peer = Peer { client: Client::Owner, pid: None };
    Session::new(ClientId(1), host, peer, Caller::internal(), events)
}

pub(super) fn a_minute() -> TimeLimit {
    TimeLimit::since(Instant::now(), Duration::from_secs(60))
}

pub(super) fn sub() -> SubscriptionName {
    SubscriptionName::new("sub")
}

pub(super) fn files_in(messages: &[Object]) -> BTreeSet<PathBuf> {
    let files = messages.iter().filter_map(|message| message.get("files"));
    let names = files.flat_map(|files| files.as_str_list().expect("only names"));
    names.map(PathBuf::from).collect()
}

#[track_caller]
pub(super) fn assert_files(messages: &[Object], expected: &[&str]) {
    let expected: BTreeSet<_> = expected.iter().map(PathBuf::from).collect();
    assert_eq!(files_in(messages), expected, "{messages:?}");
}

pub(super) fn fold(files: &mut BTreeSet<PathBuf>, messages: &[Object]) {
    for message in messages {
        let Some(list) = message.get("files") else { continue };
        if message["is_fresh_instance"] == Value::Bool(true) {
            files.clear();
        }
        let Value::Table(table) = list else {
            panic!("the subscription asks for two fields: {message:?}");
        };
        for row in table.rows() {
            let [name, exists] = row else { panic!("there are two fields: {row:?}") };
            let name = name.as_path().expect("a name is a path").into_owned();
            if *exists == Value::Bool(true) {
                files.insert(name);
            } else {
                files.remove(&name);
            }
        }
    }
}
