// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Tests plant these mistakes between the Windows platform and the simulated kernel.
//! `Mistake` in `mistakes.rs` holds the ones between the platform and the engine.
// </llm-prose>

use crate::platforms::windows::sim_windows;
use std::time::Duration;
use watchgoose_core::{
    errno::Errno,
    path::RelPath,
    stat::{InoHigh, Stat, Timestamp},
    windows::{
        Action, JournalBatch, JournalId, JournalState, OpenedRoot, Packet, Usn, Windows,
        WindowsEntry, WindowsSys,
    },
};
use watchgoose_sim::{fs::ENOENT, windows::SimWindows, world::SharedWorld};

pub fn mistaken_windows(
    world: SharedWorld,
    mistake: Option<WindowsMistake>,
) -> Windows<MistakenSys> {
    Windows::new(MistakenSys {
        sys: sim_windows(world),
        mistake,
        opened: None,
        has_started: false,
        has_taken: false,
        closes_later: false,
        journal_next: None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowsMistake {
    ReadsOnce,
    TakesLossAsEmpty,
    DropsModified,
    SkipsRootComparison,
    AcceptsRefusedStart,
    IgnoresFailedPacket,
    // <llm-prose>
    /// Waits to close a dead watch's handles until a stat of the root's path succeeds.
    // </llm-prose>
    KeepsDeadHandles,
    // <llm-prose>
    /// Starts the first request at the next barrier instead of when the handles open.
    // </llm-prose>
    StartsFirstRequestLate,
    // <llm-prose>
    /// Closes a dead watch's handles while a sync may still be using them.
    // </llm-prose>
    ClosesHandlesAtOnce,
    NoJournalOnNtfs,
    // <llm-prose>
    /// Loses changes because the journal has no record for a later write through a handle
    /// that stays open, and a record can arrive after its event.
    // </llm-prose>
    DropsEventsWithJournal,
    // <llm-prose>
    /// Treats a failed journal as usable once `journal_state` succeeds, without reading
    /// it.
    // </llm-prose>
    TrustsJournalState,
    DropsParentsHighHalf,
    DropsFilesHighHalf,
}

#[derive(Debug)]
pub struct MistakenSys {
    sys: SimWindows,
    mistake: Option<WindowsMistake>,
    opened: Option<OpenedRoot>,
    has_started: bool,
    has_taken: bool,
    closes_later: bool,
    journal_next: Option<Usn>,
}

impl MistakenSys {
    fn makes(&self, mistake: WindowsMistake) -> bool {
        self.mistake == Some(mistake)
    }

    fn close_now(&mut self) {
        self.sys.close_handles();
        self.opened = None;
        self.has_started = false;
        self.has_taken = false;
        self.closes_later = false;
        self.journal_next = None;
    }

    // <llm-prose>
    /// Also drops an empty `Packet::Events`, which would otherwise count as a loss.
    // </llm-prose>
    fn drops(&self, packet: &mut Packet) -> bool {
        match packet {
            Packet::Events(events) => {
                if self.makes(WindowsMistake::DropsModified) {
                    events.retain(|event| event.action != Action::Modified);
                }
                events.is_empty()
                    || (self.journal_next.is_some()
                        && self.makes(WindowsMistake::DropsEventsWithJournal))
            }
            Packet::Lost => self.makes(WindowsMistake::TakesLossAsEmpty),
            Packet::Failed(_) => false,
        }
    }
}

impl WindowsSys for MistakenSys {
    fn now(&mut self) -> Timestamp {
        self.sys.now()
    }

    fn uptime(&mut self) -> Duration {
        self.sys.uptime()
    }

    fn stat_root_path(&mut self) -> Result<Stat, Errno> {
        let mut found = self.sys.stat_root_path()?;
        if self.closes_later {
            self.close_now();
        }
        if let Some(opened) = self.opened
            && self.makes(WindowsMistake::SkipsRootComparison)
        {
            found.id = opened.id;
        }
        Ok(found)
    }

    fn open_handles(&mut self) -> Result<OpenedRoot, Errno> {
        if self.closes_later {
            self.close_now();
        }
        let opened = self.sys.open_handles()?;
        self.opened = Some(opened);
        Ok(opened)
    }

    fn close_handles(&mut self) {
        if self.opened.is_some() && self.makes(WindowsMistake::KeepsDeadHandles) {
            self.closes_later = true;
        } else {
            self.close_now();
        }
    }

    fn start_request(&mut self) -> Result<(), Errno> {
        let is_first = !std::mem::replace(&mut self.has_started, true);
        if is_first && self.makes(WindowsMistake::StartsFirstRequestLate) {
            return Ok(());
        }
        let started = self.sys.start_request();
        if started.is_err() && !is_first {
            if self.makes(WindowsMistake::AcceptsRefusedStart) {
                return Ok(());
            }
            if self.makes(WindowsMistake::ClosesHandlesAtOnce) {
                self.close_now();
            }
        }
        started
    }

    fn take_packet(&mut self) -> Option<Packet> {
        if std::mem::take(&mut self.has_taken) && self.makes(WindowsMistake::ReadsOnce) {
            return None;
        }
        let mut packet = self.sys.take_packet()?;
        // <llm-prose>
        // We restart the request after dropping a packet so the platform still receives
        // later ones.
        // </llm-prose>
        while self.drops(&mut packet) {
            if let Err(error) = self.sys.start_request() {
                return Some(Packet::Failed(error));
            }
            packet = self.sys.take_packet()?;
        }
        if let Packet::Failed(_) = packet {
            if self.makes(WindowsMistake::IgnoresFailedPacket) {
                return None;
            }
            if self.makes(WindowsMistake::ClosesHandlesAtOnce) {
                self.close_now();
            }
        }
        self.has_taken = true;
        Some(packet)
    }

    fn stat(&mut self, path: &RelPath) -> Result<Stat, Errno> {
        self.sys.stat(path)
    }

    fn list(&mut self, path: &RelPath) -> Result<(Stat, Vec<WindowsEntry>), Errno> {
        self.sys.list(path)
    }

    fn journal_state(&mut self) -> Result<JournalState, Errno> {
        let is_ntfs =
            self.opened.is_some_and(|opened| opened.file_system.reports_every_delete());
        let state = if is_ntfs && self.makes(WindowsMistake::NoJournalOnNtfs) {
            Err(ENOENT)
        } else {
            self.sys.journal_state()
        };
        self.journal_next = state.ok().map(|state| state.next);
        state
    }

    fn read_journal(
        &mut self,
        journal: JournalId,
        from: Usn,
    ) -> Result<JournalBatch, Errno> {
        // <llm-prose>
        // The platform reads from the journal's end only to test whether a failed journal
        // works again.
        // </llm-prose>
        if self.journal_next == Some(from)
            && self.makes(WindowsMistake::TrustsJournalState)
        {
            return Ok(JournalBatch { next: from, records: Vec::new() });
        }
        let mut batch = self.sys.read_journal(journal, from)?;
        for record in &mut batch.records {
            if self.makes(WindowsMistake::DropsParentsHighHalf) {
                record.parent.ino_high = InoHigh(0);
            }
            if self.makes(WindowsMistake::DropsFilesHighHalf) {
                record.file.ino_high = InoHigh(0);
            }
        }
        Ok(batch)
    }
}
