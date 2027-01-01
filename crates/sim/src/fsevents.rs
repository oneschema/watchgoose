// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! A model of macOS's FSEvents.
//!
//! The model may deliver fewer events than the real FSEvents service, but it shouldn't
//! deliver one that the real service doesn't. Otherwise tests could pass even when gander
//! depends on an event that never arrives.
// </llm-prose>

use crate::{
    dirs::SimDirs,
    fs::{Dirent, Effect, Replaced, SimFs},
    kqueue::SimKqueue,
    owed::{Report, Sign},
    platform::SimPlatform,
    world::SharedWorld,
};
use std::collections::{BTreeSet, VecDeque};
use watchgoose_core::{
    errno::Errno,
    fsevents::{Cookie, Fsevents, StreamEvent, StreamSys, Wait},
    path::{Name, RelPath},
    stat::Ino,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeRule {
    Never,
    // <llm-prose>
    /// The earlier queued event becomes `NameChanged` if the new one is, because FSEvents
    /// combines the flags of merged events.
    // </llm-prose>
    IntoEarlier,
}

// <llm-prose>
/// Selects which case spelling simulated programs use on a case-insensitive volume.
///
/// When a program deletes or renames `d/a` as `D/A`, the event reports `d/A`.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spelling {
    AsListed,
    Swapped,
}

// <llm-prose>
/// Controls which events the model drops without queueing `MustScan`.
///
/// It never drops a cookie's event, so a sync can't tell anything is missing.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissingEvents {
    Nothing,
    EveryOther,
    Everything,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct EventNumber(u64);

#[derive(Clone, Debug)]
pub struct FseventsKernel {
    queue: VecDeque<(EventNumber, StreamEvent)>,
    next_number: u64,
    sent: Vec<(RelPath, Option<EventNumber>)>,
    reported: u64,
    // <llm-prose>
    /// macOS usually generates no event when the last link of a file that had two is
    /// deleted, and sometimes none when it's closed after a write, so the model delivers
    /// neither. We remove an inode with its last link because inode numbers can be
    /// reused.
    // </llm-prose>
    linked: BTreeSet<Ino>,
    pub queue_limit: usize,
    pub merge: MergeRule,
    pub time_out: bool,
    pub(crate) time_outs: usize,
    // <llm-prose>
    /// Sets how many of the newest queued events a new cookie's event is placed ahead of,
    /// because FSEvents can reorder events this way.
    // </llm-prose>
    pub cookie_overtakes: usize,
    pub missing: MissingEvents,
    pub spelling: Spelling,
    next_cookie: u64,
}

impl FseventsKernel {
    pub fn take_events(&mut self) -> Vec<StreamEvent> {
        self.queue.drain(..).map(|(_, event)| event).collect()
    }

    // <llm-prose>
    /// Reports dropped events below `path` without removing any events. To drop events
    /// too, set `missing` before making changes.
    // </llm-prose>
    pub fn report_dropped_below(&mut self, path: RelPath) {
        self.enqueue(StreamEvent::MustScan(path));
    }

    pub(crate) fn was_linked(&self, ino: Ino) -> bool {
        self.linked.contains(&ino)
    }

    pub(crate) fn names_change(&self, effect: &Effect) -> bool {
        if let Effect::Removed { entry, freed: true } = effect {
            !self.was_linked(entry.ino)
        } else {
            true
        }
    }

    pub(crate) fn reports(&self) -> Vec<Report> {
        let sent = self.sent.iter().filter_map(|(path, event)| {
            Some(Report { path: path.clone(), sign: Sign::NamedBy((*event)?) })
        });
        sent.collect()
    }

    pub(crate) fn sent_events(&self) -> Vec<Option<EventNumber>> {
        self.sent.iter().map(|(_, event)| *event).collect()
    }

    pub(crate) fn event_about(&self, path: &RelPath) -> Option<EventNumber> {
        let mut sent = self.sent.iter();
        sent.find(|(sent, _)| sent == path).and_then(|(_, event)| *event)
    }

