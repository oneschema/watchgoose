// SPDX-License-Identifier: MPL-2.0

use super::{
    actor::Reply,
    state_file::{SaveProblem, SavedWatches, StateFile, Written},
};
use std::{
    io, mem,
    time::{Duration, Instant},
};
use tokio::{sync::watch, task::JoinSet};
use tracing::{error, info};

pub(super) type Answer = Box<dyn FnOnce() + Send>;

pub(super) fn answer<T: Send + 'static>(reply: Reply<T>, value: T) -> Answer {
    Box::new(move || {
        let _ = reply.send(value);
    })
}

const NEVER_SAVED: &str = "The daemon doesn't save its watches and triggers, so they would be \
                           lost if it restarted";

pub(super) struct Saver {
    // <llm-prose>
    /// This is `None` if the daemon doesn't save its watches, hasn't read the state file
    /// yet, or is exiting.
    // </llm-prose>
    saving: Option<Saving>,
    problem: watch::Sender<Option<SaveProblem>>,
    // <llm-prose>
    /// Saves don't go in the registry's `jobs`, because `shut_down` gives up on a save
    /// after `Limits::unwatch`, whereas `jobs` has no such limit.
    // </llm-prose>
    save: JoinSet<(StateFile, Written)>,
    retry_after: Duration,
    retry_at: Option<Instant>,
}

impl Saver {
    pub(super) fn new(
        problem: watch::Sender<Option<SaveProblem>>,
        retry_after: Duration,
    ) -> Self {
        let save = JoinSet::new();
        Self { saving: None, problem, save, retry_after, retry_at: None }
    }

    pub(super) fn open(&mut self, file: StateFile) {
        self.saving = Some(Saving::new(file));
    }

    pub(super) fn note_change(&mut self) {
        if let Some(saving) = &mut self.saving {
            saving.is_changed = !saving.is_final;
        }
    }

    // <llm-prose>
    /// Schedules a save even if nothing changed, because the state file can be gone. The
    /// save fails if another program has changed the file.
    // </llm-prose>
    pub(super) fn check_and_save(&mut self) {
        self.note_change();
        if let Some(saving) = &mut self.saving {
            saving.checks_file = true;
        }
    }

    // <llm-prose>
    /// Leaves the state file as it is from now on.
    // </llm-prose>
    pub(super) fn finish(&mut self) {
        if let Some(saving) = &mut self.saving {
            saving.is_final = true;
        }
    }

    pub(super) fn why_unsaved(&self) -> Option<String> {
        if self.saving.is_none() {
            return Some(NEVER_SAVED.to_owned());
        }
        self.problem.borrow().as_ref().map(SaveProblem::warning)
    }

    pub(super) fn retry(&mut self) {
        if self.is_failing() {
            self.note_change();
        }
    }

    pub(super) fn retry_at(&self) -> Option<Instant> {
        self.retry_at
    }

    pub(super) fn answer_once_saved(&mut self, answer: Answer) {
        let Some(saving) = &mut self.saving else { return answer() };
        if saving.is_changed {
            saving.waiting.push(answer);
        } else if saving.file.is_none() {
            saving.covered.push(answer);
        } else {
            answer();
        }
    }

    pub(super) fn start_save_if_needed<F: FnOnce() -> SavedWatches>(
        &mut self,
        watches: F,
    ) {
        let Some(saving) = &mut self.saving else { return };
        if !saving.is_changed {
            return;
        }
        let Some(mut file) = saving.file.take() else { return };
        saving.is_changed = false;
        if mem::take(&mut saving.checks_file) {
            file.expect_changes();
        }
        saving.covered = mem::take(&mut saving.waiting);
        self.retry_at = None;
        let watches = watches();
        #[cfg(test)]
        {
            saving.saves += 1;
        }
        self.save.spawn_blocking(move || {
            let written = file.write(watches);
            (file, written)
        });
    }

    pub(super) fn is_saving(&self) -> bool {
        !self.save.is_empty()
    }

    pub(super) async fn finish_save(&mut self) {
        let saved = self.save.join_next().await.expect("a save is running");
        let (file, written) = saved.expect("saving doesn't panic");
        match written {
            Written::Yes if self.is_failing() => {
                info!("the watches are saved to {} again", file.path().display());
                self.problem.send_replace(None);
            }
            Written::Yes | Written::NotAllowed => {}
            Written::Failed(error) => self.note_failure(&file, &error),
        }
        self.retry_at = self.is_failing().then(|| Instant::now() + self.retry_after);
        let saving = self.saving.as_mut().expect("there is a file to write");
        saving.file = Some(file);
        for answer in mem::take(&mut saving.covered) {
            answer();
        }
    }

    fn is_failing(&self) -> bool {
        self.problem.borrow().is_some()
    }

    pub(super) fn note_failure(&self, file: &StateFile, error: &io::Error) {
        error!("the watches can't be saved to {}: {error}", file.path().display());
        self.problem.send_replace(Some(file.problem(error)));
    }

    pub(super) fn close(&mut self) -> Option<StateFile> {
        self.saving.take()?.file
    }

    #[cfg(test)]
    pub(super) fn take_saves(&mut self) -> usize {
        mem::take(&mut self.saving.as_mut().expect("there is a state file").saves)
    }
}

struct Saving {
    // <llm-prose>
    /// This is `None` while `save` is writing the file, so two jobs never write at the
    /// same time.
    // </llm-prose>
    file: Option<StateFile>,
    is_changed: bool,
    checks_file: bool,
    is_final: bool,
    waiting: Vec<Answer>,
    // <llm-prose>
    /// These answers wait for the save currently running.
    // </llm-prose>
    covered: Vec<Answer>,
    #[cfg(test)]
    saves: usize,
}

impl Saving {
    fn new(file: StateFile) -> Self {
        Self {
            file: Some(file),
            is_changed: false,
            checks_file: false,
            is_final: false,
            waiting: Vec::new(),
            covered: Vec::new(),
            #[cfg(test)]
            saves: 0,
        }
    }
}
