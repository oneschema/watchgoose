// SPDX-License-Identifier: MPL-2.0

use super::{
    answers::Meanwhile,
    client::{Client, Edge},
    commands::{May, Request},
    disk::{Change, Difference, PlannedChange, Size, TreePath},
    messages::tick_of,
    roots::Announcing,
    steps::{Command, Pick, StateLabel},
    world::{CLIENTS, PATIENCE, World},
};
use crate::{
    registry::{
        IfNotWatched,
        testing::{block, runtime, watch_quietly},
    },
    value::Value,
};
use std::{
    future::poll_fn,
    mem,
    pin::{Pin, pin},
    sync::Arc,
    task::Poll,
};
use tokio::{join, time::timeout};

impl World {
    pub(super) fn overlap(
        &mut self,
        first: (Pick, Command),
        second: (Pick, Command),
        changes: Vec<Change>,
    ) {
        if first.0.of(CLIENTS) == second.0.of(CLIENTS) {
            return;
        }
        let Some(first) = self.request(first.0, first.1) else { return };
        let Some(second) = self.request(second.0, second.1) else { return };
        let gate = self.plan_gate();
        let changes: Vec<PlannedChange> =
            changes.into_iter().map(|change| self.plan(change)).collect();
        let clients = self.clients.get_disjoint_mut([first.client, second.client]);
        let [one, two] = clients.expect("the clients are different");
        let root = self.root.clone();
        let held = root.hold_syncs();
        gate.make();
        let (first_messages, second_messages) = block(async {
            let one = timeout(PATIENCE, one.session.answer(&first.value));
            let two = timeout(PATIENCE, two.session.answer(&second.value));
            let (mut one, mut two) = (pin!(one), pin!(two));
            let mut first_answer = poll_once(one.as_mut()).await;
            let mut second_answer = poll_once(two.as_mut()).await;
            let sync = tokio::spawn(async move { root.sync_fully(None).await });
            held.wait_for_sync();
            for change in &changes {
                change.make();
            }
            if first_answer.is_none() && first.meaning.is_answered_without_sync() {
                first_answer = Some(one.as_mut().await);
            }
            if second_answer.is_none() && second.meaning.is_answered_without_sync() {
                second_answer = Some(two.as_mut().await);
            }
            drop(held);
            let answers = join!(finish(first_answer, one), finish(second_answer, two));
            sync.await.expect("the sync doesn't panic").expect("the root can be read");
            answers
        });
        let difference = self.disk.look(self.now);
        let involved = [first.client, second.client];
        let mut answers = [(first, first_messages), (second, second_messages)].map(
            |(request, messages)| {
                let messages = messages.expect("the answer comes in time");
                (request, messages.into_messages())
            },
        );
        // <llm-prose>
        // We order the answers as the daemon handled them:
        //
        // - Errors go last, because the other request may have caused them.
        // - New subscriptions go first, so they can hear about a state the other request
        //   enters.
        // - For equal clocks, a complete list goes first, then an answer with files.
        // </llm-prose>
        answers.sort_by_key(|(request, messages)| {
            let has_failed = messages.iter().any(|message| message.contains_key("error"));
            let tick = messages[0].get("clock").map(tick_of);
            let is_fresh =
                messages[0].get("is_fresh_instance") == Some(&Value::Bool(true));
            let has_files = messages[0].get("files").is_some_and(|files| {
                files.as_table().is_some_and(|table| table.rows().len() > 0)
            });
            let is_new = request.meaning.is_new_subscription();
            (has_failed, !is_new, tick, !is_fresh, !has_files)
        });
        for (Request { client, meaning, .. }, messages) in answers {
            self.conclude(client, meaning, messages, May::Succeed, Meanwhile::Everything);
        }
        self.note_overlapping(&difference, &involved);
    }

    // <llm-prose>
    /// Uses a new path each time, because only an unseen path is sure to hold up a sync.
    // </llm-prose>
    pub(super) fn plan_gate(&mut self) -> PlannedChange {
        let path = TreePath::new(&format!("gate-{}", self.now.0));
        self.plan(Change::Write(path, Size::Small))
    }