    pub(crate) fn deliver(&mut self, fs: &SimFs, effect: &Effect) {
        self.sent.clear();
        match effect {
            Effect::Created(entry) => self.name_changed(fs, effect, entry),
            Effect::Linked(entry) => {
                self.linked.insert(entry.ino);
                self.name_changed(fs, effect, entry);
            }
            Effect::Removed { entry, freed } => {
                let had_links = *freed && self.linked.remove(&entry.ino);
                if !had_links {
                    self.name_changed(fs, effect, entry);
                }
            }
            Effect::Renamed { from, to, replaced } => {
                if let Some(Replaced { entry, freed: true }) = replaced {
                    self.linked.remove(&entry.ino);
                }
                self.name_changed(fs, effect, from);
                self.name_changed(fs, effect, to);
            }
            Effect::Exchanged { a, b } => {
                self.name_changed(fs, effect, a);
                self.name_changed(fs, effect, b);
            }
            // <llm-prose>
            // Real FSEvents delivers mount and unmount events, but the model omits them.
            // </llm-prose>
            Effect::ClosedAfterDelete(_)
            | Effect::MountChanged(_)
            | Effect::UnmountAttempted
            | Effect::RolledBack => {}
            // <llm-prose>
            // macOS generates no event for a write while the file is still open.
            // </llm-prose>
            Effect::WrittenWhileOpen(_) | Effect::WrittenWithoutName(_) => {}
            // <llm-prose>
            // Real FSEvents reports the file's name at close time. With several hard
            // links, it can report any link's name or generate no event at all, so the
            // model delivers none.
            // </llm-prose>
            Effect::ClosedAfterWrite(ino) => {
                if self.linked.contains(ino) {
                    return;
                }
                let paths = fs.paths_of(*ino).into_iter();
                for path in paths.filter_map(|path| path.relative_to_root()) {
                    self.push(StreamEvent::Changed(path));
                }
            }
            Effect::Written(entry) | Effect::AttributesChanged(entry) => {
                for path in reported_paths(fs, entry) {
                    self.push(StreamEvent::Changed(path));
                }
            }
        }
    }

    fn name_changed(&mut self, fs: &SimFs, effect: &Effect, entry: &Dirent) {
        for path in reported_paths(fs, entry) {
            self.push(StreamEvent::NameChanged(self.spelled(effect, entry, &path)));
        }
    }

    pub(crate) fn unread(&self) -> impl Iterator<Item = EventNumber> {
        self.queue.iter().map(|(number, _)| *number)
    }

    fn push(&mut self, event: StreamEvent) {
        let path = path_of(&event).cloned();
        let number = self.send(event);
        self.sent.extend(path.map(|path| (path, number)));
    }

    fn enqueue(&mut self, event: StreamEvent) -> EventNumber {
        let number = self.new_number();
        self.queue.push_back((number, event));
        number
    }

    fn new_number(&mut self) -> EventNumber {
        self.next_number += 1;
        EventNumber(self.next_number)
    }

    // <llm-prose>
    /// Returns the event number that notifies gander of this change, which can be an
    /// earlier merged event or a `MustScan`.
    // </llm-prose>
    fn send(&mut self, event: StreamEvent) -> Option<EventNumber> {
        if self.merge == MergeRule::IntoEarlier
            && let Some(earlier) = self.merge_into_earlier(&event)
        {
            return Some(earlier);
        }
        let is_missing = match (self.missing, &event) {
            (_, StreamEvent::Cookie(_)) | (MissingEvents::Nothing, _) => false,
            (MissingEvents::EveryOther, _) => self.reported % 2 == 1,
            (MissingEvents::Everything, _) => true,
        };
        self.reported += 1;
        if is_missing {
            return None;
        }
        if self.queue.len() < self.queue_limit {
            return Some(self.enqueue(event));
        }
        match self.queue.back() {
            Some((number, StreamEvent::MustScan(path))) if path.is_root() => {
                Some(*number)
            }
            Some(_) | None => Some(self.enqueue(StreamEvent::MustScan(RelPath::root()))),
        }
    }

    // <llm-prose>
    /// We haven't measured an exchange or a rename that replaces a file, and assume they
    /// behave like other renames.
    // </llm-prose>
    pub(crate) fn spelled(
        &self,
        effect: &Effect,
        entry: &Dirent,
        path: &RelPath,
    ) -> RelPath {
        let is_programs = match effect {
            Effect::Removed { .. } | Effect::Exchanged { .. } => true,
            Effect::Renamed { from, to, replaced } => {
                // <llm-prose>
                // A rename from `a` to `A` has to spell both names exactly, or it
                // wouldn't change the case.
                // </llm-prose>
                let only_changes_case =
                    from.dir == to.dir && swap_case(&from.name) == to.name;
                !only_changes_case && (entry == from || replaced.is_some())
            }
            Effect::Created(_)
            | Effect::Linked(_)
            | Effect::MountChanged(_)
            | Effect::UnmountAttempted
            | Effect::RolledBack
            | Effect::Written(_)
            | Effect::WrittenWhileOpen(_)
            | Effect::WrittenWithoutName(_)
            | Effect::ClosedAfterWrite(_)
            | Effect::ClosedAfterDelete(_)
            | Effect::AttributesChanged(_) => false,
        };
        match (self.spelling, path.split_last()) {
            (Spelling::Swapped, Some((dir, name))) if is_programs => {
                dir.join(&swap_case(&name))
            }
            (Spelling::AsListed | Spelling::Swapped, _) => path.clone(),
        }
    }

