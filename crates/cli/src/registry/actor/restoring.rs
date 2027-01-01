// SPDX-License-Identifier: MPL-2.0

use super::{
    RegistryActor,
    imp::{Directory, root_span},
};
use crate::{
    display::printable::Printable,
    error::{CommandError, WatchError},
    registry::state_file::{SavedWatches, StateFile},
    root::RootActor,
    system::{self, is_missing},
    trigger::TriggerDefinition,
};
use std::{
    fs, io, mem,
    path::{Path, PathBuf},
};
use tracing::{Instrument, error, warn};

impl RegistryActor {
    pub(super) fn start_restoring(
        &mut self,
        file: StateFile,
        watches: io::Result<SavedWatches>,
    ) {
        let watches = watches.unwrap_or_else(|error| {
            self.saver.note_failure(&file, &error);
            SavedWatches::default()
        });
        self.saver.open(file);
        self.saver.note_change();
        for (path, triggers) in watches.0 {
            let restoring = Directory::Restoring { triggers, waiting: Vec::new() };
            self.directories.insert(path.clone(), restoring);
            let registry = self.registry.clone();
            let span = root_span(&path);
            let restore = async move {
                let restored = registry.restore(path.clone()).await;
                (path, restored)
            };
            self.restores.spawn(restore.instrument(span));
        }
    }

    pub(super) fn finish_restore(&mut self, path: &Path, restored: Restored) {
        let Some(Directory::Restoring { triggers, .. }) = self.directories.get(path)
        else {
            return;
        };
        let triggers = trigger_names(triggers);
        match restored {
            Restored::Opened(actor) => self.add(*actor),
            Restored::Failed(WatchError { error, .. }) => {
                error!(
                    "{}: a saved watch can't be restored: {error}. The watch stays in \
                     the state file until the directory is watched again. Its triggers: {triggers}",
                    path.display()
                );
                let why = match error {
                    CommandError::RootResolve(reason) => reason,
                    CommandError::Failed(_)
                    | CommandError::Validation(_)
                    | CommandError::QueryParse(_)
                    | CommandError::QueryExec(_)
                    | CommandError::SourceControl(_) => error.to_string(),
                };
                self.give_up_restoring(path, why);
            }
            Restored::Unwanted => {
                warn!(
                    "{}: removing a saved watch, because its path isn't a directory that can be \
                     watched. Its triggers: {triggers}",
                    path.display()
                );
                self.end(path, "it can't be watched");
            }
            Restored::Moved { to } => {
                warn!(
                    "{}: removing a saved watch, because its path leads to {} now. To go on, \
                     watch that directory. The triggers of the old watch: {triggers}",
                    path.display(),
                    to.display()
                );
                self.end(path, "it leads to another directory");
            }
        }
    }

    fn give_up_restoring(&mut self, path: &Path, why: String) {
        if let Some(directory) = self.directories.get_mut(path)
            && let Directory::Restoring { triggers, waiting } = directory
        {
            let triggers = mem::take(triggers);
            for reply in mem::take(waiting) {
                let _ = reply.send(None);
            }
            *directory = Directory::NotRestored { triggers, why };
        }
    }
}

pub(super) fn trigger_names(triggers: &[TriggerDefinition]) -> String {
    let names = triggers.iter().filter_map(TriggerDefinition::name);
    let mut names: Vec<String> = names
        .map(|name| {
            format!("`{}`", Printable::new(&name.to_string()).without_backticks())
        })
        .collect();
    let unnamed = triggers.len() - names.len();
    if unnamed > 0 {
        names.push(format!("{unnamed} without a name"));
    }
    if names.is_empty() { "none".to_owned() } else { names.join(", ") }
}

#[derive(Debug)]
pub enum Restored {
    Opened(Box<RootActor>),
    Failed(WatchError),
    Unwanted,
    // <llm-prose>
    /// The saved path is now a symlink or passes through one. Because the daemon saves
    /// only symlink-free paths, this points to a different directory than the one
    /// originally watched.
    // </llm-prose>
    Moved {
        to: PathBuf,
    },
}

impl Restored {
    pub fn reject(path: &Path) -> Option<Self> {
        if !path.is_absolute() || path == Path::new("/") {
            return Some(Self::Unwanted);
        }
        let is_dir = fs::metadata(path).map(|metadata| metadata.is_dir());
        match is_dir {
            Ok(false) => return Some(Self::Unwanted),
            Err(error) if is_missing(&error) => return Some(Self::Unwanted),
            Ok(true) | Err(_) => {}
        }
        let to = system::canonicalize(path).ok()?;
        (to != path).then_some(Self::Moved { to })
    }
}
