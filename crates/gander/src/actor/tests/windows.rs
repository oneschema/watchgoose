// SPDX-License-Identifier: MPL-2.0

use super::helpers::{
    HOUR, LONG_ENOUGH_TO_SETTLE, ROOT, SECOND, create, exists, settle, simulate,
    wait_from,
};
use crate::{
    actor::{Job, Message, RootActor, RootParts, Unwatched, root_actor::Work},
    error::Error,
    events::EventSources,
    reasons::CrawlReason,
    root::RootHandle,
    runtime::now,
    schedule::Checks,
    sync::{SyncMode as QuerySync, WaitOutcome},
    view::View,
};
use std::{cell::Cell, mem, rc::Rc, sync::Arc, time::Duration};
use tokio::{
    runtime::Handle,
    sync::{Notify, oneshot},
    task::spawn_local,
    time::{Instant as PausedInstant, advance, sleep},
};
use watchgoose_core::{
    engine::Engine,
    errno::Errno,
    path::RelPath,
    platform::FileSystem,
    stat::{Stat, Timestamp},
    windows::{
        JournalBatch, JournalId, JournalState, OpenedRoot, Packet, Usn, Windows,
        WindowsEntry, WindowsSys,
    },
};
use watchgoose_sim::{
    fs::{CaseRule, Op},
    windows::{JournalLimits, SimJournal, SimWindows},
    world::{SharedWorld, System, World},
};

struct OnlyInJobs {
    sys: SimWindows,
    is_in_job: Rc<Cell<bool>>,
}

impl OnlyInJobs {
    fn file_system(&mut self) -> &mut SimWindows {
        assert!(self.is_in_job.get(), "only a job calls the file system");
        &mut self.sys
    }
}

impl WindowsSys for OnlyInJobs {
    fn now(&mut self) -> Timestamp {
        self.sys.now()
    }

    fn uptime(&mut self) -> Duration {
        self.sys.uptime()
    }

    fn take_packet(&mut self) -> Option<Packet> {
        self.sys.take_packet()
    }

    fn stat_root_path(&mut self) -> Result<Stat, Errno> {
        self.file_system().stat_root_path()
    }

    fn open_handles(&mut self) -> Result<OpenedRoot, Errno> {
        self.file_system().open_handles()
    }

    fn close_handles(&mut self) {
        self.file_system().close_handles();
    }

    fn start_request(&mut self) -> Result<(), Errno> {
        self.file_system().start_request()
    }

    fn stat(&mut self, path: &RelPath) -> Result<Stat, Errno> {
        self.file_system().stat(path)
    }

    fn list(&mut self, path: &RelPath) -> Result<(Stat, Vec<WindowsEntry>), Errno> {
        self.file_system().list(path)
    }

    fn journal_state(&mut self) -> Result<JournalState, Errno> {
        self.file_system().journal_state()
    }

    fn read_journal(
        &mut self,
        journal: JournalId,
        from: Usn,
    ) -> Result<JournalBatch, Errno> {
        self.file_system().read_journal(journal, from)
    }
}

pub(super) struct WindowsRoot {
    pub(super) world: SharedWorld,
    pub(super) root: RootHandle,
    peeks: Rc<Cell<usize>>,
    peeks_hang: Rc<Cell<bool>>,
    go_on: Rc<Notify>,
    _stop: oneshot::Sender<Unwatched>,
}

impl WindowsRoot {
    pub(super) async fn synced(setup: &[Op]) -> Self {
        let journal = SimJournal::new(JournalLimits::default());
        Self::synced_with(setup, Some(journal)).await
    }

    pub(super) async fn synced_with(setup: &[Op], journal: Option<SimJournal>) -> Self {
        let world = World::new(CaseRule::Insensitive, Duration::from_nanos(1));
        world.borrow_mut().system = System::Windows;
        world.borrow_mut().windows.file_system = FileSystem::Refs;
        world.borrow_mut().windows.journal = journal;
        for op in setup.iter().chain([&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE)]) {
            world.borrow_mut().apply(op);
        }
        let is_in_job = Rc::new(Cell::new(false));
        let sys = SimWindows::new(world.clone());
        let sys = OnlyInJobs { sys, is_in_job: is_in_job.clone() };
        let parts = RootParts {
            root: ROOT.into(),
            rules: None,
            view: Arc::new(View::new(None, now())),
            engine: Engine::new(Windows::new(sys)),
            sources: EventSources::default(),
        };
        let peeks = Rc::new(Cell::new(0));
        let peeks_hang = Rc::new(Cell::new(false));
        let go_on = Rc::new(Notify::new());
        let (count, hang, released) = (peeks.clone(), peeks_hang.clone(), go_on.clone());
        let start_job = move |job: Job<Windows<OnlyInJobs>>| {
            let is_peek = match job.work {
                Work::Peek => true,
                Work::Update { .. } => false,
            };
            count.set(count.get() + usize::from(is_peek));
            let hangs = is_peek && hang.get();
            let is_in_job = is_in_job.clone();
            let released = released.clone();
            spawn_local(async move {
                if hangs {
                    released.notified().await;
                }
                is_in_job.set(true);
                let result = job.run();
                is_in_job.set(false);
                result
            })
        };
        let (actor, root, stop) = RootActor::new(parts, Handle::current(), start_job);
        // <llm-prose>
        // Dropping the engine here would close handles outside a job and trip
        // `OnlyInJobs`.
        // </llm-prose>
        spawn_local(async move { mem::forget(actor.run().await) });
        root.sync(QuerySync::Events, None).await.expect("the root is there");
        Self { world, root, peeks, peeks_hang, go_on, _stop: stop }
    }

    pub(super) fn view(&self) -> Arc<View> {
        self.root.view().expect("the root is watched")
    }

    pub(super) async fn hang(&self) {
        self.peeks.set(0);
        self.peeks_hang.set(true);
        // <llm-prose>
        // The root's next peek can be up to a full second away.
        // </llm-prose>
        sleep(Duration::from_millis(1_100)).await;
        assert_eq!(self.peeks.get(), 1);
    }

    pub(super) fn go_on(&self) {
        self.peeks_hang.set(false);
        self.go_on.notify_one();
    }

    pub(super) async fn time_until_heard(&self, change: Op) -> Duration {
        let wait = wait_from(&self.view(), Duration::ZERO, None);
        let root = self.root.clone();
        let waiting = spawn_local(async move { root.wait(wait, Checks::Never).await });
        settle().await;
        self.world.borrow_mut().apply(&change);
        let changed = PausedInstant::now();
        assert_eq!(waiting.await.expect("no panic"), Ok(WaitOutcome::Changed));
        changed.elapsed()
    }
}

