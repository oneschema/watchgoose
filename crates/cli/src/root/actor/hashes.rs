// SPDX-License-Identifier: MPL-2.0

use super::{super::Root, RootActor, imp::Finished};
use crate::{caller::Caller, content::Content, file::Version, runtime::blocking};
use std::{mem, sync::Arc};
use watchy::{RelPath, view::Tick};

const MAX_HASHES_TO_WARM: usize = 1024;

impl RootActor {
    pub(in crate::root) fn warm_hashes(&mut self) {
        let Some(warmer) = &mut self.warmer else { return };
        if warmer.is_running {
            warmer.has_news = true;
            return;
        }
        warmer.is_running = true;
        let since = warmer.warmed;
        let root = self.root.clone();
        self.jobs.spawn(async move { Finished::Warmed(root.warm_hashes(since).await) });
    }

    pub(super) fn finish_warming(&mut self, warmed: Tick) {
        let warmer = self.warmer.as_mut().expect("there is a warmer");
        warmer.warmed = warmed;
        warmer.is_running = false;
        if mem::take(&mut warmer.has_news) {
            self.warm_hashes();
        }
    }
}

// <llm-prose>
/// Hash warming runs separately from waits because one large file could delay reporting
/// the next change by seconds.
// </llm-prose>
#[derive(Debug, Default)]
pub(super) struct HashWarmer {
    warmed: Tick,
    is_running: bool,
    has_news: bool,
}

impl Root {
    // <llm-prose>
    /// Returns the `since` tick for the next call.
    ///
    /// If more than `MAX_HASHES_TO_WARM` paths changed, only the most recent ones are
    /// warmed. Later calls don't go back for the older changes, though a skipped path can
    /// still be warmed if it changes again, and a query that needs its hash still
    /// computes it.
    // </llm-prose>
    pub(in crate::root) async fn warm_hashes(self: Arc<Self>, since: Tick) -> Tick {
        let root = self.clone();
        let (now, changed) = blocking(move || root.hash_changed_files(since)).await;
        self.look_again(changed).await;
        now
    }

    fn hash_changed_files(&self, since: Tick) -> (Tick, Vec<RelPath>) {
        let Ok(view) = self.watched.view() else {
            return (since, Vec::new());
        };
        let now = self.now(&view);
        let changed = view.latest_changes(since, MAX_HASHES_TO_WARM).into_iter();
        let files: Vec<(RelPath, Version)> =
            changed.map(|(path, file)| (path, file.into())).collect();
        // <llm-prose>
        // Holding a snapshot across slow hashing retains extra memory once later syncs
        // update the tree.
        // </llm-prose>
        drop(view);
        let mut changed = Vec::new();
        for (path, version) in files {
            // <llm-prose>
            // We only want the hash cached. Failures cache nothing, so a later query will
            // retry and report any error.
            // </llm-prose>
            let caller = Caller::internal();
            match self.hashes.sha1(self.on_disk(), &path, &version, &caller) {
                Content::Changed => changed.push(path),
                Content::Read(_) | Content::NotApplicable | Content::Failed(_) => {}
            }
        }
        (now, changed)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::registry::testing::{TestRoot, block, wait_until};
    use std::{fs, thread};
    use watchy::SyncMode;

    #[test]
    fn a_file_that_changes_during_hashing_is_hashed_too() {
        let test = TestRoot::with_config(r#"{"content_hash_warming": true}"#);
        let root = &test.root;
        fs::write(root.path().join("file"), "").expect("file written");
        block(root.sync_fully(None)).expect("the root can be read");
        block(root.inspect(|actor| {
            actor.warmer.as_mut().expect("there is a warmer").is_running = true;
            actor.warm_hashes();
            assert!(actor.warmer.as_ref().is_some_and(|warmer| warmer.has_news));
            assert!(!actor.is_busy(), "there is no second job");
        }));
        block(root.inspect(|actor| actor.finish(Finished::Warmed(Tick(0)))));
        // <llm-prose>
        // The other file is `.watchmanconfig`.
        // </llm-prose>
        wait_until("both files are hashed", || root.hash_stats().stores >= 2);
    }

    // <llm-prose>
    // The tick `warm_hashes` returns becomes the next job's `since`, so changes made
    // mid-job (`small`) must have a newer tick. `large` keeps the job running until the
    // test truncates it.
    // </llm-prose>
    #[test]
    fn hashing_covers_only_changes_from_before_it_started() {
        let test = TestRoot::new();
        let root = &test.root;
        let large = fs::File::create(root.path().join("large")).expect("file created");
        large.set_len(1 << 40).expect("size set");
        block(root.update(SyncMode::Crawl, None)).expect("the root can be read");
        let covered = thread::scope(|scope| {
            let hashing = scope.spawn(|| block(root.clone().warm_hashes(Tick(0))));
            wait_until("the hashing starts", || root.hash_stats().misses > 0);
            fs::write(root.path().join("small"), "").expect("file written");
            block(root.sync_fully(None)).expect("the root can be read");
            large.set_len(0).expect("size set");
            hashing.join().expect("no panic")
        });
        let small = RelPath::new(b"small").expect("the path is valid");
        let view = root.view_for_test();
        let created = view.file(&small).expect("the file is known").created().tick;
        assert!(covered < created, "{covered:?} {created:?}");
    }
}
