// SPDX-License-Identifier: MPL-2.0

use super::{Root, SyncError, imp::RECRAWL_REASON};
use crate::{
    clock::Clock,
    system::describe_watch_limit,
    value::{Object, add_warning, join_warnings},
};
use gander::{
    CHECK_INTERVAL, Uncovered, UnreadablePath,
    view::{Failing, View},
};

const MAX_WARNINGS: usize = 10;

impl Root {
    pub(super) fn warning(
        &self,
        view: &View,
        unreadable: &[UnreadablePath],
    ) -> Option<String> {
        let mut warnings = Vec::new();
        let recrawls = self.status.borrow().recrawls;
        if let Some(Failing { error, .. }) = view.failing() {
            let error = SyncError::unreadable(self, error);
            warnings.push(format!(
                "Changes to this root can't be read: {error}. Subscriptions and triggers \
                 don't hear about changes until this works again"
            ));
        }
        if let Some(lost) = view.events_lost_since() {
            // <llm-prose>
            // `lost` can come from a background sync and be newer than the clock in our
            // answer (see `now`).
            // </llm-prose>
            let tick = lost.tick().min(self.now(view));
            let since = Clock { era: self.era, tick };
            warnings.push(format!(
                "The system has lost some events, so changes made after {since} can be \
                 missing. They are found once the whole tree has been read again. To wait \
                 for that, use a sync_timeout that isn't 0"
            ));
        }
        if recrawls > 0 && !self.settings.suppress_recrawl_warnings {
            let plural = if recrawls == 1 { "" } else { "s" };
            warnings.push(format!(
                "Recrawled this watch {recrawls} time{plural}, most recently because:\n\
                 {RECRAWL_REASON}\n\
                 You don't have to do anything: a client asked for this with that command. This warning \
                 goes away when the daemon restarts\n"
            ));
        }
        // <llm-prose>
        // When `always_crawl` is set, every query that syncs crawls anyway, so there's
        // nothing to warn about.
        // </llm-prose>
        if !self.settings.always_crawl {
            let uncovered = view.uncovered().into_iter();
            warnings.extend(
                uncovered.filter_map(|(reason, paths)| describe_uncovered(reason, paths)),
            );
        }
        for UnreadablePath { path, error } in unreadable.iter().take(MAX_WARNINGS) {
            let has_metadata = view.file(path).is_some_and(|file| file.stat().is_some());
            let path = self.path().join(path.to_path_buf());
            let path = path.display();
            warnings.push(if has_metadata {
                format!(
                    "opendir({path}) -> {error}. Marking this portion of the tree deleted"
                )
            } else {
                format!(
                    "lstat({path}) -> {error}. This path exists, but nothing else is known \
                     about it"
                )
            });
        }
        match unreadable.len().saturating_sub(MAX_WARNINGS) {
            0 => {}
            1 => warnings.push("1 more path can't be read".to_owned()),
            more => warnings.push(format!("{more} more paths can't be read")),
        }
        join_warnings(&warnings)
    }

    pub fn add_warning(&self, view: &View, response: &mut Object) {
        add_warning(response, self.warning(view, &view.unreadable()));
    }
}

// <llm-prose>
/// Other reasons return `None`:
///
/// - `Unreadable` is already listed by `Root::warning`.
/// - `UnreportedDeletes` is used only on Windows, where it applies to every directory on
///   a file system other than NTFS (such as ReFS). Users can't change it, and a
///   background check finds those deletions after a few seconds.
/// - Users can do little or nothing about the rest.
// </llm-prose>
fn describe_uncovered(reason: Uncovered, paths: usize) -> Option<String> {
    let problem = match reason {
        Uncovered::Refused(error) => match describe_watch_limit(error) {
            Some(limit) => limit.to_owned(),
            None => format!("The system can't watch everything in this root: {error}"),
        },
        Uncovered::NoEvents => {
            "This root has files on a file system that doesn't report every change"
                .to_owned()
        }
        Uncovered::Unreadable
        | Uncovered::SeveralLinks
        | Uncovered::MountPoint
        | Uncovered::Unsettled
        | Uncovered::Unregistered
        | Uncovered::KeepsChanging
        | Uncovered::UnreportedDeletes
        | Uncovered::Other(_)
        | _ => return None,
    };
    let affected = if paths == 1 {
        "one file or directory".to_owned()
    } else {
        format!("{paths} files and directories")
    };
    Some(format!(
        "{problem}. So each query looks at {affected}, which makes it slower. Subscriptions \
         and triggers can hear about changes there late, because they wait for a check \
         every {} seconds, or less often if that takes long. To make queries faster, add \
         directories to ignore_dirs in .watchmanconfig, but only those whose files no client \
         needs, because changes in them are never reported",
        CHECK_INTERVAL.as_secs()
    ))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::registry::testing::TestRoot;
    use gander::{Errno, RelPath};
    use rustix::io::Errno as RawErrno;

    #[test]
    fn one_path_beyond_the_limit_is_in_the_singular() {
        let test = TestRoot::new();
        let path = RelPath::new(b"path").expect("path is valid");
        let error = Errno::from_unix(RawErrno::ACCESS.raw_os_error());
        let unreadable = vec![UnreadablePath { path, error }; MAX_WARNINGS + 1];
        let warning = test.root.warning(&test.root.view_for_test(), &unreadable);
        let warning = warning.expect("there are unreadable paths");
        assert!(warning.ends_with("\n1 more path can't be read"), "{warning}");
    }

    #[test]
    fn running_out_of_watches_names_the_limit() {
        let refused =
            Uncovered::Refused(Errno::from_unix(RawErrno::NOSPC.raw_os_error()));
        let warning = describe_uncovered(refused, 12).expect("somebody can change this");
        let expected = "The user limit on the total number of inotify watches was reached; \
                        increase the fs.inotify.max_user_watches sysctl. So each query looks at \
                        12 files";
        assert!(warning.starts_with(expected), "{warning}");
    }
}