#[test]
fn on_windows_a_tick_finds_a_change() {
    simulate(async {
        let test = WindowsRoot::synced(&[create("a")]).await;
        let time = test.time_until_heard(create("b")).await;
        assert!(time <= Duration::from_millis(100), "{time:?}");
        assert!(exists(&test.view(), "b"));
    });
}

// <llm-prose>
// ReFS generates no event for a deletion while another handle to the deleted file or
// directory is open, so only the volume's change journal has it.
// </llm-prose>
#[test]
fn on_windows_a_deletion_without_an_event_is_heard_of_within_a_second() {
    simulate(async {
        let setup =
            ["d", "e"].map(|name| Op::Mkdir(format!("root/{name}").as_str().into()));
        let test = WindowsRoot::synced(&setup).await;
        for (name, idle) in [("d", Duration::ZERO), ("e", HOUR)] {
            advance(idle).await;
            settle().await;
            let remove = Op::Remove(format!("root/{name}").as_str().into());
            let time = test.time_until_heard(remove).await;
            assert!(time <= Duration::from_millis(1_050), "{name}: {time:?}");
            assert!(!exists(&test.view(), name));
        }
    });
}

#[test]
fn on_windows_a_quiet_root_peeks_once_a_second() {
    simulate(async {
        let test = WindowsRoot::synced(&[create("a")]).await;
        test.peeks.set(0);
        let before = test.view().clock();
        sleep(100 * SECOND).await;
        let peeks = test.peeks.get();
        assert!((95..=105).contains(&peeks), "{peeks} in 100 seconds");
        assert_eq!(test.view().clock(), before, "nothing is published");
    });
}

#[test]
fn on_windows_a_tick_that_doesnt_end_only_holds_up_its_own_root() {
    simulate(async {
        let stuck = WindowsRoot::synced(&[create("a")]).await;
        let other = WindowsRoot::synced(&[create("a")]).await;
        stuck.world.borrow_mut().apply(&create("b"));
        stuck.hang().await;

        let time = other.time_until_heard(create("b")).await;
        assert!(time <= Duration::from_millis(100), "{time:?}");
        let answer = other.root.sync(QuerySync::Events, None).await;
        assert!(exists(&answer.expect("the root is there"), "b"));

        let answer = stuck.root.sync(QuerySync::Events, Some(SECOND)).await;
        assert_eq!(
            answer.err(),
            Some(Error::TimedOut { root: ROOT.into(), timeout: SECOND })
        );
        assert!(!exists(&stuck.view(), "b"), "the last view is still there");
        stuck.root.ask(Message::Stats).await.expect("the root's task answers");
        assert_eq!(stuck.peeks.get(), 1, "one job at a time");
    });
}

#[test]
fn on_windows_what_callers_ask_for_during_a_tick_comes_after_it() {
    simulate(async {
        let test = WindowsRoot::synced(&[create("a")]).await;
        test.world.borrow_mut().apply(&Op::Remove("root/a".into()));
        test.root.sync(QuerySync::Events, None).await.expect("the root is there");
        assert_eq!(test.view().size().deleted, 1);
        test.hang().await;
        let root = test.root.clone();
        let crawl = spawn_local(async move { root.sync(QuerySync::Crawl, None).await });
        let root = test.root.clone();
        let forget =
            spawn_local(async move { root.forget_deleted(Duration::ZERO).await });
        settle().await;
        assert!(!crawl.is_finished() && !forget.is_finished());
        test.go_on();
        let view = crawl.await.expect("no panic").expect("the root is there");
        assert_eq!(view.crawl(), Some(CrawlReason::Requested));
        forget.await.expect("no panic").expect("the root is watched");
        assert_eq!(test.view().size().deleted, 0);
    });
}