    fn push_cookie(&mut self, cookie: Cookie) {
        let overtaken = self.cookie_overtakes.min(self.queue.len());
        if overtaken > 0 {
            let position = self.queue.len() - overtaken;
            let number = self.new_number();
            self.queue.insert(position, (number, StreamEvent::Cookie(cookie)));
        } else {
            self.push(StreamEvent::Cookie(cookie));
        }
    }

    fn merge_into_earlier(&mut self, event: &StreamEvent) -> Option<EventNumber> {
        let path = path_of(event)?;
        let mut queue = self.queue.iter_mut();
        let (number, earlier) = queue.find(|(_, old)| path_of(old) == Some(path))?;
        if let StreamEvent::NameChanged(path) = event {
            *earlier = StreamEvent::NameChanged(path.clone());
        }
        Some(*number)
    }
}

impl Default for FseventsKernel {
    fn default() -> Self {
        Self {
            queue: VecDeque::new(),
            next_number: 0,
            sent: Vec::new(),
            reported: 0,
            linked: BTreeSet::new(),
            queue_limit: usize::MAX,
            merge: MergeRule::Never,
            time_out: false,
            time_outs: 0,
            cookie_overtakes: 0,
            missing: MissingEvents::Nothing,
            spelling: Spelling::AsListed,
            next_cookie: 0,
        }
    }
}

pub fn swap_case(name: &Name) -> Name {
    let swapped: Vec<u8> = name
        .as_bytes()
        .iter()
        .map(|b| {
            if b.is_ascii_lowercase() {
                b.to_ascii_uppercase()
            } else {
                b.to_ascii_lowercase()
            }
        })
        .collect();
    Name::new(&swapped).expect("changing case keeps a name valid")
}

fn asks_for_everything(event: &StreamEvent) -> bool {
    match event {
        StreamEvent::MustScan(path) => path.is_root(),
        StreamEvent::NameChanged(_)
        | StreamEvent::MountChanged(_)
        | StreamEvent::Changed(_)
        | StreamEvent::Cookie(_) => false,
    }
}

fn path_of(event: &StreamEvent) -> Option<&RelPath> {
    match event {
        StreamEvent::NameChanged(path)
        | StreamEvent::MountChanged(path)
        | StreamEvent::Changed(path) => Some(path),
        StreamEvent::MustScan(_) | StreamEvent::Cookie(_) => None,
    }
}

fn reported_paths(fs: &SimFs, entry: &Dirent) -> Vec<RelPath> {
    if fs.is_remote(entry.dir) {
        return Vec::new();
    }
    fs.paths_in_root(&entry.place())
}

#[derive(Clone, Debug)]
pub struct SimStream {
    world: SharedWorld,
}

impl SimStream {
    pub fn new(world: SharedWorld) -> Self {
        Self { world }
    }
}

impl StreamSys for SimStream {
    fn create_cookie(&mut self) -> Result<Cookie, Errno> {
        let mut world = self.world.borrow_mut();
        world.enter_call(format_args!("create cookie"))?;
        // <llm-prose>
        // The real `create_cookie` briefly uses a file descriptor, so we have to fail if
        // none is available.
        // </llm-prose>
        drop(world.take_descriptor()?);
        world.fsevents.next_cookie += 1;
        let cookie = Cookie(world.fsevents.next_cookie);
        world.fsevents.push_cookie(cookie);
        Ok(cookie)
    }

    fn remove_cookie(&mut self, _cookie: Cookie) {}

    fn wait_events(&mut self, events: &mut Vec<StreamEvent>) -> Wait {
        let mut world = self.world.borrow_mut();
        // <llm-prose>
        // Neither `wait_events` nor `arrived_events` can return an error, so we discard
        // any injected error.
        // </llm-prose>
        let _ = world.enter_call(format_args!("wait for events"));
        if world.fsevents.time_out {
            world.fsevents.time_outs += 1;
            return Wait::TimedOut;
        }
        // <llm-prose>
        // We return only one event per call so events behind a cookie stay queued and
        // arrive late (see `cookie_overtakes`).
        // </llm-prose>
        match world.fsevents.queue.pop_front() {
            Some((_, event)) => {
                world.overflows_read += usize::from(asks_for_everything(&event));
                events.push(event);
                Wait::Received
            }
            None => {
                world.fsevents.time_outs += 1;
                Wait::TimedOut
            }
        }
    }

    fn arrived_events(&mut self, events: &mut Vec<StreamEvent>) {
        let mut world = self.world.borrow_mut();
        let _ = world.enter_call(format_args!("take events"));
        let arrived = world.fsevents.take_events();
        world.overflows_read +=
            arrived.iter().filter(|event| asks_for_everything(event)).count();
        events.extend(arrived);
    }
}

impl SimPlatform for Fsevents<SimDirs, SimStream, SimKqueue> {
    fn reports_names(&self, path: &RelPath) -> bool {
        self.reports_names(path)
    }
}