    pub(super) fn note_overlapping(
        &mut self,
        difference: &Difference,
        clients: &[usize],
    ) {
        self.note(difference);
        for client in &mut self.clients {
            for followed in client.subscriptions.values_mut() {
                followed.listing.note_unsent(difference, self.now);
            }
        }
        for client in clients {
            for followed in self.clients[*client].subscriptions.values_mut() {
                followed.listing.note_overlapping(difference);
                followed.is_owed_a_message = false;
            }
        }
        let saved =
            self.saved.iter_mut().filter(|saved| saved.listing.moment == self.now);
        let saved = saved.map(|saved| &mut saved.listing);
        for listing in self.cursors.values_mut().chain(saved) {
            listing.note_overlapping(difference);
        }
    }

    pub(super) fn leave_early(&mut self, client: Pick, command: Command, change: Change) {
        let Some(Request { client, value, meaning }) = self.request(client, command)
        else {
            return;
        };
        let gate = self.plan_gate();
        let change = self.plan(change);
        let Client { session, gone, .. } = &mut self.clients[client];
        let root = self.root.clone();
        let held = root.hold_syncs();
        gate.make();
        let messages = block(async {
            let mut answering = pin!(timeout(PATIENCE, session.answer(&value)));
            let mut answer = poll_once(answering.as_mut()).await;
            let sync = tokio::spawn(async move { root.sync_fully(None).await });
            held.wait_for_sync();
            change.make();
            gone.cancel();
            if answer.is_none() && meaning.ends_with_its_client() {
                answer = Some(answering.as_mut().await);
            }
            drop(held);
            let answer = finish(answer, answering).await;
            sync.await.expect("the sync doesn't panic").expect("the root can be read");
            answer
        });
        let messages = messages.expect("the command ends in time").into_messages();
        let difference = self.disk.look(self.now);
        if meaning.matters_to_others() {
            self.conclude(client, meaning, messages, May::Fail, Meanwhile::FilesChanged);
        }
        self.note_overlapping(&difference, &[client]);
        self.reconnect(client);
    }

    pub(super) fn reconnect(&mut self, client: usize) {
        self.clients[client] = Client::new(&self.test_root);
        // <llm-prose>
        // Because the root's task handles messages in order, `states()` won't return
        // until it has ended the old client's states.
        // </llm-prose>
        block(self.root.states());
        let left = self.states.extract_if(.., |_, holder| *holder == client);
        let left: Vec<StateLabel> = left.map(|(state, _)| state).collect();
        for state in left {
            self.expect_late_changes(state);
            self.note_transition(Edge::Abandon, state, None, Meanwhile::Nothing);
        }
    }

    pub(super) fn watch_again(&mut self, changes: Vec<Change>) {
        // <llm-prose>
        // Because `watch-del` might return while a trigger's command runs, we stop its
        // writes first.
        // </llm-prose>
        for (_, build) in mem::take(&mut self.builds) {
            build.forbid_writes();
            self.old_builds.push((usize::MAX, build));
        }
        let path = self.root.path().to_owned();
        self.command("watch-del", &[]);
        self.is_watch_over = true;
        for client in 0..CLIENTS {
            self.deliver(client);
            let left = &self.clients[client].subscriptions;
            assert!(left.is_empty(), "they hear that the watch is over: {left:#?}");
        }
        self.is_watch_over = false;
        self.is_lock_known = false;
        self.states.clear();
        let request = [Value::text("clock"), Value::path(&path)];
        let request = Value::Array(request.to_vec());
        let answer = self.clients[0].answer(&request).remove(0);
        assert!(answer.contains_key("error"), "nothing is watched: {answer:?}");
        for change in changes {
            self.change(change);
        }
        self.root = match self.announcing {
            Announcing::WhenTold => {
                watch_quietly(&self.test_root.registry, &path, &runtime())
            }
            Announcing::ByItself => {
                self.command("watch", &[]);
                let registry = &self.test_root.registry;
                let root = block(registry.resolve(&path, IfNotWatched::Fail));
                Arc::clone(&root.expect("it is watched"))
            }
        };
        block(self.root.sync_fully(None)).expect("the root can be read");
    }
}

async fn poll_once<F: Future>(mut future: Pin<&mut F>) -> Option<F::Output> {
    poll_fn(|cx| {
        Poll::Ready(match future.as_mut().poll(cx) {
            Poll::Ready(output) => Some(output),
            Poll::Pending => None,
        })
    })
    .await
}

async fn finish<F: Future>(answer: Option<F::Output>, call: F) -> F::Output {
    match answer {
        Some(answer) => answer,
        None => call.await,
    }
}
