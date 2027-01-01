// SPDX-License-Identifier: MPL-2.0

use super::imp::count_uncovered;
use crate::{
    display::{triggers, uncovered::has_slow_queries},
    doctor::{
        facts::{Facts, Project, Root, project_settings, why_unfinished},
        problem::{DirectoryProblem, Obstacle, Problem},
        report::{Check, Finding, Fine, Subject, Topic},
    },
};
use watchgoose_types::{
    root_status::{RootState, TreeState, WatchedRoot},
    uncovered::UncoveredReason,
};

impl Facts {
    pub(super) fn check_roots(&self) -> Vec<Check> {
        if self.daemon.status().is_none() && self.saved_watches.is_err() {
            let unknown = "the list of watched directories can't be read".to_owned();
            return vec![Check::new(Topic::Directories, Finding::Unknown(unknown))];
        }
        if self.roots.is_empty() {
            return vec![Check::new(Topic::Directories, Fine::Nothing)];
        }
        let is_daemon_running = self.daemon.status().is_some();
        let check = |root: &Root| {
            let is_only_saved = match &root.state {
                None => is_daemon_running,
                Some(RootState::Ended(_)) => {
                    self.saved_paths().iter().any(|saved| saved.path == root.path)
                }
                Some(
                    RootState::NotWatched | RootState::Restoring | RootState::Watched(_),
                ) => false,
            };
            if is_only_saved {
                vec![self.check_saved_only(root)]
            } else {
                root.check(is_daemon_running)
            }
        };
        self.roots.iter().flat_map(check).collect()
    }

    fn check_saved_only(&self, root: &Root) -> Check {
        let path = root.path.clone();
        // <llm-prose>
        // A daemon with state for this watch must have read it from this state file.
        // </llm-prose>
        let problem = if self.daemon.has_our_state_file() || root.state.is_some() {
            let mut saved = self.saved_paths().iter();
            DirectoryProblem::NotRestored {
                obstacle: root.obstacle(),
                has_triggers: saved
                    .any(|saved| saved.path == root.path && saved.has_triggers),
            }
        } else {
            DirectoryProblem::OnlySaved
        };
        let subject = Subject::Directory(path.clone());
        Check::about(Topic::Directories, subject, Problem::Directory { path, problem })
    }
}

impl Root {
    fn check(&self, is_daemon_running: bool) -> Vec<Check> {
        let about = |topic, finding| {
            Check::about(topic, Subject::Directory(self.path.clone()), finding)
        };
        let found = |topic, problem| {
            let path = self.path.clone();
            about(topic, Problem::Directory { path, problem }.into())
        };
        if let Err(why) = &self.opened {
            let unknown = format!("opening it didn't work: {why}");
            return vec![about(Topic::Directories, Finding::Unknown(unknown))];
        }
        if let Some(error) = self.why_unreachable() {
            let problem = DirectoryProblem::Unreachable { error, is_daemon_running };
            return vec![found(Topic::Directories, problem)];
        }
        if let Some(why) = self.state.as_ref().and_then(why_unfinished) {
            return vec![about(Topic::Directories, Finding::Unknown(why.to_owned()))];
        }
        let mut checks = Vec::new();
        if let Some(RootState::Watched(watched)) = &self.state {
            let problems = [
                (Topic::UnreadableParts, unreadable_parts(watched)),
                (Topic::NoEvents, without_events(watched)),
                (Topic::SlowQueries, slow_links(watched)),
                (Topic::Triggers, failed_triggers(watched)),
            ];
            checks.extend(
                problems.into_iter().filter_map(|(topic, it)| Some(found(topic, it?))),
            );
        }
        checks.push(match &self.project {
            Err(why) => about(Topic::ProjectSettings, Finding::Unknown(why.clone())),
            Ok(project) => match self.problem_of(project) {
                Some(problem) => found(Topic::ProjectSettings, problem),
                None => about(Topic::ProjectSettings, Fine::ValidSettings.into()),
            },
        });
        if checks.iter().all(Check::is_fine) {
            checks.insert(0, about(Topic::Directories, Fine::NoProblems.into()));
        }
        checks
    }

    fn obstacle(&self) -> Option<Obstacle> {
        match (&self.opened, &self.project) {
            (Err(why) | Ok(Err(why)), _) => Some(Obstacle::Directory(why.clone())),
            (Ok(Ok(())), Ok(Err(error))) => Some(Obstacle::Settings(error.clone())),
            (Ok(Ok(())), Ok(Ok(_)) | Err(_)) => match &self.state {
                Some(RootState::Ended(why)) => Some(Obstacle::Watch(why.clone())),
                Some(
                    RootState::NotWatched | RootState::Restoring | RootState::Watched(_),
                )
                | None => None,
            },
        }
    }

    fn why_unreachable(&self) -> Option<String> {
        if let Ok(Err(error)) = &self.opened {
            return Some(error.clone());
        }
        match &self.state {
            Some(RootState::Watched(watched)) => match &watched.tree {
                TreeState::Failing(failing) => Some(failing.error.message.clone()),
                TreeState::FirstRead(_) | TreeState::Read(_) => None,
            },
            Some(RootState::Ended(reason)) => Some(reason.clone()),
            Some(RootState::NotWatched | RootState::Restoring) | None => None,
        }
    }

    fn problem_of(&self, project: &Result<Project, String>) -> Option<DirectoryProblem> {
        let Project { unknown_settings, mistake, settings } = match project {
            Ok(project) => project,
            Err(error) => return Some(DirectoryProblem::InvalidSettings(error.clone())),
        };
        if let Some(mistake) = mistake {
            return Some(DirectoryProblem::MistakeInSettings(mistake.clone()));
        }
        if let Some(RootState::Watched(watched)) = &self.state
            && project_settings(&watched.config) != project_settings(settings)
        {
            return Some(DirectoryProblem::SettingsChanged);
        }
        (!unknown_settings.is_empty())
            .then(|| DirectoryProblem::UnknownSettings(unknown_settings.clone()))
    }
}

fn unreadable_parts(root: &WatchedRoot) -> Option<DirectoryProblem> {
    let paths = root.unreadable.count;
    (paths > 0).then_some(DirectoryProblem::UnreadableParts { paths })
}

fn without_events(root: &WatchedRoot) -> Option<DirectoryProblem> {
    let paths = count_uncovered(root, |reason| *reason == UncoveredReason::NoEvents);
    (paths > 0).then_some(DirectoryProblem::NoEvents { paths })
}

fn slow_links(root: &WatchedRoot) -> Option<DirectoryProblem> {
    let files = count_uncovered(root, |reason| *reason == UncoveredReason::SeveralLinks);
    (files > 0 && has_slow_queries(root)).then_some(DirectoryProblem::SlowLinks { files })
}

fn failed_triggers(root: &WatchedRoot) -> Option<DirectoryProblem> {
    let failed = |trigger| Some((trigger, triggers::failure(trigger)?));
    let mut failed = root.triggers.iter().filter_map(failed);
    let (first, failure) = failed.next()?;
    Some(DirectoryProblem::FailedTriggers {
        first: first.name.clone(),
        failure,
        others: failed.count() as u64,
    })
}
