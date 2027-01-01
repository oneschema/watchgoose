// SPDX-License-Identifier: MPL-2.0

use crate::stat::Timestamp;
use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    task::Waker,
};

// <llm-prose>
/// The operating system's limits on open files, per process and system-wide.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenFileLimits {
    pub process: usize,
    // <llm-prose>
    /// `None` if the system-wide limit is unknown.
    // </llm-prose>
    pub system: Option<usize>,
}

// <llm-prose>
/// The limit on how many directories gander keeps open on macOS. Clones share one limit.
///
/// For directories it doesn't keep open, gander relies on FSEvents, which misses some
/// deleted files. A query can still report such a file until a background check.
///
/// Note that `select` doesn't work with file descriptors above 1,023. If your process
/// uses `select`, set a low limit, because keeping many directories open gives later
/// files high descriptor numbers.
///
/// Other operating systems have their own limits: the `fs.inotify.max_user_watches`
/// sysctl on Linux and the `process.max-port-events` resource control on illumos.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct DirectoryFds(Arc<Mutex<Count>>);

impl DirectoryFds {
    const MOST_BY_DEFAULT: usize = 8_192;
    const SPARE: usize = 256;

    // <llm-prose>
    /// Returns the default limit on how many directories gander keeps open: the lowest of
    /// a quarter of the process's open-file limit, an eighth of the system-wide limit,
    /// and 8,192.
    ///
    /// All callers share one limit. It starts at zero until [`fit`](Self::fit) is called,
    /// which gander does on macOS each time it watches a root.
    // </llm-prose>
    pub fn automatic() -> Self {
        static SHARED: LazyLock<DirectoryFds> =
            LazyLock::new(|| DirectoryFds::new(Policy::Automatic));
        SHARED.clone()
    }

    // <llm-prose>
    /// Returns a new limit of at most `count` directories. It's lower if the process's
    /// open-file limit is low, and with zero gander keeps no directories open.
    // </llm-prose>
    pub fn at_most(count: usize) -> Self {
        Self::new(Policy::AtMost(count))
    }

    fn new(policy: Policy) -> Self {
        let configured = match policy {
            Policy::Automatic => 0,
            Policy::AtMost(most) => most,
        };
        Self(Arc::new(Mutex::new(Count {
            policy,
            configured,
            learned: None,
            used: 0,
            owners: BTreeMap::new(),
            next_owner: OwnerId(0),
        })))
    }

    // <llm-prose>
    /// Returns true only for [`at_most(0)`](Self::at_most). Other limits can be zero for
    /// a while and go up later.
    // </llm-prose>
    pub fn is_off(&self) -> bool {
        match self.count().policy {
            Policy::Automatic => false,
            Policy::AtMost(most) => most == 0,
        }
    }

    // <llm-prose>
    /// Recalculates the limit from `files`. If more directories are open than the new
    /// limit allows, this wakes the roots so they close some.
    // </llm-prose>
    pub fn fit(&self, files: OpenFileLimits) {
        self.count().fit(files);
        self.wake_owners_if_over_limit();
    }

    // <llm-prose>
    /// Returns the current limit on open directories. It's temporarily lower after the
    /// process runs out of file descriptors. `used` can exceed it until the roots close
    /// some directories.
    // </llm-prose>
    pub fn limit(&self) -> usize {
        self.count().limit()
    }

    pub fn used(&self) -> usize {
        self.count().used
    }

    pub(crate) fn is_over_limit(&self) -> bool {
        self.count().is_over_limit()
    }

    pub(crate) fn take(&self) -> Option<DirectoryFd> {
        let mut count = self.count();
        if count.used >= count.limit() {
            return None;
        }
        count.used += 1;
        Some(DirectoryFd(self.clone()))
    }

    pub(crate) fn run_out(&self, now: Timestamp) {
        let mut count = self.count();
        let limit = (count.used - count.used.div_ceil(4)).min(count.limit());
        count.learned = Some(Learned { limit, since: now });
    }

    pub(crate) fn recover(&self, now: Timestamp) {
        self.count().recover(now);
    }

    pub(crate) fn add_owner(&self, waker: Waker) -> OwnerId {
        let mut count = self.count();
        let id = count.next_owner;
        count.next_owner = OwnerId(id.0 + 1);
        count.owners.insert(id, waker);
        id
    }

    pub(crate) fn remove_owner(&self, id: OwnerId) {
        self.count().owners.remove(&id);
    }

    // <llm-prose>
    /// Only a sync of a root can end its registrations, and without a `Note::Woken`, a
    /// quiet root might not sync for a long time.
    // </llm-prose>
    pub(crate) fn wake_owners_if_over_limit(&self) {
        let owners: Vec<Waker> = {
            let count = self.count();
            if !count.is_over_limit() {
                return;
            }
            count.owners.values().cloned().collect()
        };
        for owner in owners {
            owner.wake();
        }
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn separate_copy(
        &self,
        owner: Option<(OwnerId, Waker)>,
        used: usize,
    ) -> (Self, Vec<DirectoryFd>) {
        let copy = {
            let count = self.count();
            let owners = owner.iter().map(|(id, _)| id);
            let is_alone = count.owners.keys().eq(owners) && count.used == used;
            is_alone.then(|| Count {
                policy: count.policy,
                configured: count.configured,
                learned: count.learned,
                used,
                owners: owner.into_iter().collect(),
                next_owner: count.next_owner,
            })
        };
        let copy = copy.expect("no other root shares the limit");
        let fds = Self(Arc::new(Mutex::new(copy)));
        let taken = (0..used).map(|_| DirectoryFd(fds.clone())).collect();
        (fds, taken)
    }

    #[cfg(test)]
    pub(crate) fn owners(&self) -> Vec<OwnerId> {
        self.count().owners.keys().copied().collect()
    }

    fn count(&self) -> MutexGuard<'_, Count> {
        self.0.lock().expect("no thread panicked with this lock")
    }
}

impl Default for DirectoryFds {
    fn default() -> Self {
        Self::automatic()
    }
}

#[derive(Debug)]
pub(crate) struct DirectoryFd(DirectoryFds);

impl Drop for DirectoryFd {
    fn drop(&mut self) {
        self.0.count().used -= 1;
    }
}

#[derive(Debug)]
struct Count {
    policy: Policy,
    configured: usize,
    learned: Option<Learned>,
    used: usize,
    owners: BTreeMap<OwnerId, Waker>,
    next_owner: OwnerId,
}

impl Count {
    fn limit(&self) -> usize {
        self.learned
            .map_or(self.configured, |Learned { limit, .. }| limit.min(self.configured))
    }

    fn is_over_limit(&self) -> bool {
        self.used > self.limit()
    }

    fn fit(&mut self, OpenFileLimits { process, system }: OpenFileLimits) {
        self.configured = match self.policy {
            Policy::Automatic => {
                let share = system.map_or(usize::MAX, |system| system / 8);
                (process / 4).min(share).min(DirectoryFds::MOST_BY_DEFAULT)
            }
            Policy::AtMost(most) => {
                most.min(process - (process / 4).min(DirectoryFds::SPARE))
            }
        };
    }

    fn recover(&mut self, now: Timestamp) {
        let Some(Learned { limit, since }) = self.learned else { return };
        // <llm-prose>
        // If the system clock was set back, we restart the wait from `now`. Otherwise the
        // limit couldn't go up until the system clock caught up.
        // </llm-prose>
        let since = since.min(now);
        self.learned = if now.secs.saturating_sub(since.secs) < Learned::KEPT_FOR_SECS {
            Some(Learned { limit, since })
        } else {
            let limit = limit.saturating_add((limit / 4).max(Learned::SMALLEST_STEP));
            (limit < self.configured).then_some(Learned { limit, since: now })
        };
    }
}

#[derive(Clone, Copy, Debug)]
struct Learned {
    limit: usize,
    since: Timestamp,
}

impl Learned {
    // <llm-prose>
    /// This wait is long enough that the cost of raising the limit too high (a few
    /// milliseconds) doesn't matter.
    // </llm-prose>
    const KEPT_FOR_SECS: i64 = 60;
    const SMALLEST_STEP: usize = 64;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct OwnerId(pub(crate) u64);

#[derive(Clone, Copy, Debug)]
enum Policy {
    Automatic,
    AtMost(usize),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp { secs, nanos: 0 }
    }

    #[test]
    fn some_descriptors_are_left_for_the_process() {
        let limit = |policy, process, system| {
            let fds = DirectoryFds::new(policy);
            fds.fit(OpenFileLimits { process, system });
            fds.limit()
        };
        let automatic = [0, 256, 10_240, usize::MAX]
            .map(|process| limit(Policy::Automatic, process, None));
        assert_eq!(automatic, [0, 64, 2_560, 8_192]);
        assert_eq!(limit(Policy::Automatic, usize::MAX, Some(30_720)), 3_840);
        let everything = [0, 256, 10_240]
            .map(|process| limit(Policy::AtMost(usize::MAX), process, None));
        assert_eq!(everything, [0, 192, 9_984]);
        assert_eq!(limit(Policy::AtMost(9_000), 10_240, Some(30_720)), 9_000);
        assert_eq!(limit(Policy::AtMost(0), 10_240, None), 0);
    }

    #[test]
    fn clones_share_one_limit() {
        let fds = DirectoryFds::at_most(2);
        let first = fds.take().expect("nobody has taken any");
        let second = fds.clone().take();
        assert!(second.is_some());
        assert!(fds.take().is_none(), "both are in use");
        drop(first);
        assert_eq!(fds.used(), 1);
        assert!(fds.take().is_some());
    }

    #[test]
    fn a_limit_that_was_too_high_comes_back_slowly() {
        let fds = DirectoryFds::at_most(1_000);
        let taken: Vec<_> = (0..800).map(|_| fds.take()).collect();
        fds.run_out(at(100));
        assert_eq!(fds.limit(), 600);
        fds.fit(OpenFileLimits { process: 10_240, system: None });
        assert_eq!(fds.limit(), 600);
        fds.run_out(at(110));
        assert_eq!(fds.limit(), 600, "nobody has given back any yet");
        drop(taken);
        let limit_at = |secs| {
            fds.recover(at(secs));
            fds.limit()
        };
        assert_eq!([169, 170, 200, 230].map(limit_at), [600, 750, 750, 937]);
        assert_eq!(
            [50, 109, 110].map(limit_at),
            [937, 937, 1_000],
            "the clock went back"
        );

        fds.run_out(at(200));
        assert_eq!(fds.limit(), 0, "somebody else has all of them");
        assert_eq!(limit_at(260), 64);
    }

    #[test]
    fn the_automatic_limit_is_for_the_whole_process() {
        let [one, two] = [(); 2].map(|()| DirectoryFds::automatic());
        one.fit(OpenFileLimits { process: 400, system: None });
        let taken = one.take();
        assert_eq!((two.limit(), two.used()), (100, 1));
        drop(taken);
    }
}
