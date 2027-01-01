// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Tests for the requests module's memory rules, run against a fake kernel.
//!
//! The tests run in an ordinary nextest run (where `random_sequences_keep_the_rule` tries
//! 2,000 seeds instead of 40, and `with_hegel` exists only without Miri) as well as under
//! Miri. Only the tests in `must_fail_under_miri` need Miri. The fake kernel is built so
//! that Miri can find violations of the memory rule, doing what the `Kernel` trait allows
//! as late as it allows:
//!
//! - Starting a request spawns a thread that writes to the block, matching the real call.
//! - Ending a request spawns another thread that writes the records.
//! - The test thread joins neither writer until it takes the request's packet, so Miri
//!   flags any earlier access to the block by our code as a data race regardless of
//!   thread timing.
//! - At the end of a test, the fake writes to every block whose packet was never taken,
//!   so Miri reports a use-after-free if one was freed.
//!
//! Only the test thread touches the fake's own state, so it adds no synchronization
//! between the test thread and the writers.
//!
//! Tests in `must_fail_under_miri` plant mistakes that cause undefined behavior. They are
//! ignored, exist only under Miri, and must each fail with "Undefined Behavior".
//!
//! To run the tests under Miri with both of its aliasing models:
//!
//! ```text
//! MIRIFLAGS="-Zmiri-ignore-leaks" \
//!     cargo +nightly miri nextest run -p watchgoose-sys -E 'test(requests::)'
//! MIRIFLAGS="-Zmiri-ignore-leaks -Zmiri-tree-borrows" \
//!     cargo +nightly miri nextest run -p watchgoose-sys -E 'test(requests::)'
//! ```
//!
//! With `--run-ignored only -E 'test(must_fail_under_miri)'`, every test must fail. We
//! ignore leaks because the module leaks blocks when a packet never arrives, and the
//! tests count live blocks themselves.
// </llm-prose>

#![cfg_attr(
    target_os = "illumos",
    expect(clippy::missing_const_for_thread_local, reason = "a false positive")
)]

use super::*;
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Mutex, MutexGuard, PoisonError},
    thread::{self, JoinHandle},
};

thread_local! {
    static LIVE_BLOCKS: Cell<isize> = const { Cell::new(0) };
}

pub(super) fn count_block(change: isize) {
    LIVE_BLOCKS.set(LIVE_BLOCKS.get() + change);
}

// --- Planted mistakes ---

pub(super) mod planted {
    use super::super::InFlight;
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Mistake {
        ReadsWhilePending,
        FreesAfterClose,
        AcceptsAnyPacket,
        ClosesTwice,
        TakesZeroBytesAsNothing,
        ParsesToTheCapacity,
        LosesEveryBatch,
        DiesOnEveryBatch,
        PanicsInDrop,
        PanicsInLatePoll,
    }

    thread_local! {
        static MISTAKE: Cell<Option<Mistake>> = const { Cell::new(None) };
    }

    pub(crate) fn plant(mistake: Mistake) {
        MISTAKE.set(Some(mistake));
    }

    pub(crate) fn unplant() {
        MISTAKE.set(None);
    }

    fn makes(mistake: Mistake) -> bool {
        MISTAKE.get() == Some(mistake)
    }

    pub(crate) fn while_pending(block: &InFlight) {
        if makes(Mistake::ReadsWhilePending) {
            // <llm-prose>
            // SAFETY: none. This is undefined behavior on purpose, because the kernel may be
            // writing this field (I-KERNEL). Only a test in `must_fail_under_miri` plants
            // this mistake.
            // </llm-prose>
            let internal = unsafe { (*block.block.as_ptr()).overlapped.internal };
            std::hint::black_box(internal);
        }
    }

    pub(crate) fn before_closing<D>(directory: &D) {
        if makes(Mistake::ClosesTwice) {
            // <llm-prose>
            // SAFETY: `directory` is a reference, so it is aligned, valid for reads, and
            // points to an initialized value. Dropping the copy runs `Drop` twice on the
            // same value. Only `a_second_close_is_noticed` plants this mistake, where `D`
            // is `FakeDirectory`. Its fields (`u64` and `Fake`, which wraps
            // `&'static Mutex<State>`) are `Copy` with no drop glue, and
            // `FakeDirectory::drop` uses them to call `State::close`: the first drop (of
            // the copy) closes the handle in the fake's state and ends its request if
            // there is one, and the second drop (of the original) records a violation and
            // does nothing else. Both drops only read the `u64` and the
            // `&'static Mutex<State>`, and free nothing, so dropping both copies is
            // sound.
            // </llm-prose>
            drop(unsafe { std::ptr::read(directory) });
        }
    }

    pub(crate) fn after_the_close(block: InFlight) -> InFlight {
        if makes(Mistake::FreesAfterClose) {
            // <llm-prose>
            // SAFETY: none. This is undefined behavior on purpose, because the request's packet
            // wasn't taken, so the block is the kernel's. Only a test in
            // `must_fail_under_miri` plants this mistake.
            // </llm-prose>
            drop(unsafe { Box::from_raw(block.block.as_ptr()) });
        }
        block
    }

    pub(crate) fn accepts_any_packet() -> bool {
        makes(Mistake::AcceptsAnyPacket)
    }

    pub(crate) fn takes_zero_bytes_as_nothing() -> bool {
        makes(Mistake::TakesZeroBytesAsNothing)
    }

    pub(crate) fn parses_to_the_capacity() -> bool {
        makes(Mistake::ParsesToTheCapacity)
    }

    pub(crate) fn loses_every_batch() -> bool {
        makes(Mistake::LosesEveryBatch)
    }

    pub(crate) fn dies_on_every_batch() -> bool {
        makes(Mistake::DiesOnEveryBatch)
    }

    pub(crate) fn in_drop() {
        assert!(!makes(Mistake::PanicsInDrop), "a planted panic in the watch's drop");
    }

    pub(crate) fn in_late_poll() {
        assert!(!makes(Mistake::PanicsInLatePoll), "a planted panic in the late poll");
    }
}

use planted::Mistake;

// --- The fake kernel ---

struct Raw<T>(*mut T);

impl<T> Clone for Raw<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Raw<T> {}

// <llm-prose>
// SAFETY: a `Raw` is only an address, and moving one accesses nothing. Each access through
// it is in an `unsafe` block, which has to show that no other thread accesses the memory at
// the same time. `T` is only `Overlapped` or `u32`, which are `Send`.
// </llm-prose>
unsafe impl<T> Send for Raw<T> {}

// <llm-prose>
// Outside Miri, we touch only the first and last unit so the many leaked blocks in a test
// run don't all become resident memory.
// </llm-prose>
fn touched(units: usize) -> Vec<usize> {
    if cfg!(miri) { (0..units).collect() } else { vec![0, units - 1] }
}

struct Request {
    overlapped: Raw<Overlapped>,
    buffer: Raw<u32>,
    units: usize,
    writers: Vec<JoinHandle<()>>,
}

impl Request {
    // <llm-prose>
    // The real call stores "pending" in `Overlapped` and touches the buffer's pages, so
    // the fake does both on another thread. Only `read_changes` may call this, with its
    // own arguments.
    // </llm-prose>
    fn start(overlapped: *mut Overlapped, buffer: *mut u32, units: usize) -> Self {
        let (overlapped, buffer) = (Raw(overlapped), Raw(buffer));
        let writer = thread::spawn(move || {
            let (overlapped, buffer) = (overlapped, buffer);
            // <llm-prose>
            // SAFETY: these arguments come from `read_changes`.
            //
            // - By its contract, both pointers are aligned, valid for reads and writes,
            //   and point to initialized memory, and `touched` returns indexes below
            //   `units`.
            // - Until the packet is returned, the caller neither accesses nor frees the
            //   memory (and if the packet is never returned, that holds forever).
            //   `dequeue` joins this thread before returning the packet.
            // - The fake's other writes happen after this thread is joined.
            // - `Plan::refusal_still_writes` breaks this on purpose for a test in
            //   `must_fail_under_miri`.
            // </llm-prose>
            unsafe {
                let whole = overlapped.0.read();
                overlapped.0.write(Overlapped { internal: 0x103, ..whole });
                for unit in touched(units) {
                    let unit = buffer.0.add(unit);
                    unit.write(unit.read());
                }
            }
        });
        Self { overlapped, buffer, units, writers: vec![writer] }
    }

    fn write_records(&mut self, units: Vec<u32>) {
        assert!(units.len() <= self.units, "the fake checks the size before");
        let buffer = self.buffer;
        // <llm-prose>
        // The kernel's own writes don't race with each other, so this thread waits for
        // the earlier ones.
        // </llm-prose>
        let earlier = std::mem::take(&mut self.writers);
        self.writers.push(thread::spawn(move || {
            let buffer = buffer;
            for writer in earlier {
                writer.join().expect("a writer doesn't panic");
            }
            for (index, unit) in units.into_iter().enumerate() {
                // <llm-prose>
                // SAFETY: `buffer` comes from `read_changes`, whose contract guarantees
                // it is aligned and valid for writes of `self.units` units, and the
                // assert above keeps `index` below that. This thread has joined the
                // earlier writers, and `dequeue` joins this one before returning the
                // packet, so nothing else accesses the buffer now (see `start`).
                // </llm-prose>
                unsafe { buffer.0.add(index).write(unit) };
            }
        }));
    }

    fn join(&mut self) {
        for writer in self.writers.drain(..) {
            writer.join().expect("a writer doesn't panic");
        }
    }

    fn write_late(mut self) {
        self.join();
        let (overlapped, buffer, units) = (self.overlapped, self.buffer, self.units);
        let writer = thread::spawn(move || {
            let (overlapped, buffer) = (overlapped, buffer);
            // <llm-prose>
            // SAFETY: this request's packet was never returned, and `finish` has taken
            // the request so it never will be. By `read_changes`'s contract, the memory
            // therefore stays valid and exclusively the kernel's forever. We joined all
            // earlier writers above, and `touched` returns indexes below `units`. A test
            // in `must_fail_under_miri` breaks this on purpose.
            // </llm-prose>
            unsafe {
                (&raw mut (*overlapped.0).internal_high).write(7);
                (&raw mut (*overlapped.0).internal).write(0);
                for unit in touched(units) {
                    buffer.0.add(unit).write(0xdead_beef);
                }
            }
        });
        writer.join().expect("a writer doesn't panic");
        // <llm-prose>
        // Nothing else can free this block anymore, so the fake frees it here. That keeps
        // long test runs from holding thousands of blocks, and under Miri it catches a
        // block that was already freed.
        //
        // SAFETY: `Box::from_raw` requires a pointer from `Box::into_raw` pointing to a
        // valid `Block` that nothing else uses or frees:
        //
        // - `overlapped` is the address of the whole block with `Box::into_raw`'s
        //   provenance, because `Watch::start` passes `InFlight::overlapped`, which only
        //   casts the block's pointer.
        // - Only `InFlight::into_box` could free the block, and it needs the packet,
        //   which is never returned (see above).
        // - All writers have been joined. They wrote integers, and every bit pattern is a
        //   valid `Block`.
        // </llm-prose>
        drop(unsafe { Box::from_raw(overlapped.0.cast::<Block>()) });
    }
}

enum End {
    Records(Vec<Record>),
    Overflow,
    Cleanup,
    Cancelled,
    Failed,
}

enum EndKind {
    Change,
    Closing,
}

struct Queued {
    request: Option<Request>,
    outcome: FakeOutcome,
    delay: usize,
}

#[derive(Clone, Copy)]
enum FakeOutcome {
    Bytes(u32),
    Failed,
}

#[derive(Default)]
struct Directory {
    port: u64,
    is_open: bool,
    gathered: Vec<Record>,
    has_overflowed: bool,
    request: Option<Request>,
}

#[derive(Default)]
struct Port {
    directory: u64,
    is_open: bool,
    queue: VecDeque<Queued>,
}

#[derive(Default)]
struct Plan {
    refuses_start: bool,
    refusal_still_writes: bool,
    panics_in_start: bool,
    panics_in_dequeue: bool,
    fails_request: bool,
    fails_port: bool,
    delay: usize,
    never_ends_cancelled: bool,
}

#[derive(Default)]
struct State {
    next_id: u64,
    open: BTreeSet<u64>,
    directories: BTreeMap<u64, Directory>,
    ports: BTreeMap<u64, Port>,
    newest_directory: u64,
    abandoned: Vec<Request>,
    violations: Vec<String>,
    plan: Plan,
    // <llm-prose>
    // Directories that have had a reason to report a loss or die since the test last
    // checked: an overflow, refusal, failure, foreign packet, or panic.
    // </llm-prose>
    troubled: BTreeSet<u64>,
}

// <llm-prose>
// The smallest buffer size the module is built with, so gathered records always fit in a
// request.
// </llm-prose>
const GATHERED_UNITS: usize = 1 << 8;

fn units_of(record: &Record) -> usize {
    3 + record.name.len().div_ceil(2)
}

fn encode(records: &[Record]) -> (Vec<u32>, usize) {
    let mut units = Vec::new();
    for (index, record) in records.iter().enumerate() {
        let size = units_of(record);
        let next = if index + 1 == records.len() { 0 } else { size * 4 };
        units.extend([next as u32, record.action, (record.name.len() * 2) as u32]);
        for pair in record.name.chunks(2) {
            let high = pair.get(1).copied().unwrap_or(0xffff);
            units.push(u32::from(pair[0]) | u32::from(high) << 16);
        }
    }
    let last = records.last().expect("a batch has a record");
    let bytes = (units.len() - units_of(last)) * 4 + 12 + last.name.len() * 2;
    (units, bytes)
}

impl State {
    fn new_handle(&mut self) -> u64 {
        self.next_id += 1;
        self.open.insert(self.next_id);
        self.next_id
    }

    fn end(&mut self, directory: u64, mut request: Request, end: End) {
        match end {
            End::Overflow | End::Failed => {
                self.troubled.insert(directory);
            }
            End::Records(_) | End::Cleanup | End::Cancelled => {}
        }
        let end_kind = match end {
            End::Records(_) | End::Overflow | End::Failed => EndKind::Change,
            End::Cleanup | End::Cancelled => EndKind::Closing,
        };
        let outcome = match end {
            End::Records(records) => {
                let (units, bytes) = encode(&records);
                request.write_records(units);
                FakeOutcome::Bytes(bytes as u32)
            }
            End::Overflow | End::Cleanup => FakeOutcome::Bytes(0),
            End::Failed | End::Cancelled => FakeOutcome::Failed,
        };
        let port = self.directories[&directory].port;
        let port = self.ports.get_mut(&port).expect("the port was made");
        if port.is_open {
            // <llm-prose>
            // Only a closed or canceled request's packet can arrive late. A change's
            // packet is already queued when the change returns, which the barrier relies
            // on.
            // </llm-prose>
            let delay = match end_kind {
                EndKind::Change => 0,
                EndKind::Closing => std::mem::take(&mut self.plan.delay),
            };
            port.queue.push_back(Queued { request: Some(request), outcome, delay });
        } else {
            self.abandoned.push(request);
        }
    }

    fn change(&mut self, directory: u64, records: Vec<Record>) {
        let Some(state) = self.directories.get_mut(&directory) else { return };
        if !state.is_open {
            return;
        }
        let mut records = VecDeque::from(records);
        if let Some(request) = state.request.take() {
            let first = records.pop_front().expect("a change has a record");
            let end = if std::mem::take(&mut self.plan.fails_request) {
                End::Failed
            } else {
                End::Records(vec![first])
            };
            self.end(directory, request, end);
        }
        let state = self.directories.get_mut(&directory).expect("it was just there");
        state.gathered.extend(records);
        let gathered: usize = state.gathered.iter().map(units_of).sum();
        if gathered > GATHERED_UNITS {
            state.gathered.clear();
            state.has_overflowed = true;
        }
    }

    fn close(&mut self, id: u64) {
        if !self.open.remove(&id) {
            self.violations.push(format!("handle {id} was closed twice"));
            return;
        }
        if let Some(directory) = self.directories.get_mut(&id) {
            directory.is_open = false;
            // <llm-prose>
            // Closing the last handle ends the request with zero bytes.
            // </llm-prose>
            if let Some(request) = directory.request.take() {
                self.end(id, request, End::Cleanup);
            }
        } else if let Some(port) = self.ports.get_mut(&id) {
            port.is_open = false;
            let queued = std::mem::take(&mut port.queue);
            self.abandoned.extend(queued.into_iter().filter_map(|queued| queued.request));
        }
    }
}

#[derive(Clone, Copy)]
struct Fake(&'static Mutex<State>);

struct FakeDirectory {
    id: u64,
    fake: Fake,
}

struct FakePort {
    id: u64,
    fake: Fake,
}

impl Drop for FakeDirectory {
    fn drop(&mut self) {
        self.fake.state().close(self.id);
    }
}

impl Drop for FakePort {
    fn drop(&mut self) {
        self.fake.state().close(self.id);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Ledger {
    violations: Vec<String>,
    open_handles: usize,
    never_taken: usize,
}

impl Fake {
    fn new() -> Self {
        Self(Box::leak(Box::default()))
    }

    // <llm-prose>
    // We ignore a poisoned lock so handles can still be closed while a failed test
    // unwinds.
    // </llm-prose>
    fn state(&self) -> MutexGuard<'static, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn plans_a_panic(&self) -> bool {
        let plan = &self.state().plan;
        plan.panics_in_start || plan.panics_in_dequeue
    }

    fn take_trouble(&self, directory: &FakeDirectory) -> bool {
        self.state().troubled.remove(&directory.id)
    }

    fn is_open(&self, directory: &FakeDirectory) -> bool {
        self.state().open.contains(&directory.id)
    }

    fn plan(&self, change: impl FnOnce(&mut Plan)) {
        change(&mut self.state().plan);
    }

    fn change(&self, records: Vec<Record>) {
        let mut state = self.state();
        let directory = state.newest_directory;
        state.change(directory, records);
    }

    fn send_foreign_packet(&self) {
        let mut state = self.state();
        let directory = state.newest_directory;
        let Some(port) =
            state.directories.get(&directory).map(|directory| directory.port)
        else {
            return;
        };
        let port = state.ports.get_mut(&port).expect("the port was made");
        if port.is_open {
            let outcome = FakeOutcome::Bytes(0);
            port.queue.push_back(Queued { request: None, outcome, delay: 0 });
        }
    }

    fn finish(self) -> Ledger {
        let mut state = self.state();
        let mut left = std::mem::take(&mut state.abandoned);
        for directory in state.directories.values_mut() {
            left.extend(directory.request.take());
        }
        for port in state.ports.values_mut() {
            left.extend(port.queue.drain(..).filter_map(|queued| queued.request));
        }
        let never_taken = left.len();
        for request in left {
            request.write_late();
        }
        Ledger {
            violations: std::mem::take(&mut state.violations),
            open_handles: state.open.len(),
            never_taken,
        }
    }
}

// <llm-prose>
// SAFETY: `Fake` upholds the `Kernel` trait's promises, except when a test sets
// `Plan::refusal_still_writes` to show why K-ERR is needed.
//
// - K-ERR: a refused start registers nothing, so it creates no writer thread and no
//   packet.
// - K-WRITES: writer threads receive the pointers when a request starts or ends, and
//   `dequeue` joins them and performs its own two writes before returning the packet.
//   `finish` writes to blocks whose packets were never returned, which K-WRITES allows
//   forever.
// - K-PACKET: a request is moved into the queue once and moved out by `dequeue`.
// - K-CLOSE: handles close in `Drop`, and the ledger records a second close.
// </llm-prose>
unsafe impl Kernel for Fake {
    type Directory = FakeDirectory;
    type Port = FakePort;

    fn open(&self, _path: &[u16]) -> io::Result<(FakeDirectory, FakePort)> {
        let mut state = self.state();
        let port = state.new_handle();
        let directory = state.new_handle();
        state
            .ports
            .insert(port, Port { directory, is_open: true, queue: VecDeque::new() });
        let opened = Directory { port, is_open: true, ..Directory::default() };
        state.directories.insert(directory, opened);
        state.newest_directory = directory;
        Ok((
            FakeDirectory { id: directory, fake: *self },
            FakePort { id: port, fake: *self },
        ))
    }

    unsafe fn read_changes(
        directory: &FakeDirectory,
        overlapped: *mut Overlapped,
        buffer: *mut u32,
        units: usize,
    ) -> io::Result<()> {
        let id = directory.id;
        let mut state = directory.fake.state();
        if !state.open.contains(&id) {
            state.violations.push(format!("a request on the closed handle {id}"));
            return Err(io::Error::other("the handle is closed"));
        }
        if std::mem::take(&mut state.plan.refuses_start) {
            state.troubled.insert(id);
            if std::mem::take(&mut state.plan.refusal_still_writes) {
                let request = Request::start(overlapped, buffer, units);
                state.abandoned.push(request);
            }
            return Err(io::Error::other("the start is refused"));
        }
        if state.directories[&id].request.is_some() {
            state.violations.push(format!("a second request on handle {id}"));
            return Err(io::Error::other("a request is outstanding"));
        }
        let request = Request::start(overlapped, buffer, units);
        let panics = std::mem::take(&mut state.plan.panics_in_start);
        if panics {
            state.troubled.insert(id);
        }
        let place = state.directories.get_mut(&id).expect("it was just there");
        if std::mem::take(&mut place.has_overflowed) {
            state.end(id, request, End::Overflow);
        } else if place.gathered.is_empty() {
            place.request = Some(request);
        } else {
            let records = std::mem::take(&mut place.gathered);
            state.end(id, request, End::Records(records));
        }
        drop(state);
        assert!(!panics, "a planned panic in the start of a request");
        Ok(())
    }

    fn dequeue(port: &FakePort) -> Dequeued {
        let mut state = port.fake.state();
        let directory = state.ports[&port.id].directory;
        if std::mem::take(&mut state.plan.panics_in_dequeue) {
            state.troubled.insert(directory);
            drop(state);
            panic!("a planned panic in a look at the port");
        }
        if std::mem::take(&mut state.plan.fails_port) {
            state.troubled.insert(directory);
            return Dequeued::Failed(io::Error::other("the port fails"));
        }
        if !state.open.contains(&port.id) {
            state.violations.push(format!("a look at the closed port {}", port.id));
            return Dequeued::Failed(io::Error::other("the port is closed"));
        }
        let queue = &mut state.ports.get_mut(&port.id).expect("the port was made").queue;
        let Some(first) = queue.front_mut() else { return Dequeued::Empty };
        if first.delay > 0 {
            first.delay -= 1;
            return Dequeued::Empty;
        }
        let Queued { request, outcome, delay: _ } =
            queue.pop_front().expect("it was just there");
        let Some(mut request) = request else {
            state.troubled.insert(directory);
            let overlapped = std::ptr::without_provenance_mut(64);
            return Dequeued::Packet { overlapped, outcome: Outcome::Bytes(0) };
        };
        request.join();
        let (bytes, status, outcome) = match outcome {
            FakeOutcome::Bytes(bytes) => (bytes, 0, Outcome::Bytes(bytes)),
            FakeOutcome::Failed => {
                (0, 0xC000_0120, Outcome::Failed(io::Error::other("the request failed")))
            }
        };
        // <llm-prose>
        // The thread taking the packet writes the result into the status block, matching
        // the real kernel.
        //
        // SAFETY: `overlapped` comes from `read_changes`, whose contract guarantees it is
        // aligned, valid for writes, and left to the kernel until this function returns
        // the packet. `request.join()` has already waited for all writer threads.
        // </llm-prose>
        unsafe {
            (&raw mut (*request.overlapped.0).internal_high).write(bytes as usize);
            (&raw mut (*request.overlapped.0).internal).write(status);
        }
        Dequeued::Packet { overlapped: request.overlapped.0, outcome }
    }

    fn cancel(directory: &FakeDirectory) {
        let id = directory.id;
        let mut state = directory.fake.state();
        let Some(request) =
            state.directories.get_mut(&id).and_then(|directory| directory.request.take())
        else {
            return;
        };
        if std::mem::take(&mut state.plan.never_ends_cancelled) {
            state.abandoned.push(request);
        } else {
            state.end(id, request, End::Cancelled);
        }
    }
}

// --- The harness ---

trait Choices {
    fn below(&mut self, limit: usize) -> usize;
}

struct Seeded(u64);

impl Choices for Seeded {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
}

fn record(number: usize) -> Record {
    let name: Vec<u16> = format!("f{number}").encode_utf16().collect();
    Record { action: 1 + (number % 5) as u32, name }
}

struct Harness {
    fake: Fake,
    reclaim: Reclaim<Fake>,
    late: Option<Late<Fake>>,
    late_notices: Arc<AtomicUsize>,
    watch: Option<Watch<Fake>>,
    expected: Vec<Record>,
    changes: usize,
    // <llm-prose>
    // Whether the last barrier reported a loss. The kernel can still hold events from
    // before that report, which the next barrier may return first.
    // </llm-prose>
    had_loss: bool,
    forgotten: usize,
    forgotten_pending: usize,
    forgotten_ready: usize,
    unplanned_panics: Vec<String>,
    blocks_before: isize,
}

impl Harness {
    fn new() -> Self {
        let late_notices = Arc::new(AtomicUsize::new(0));
        let notices = late_notices.clone();
        let on_late = Arc::new(move || {
            notices.fetch_add(1, Ordering::SeqCst);
        });
        let (reclaim, late) = reclaimer(Budget::default(), on_late);
        Self {
            fake: Fake::new(),
            reclaim,
            late: Some(late),
            late_notices,
            watch: None,
            expected: Vec::new(),
            changes: 0,
            had_loss: false,
            forgotten: 0,
            forgotten_pending: 0,
            forgotten_ready: 0,
            unplanned_panics: Vec::new(),
            blocks_before: LIVE_BLOCKS.get(),
        }
    }

    fn change(&mut self, count: usize) {
        let records: Vec<Record> =
            (self.changes..self.changes + count).map(record).collect();
        self.changes += count;
        if self.watch.is_some() {
            self.expected.extend(records.iter().cloned());
        }
        self.fake.change(records);
    }

    fn close(&mut self) {
        let watch = self.watch.take();
        let is_planned = self.fake.plans_a_panic();
        let dropped = catch_unwind(AssertUnwindSafe(|| drop(watch)));
        self.note_panic("the watch's drop", is_planned, dropped.is_err());
        self.expected.clear();
        self.had_loss = false;
    }

    fn note_panic(&mut self, what: &str, is_planned: bool, has_panicked: bool) {
        if has_panicked && !is_planned {
            self.unplanned_panics.push(what.to_owned());
        }
    }

    fn barrier(&mut self) -> Result<(), String> {
        let mut watch = match self.watch.take() {
            Some(watch) => watch,
            None => {
                self.expected.clear();
                match Watch::open(&self.fake, &[], &self.reclaim) {
                    Ok(watch) => watch,
                    Err(_) if self.reclaim.budget.count() >= LOST_REQUEST_LIMIT => {
                        return Ok(());
                    }
                    Err(error) => return Err(format!("the open failed: {error}")),
                }
            }
        };
        let mut found = Vec::new();
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let mut is_complete = true;
            for _ in 0..2 {
                watch.start()?;
                match watch.take() {
                    Batch::Nothing => break,
                    Batch::Records(records) => found.extend(records),
                    Batch::Overflow => is_complete = false,
                    Batch::Failed(error) => return Err(error),
                }
            }
            watch.start()?;
            Ok(is_complete)
        }));
        // <llm-prose>
        // Without this check, a module that lost every batch would pass. Trouble is
        // tracked per directory so another watch's trouble doesn't count here.
        // </llm-prose>
        let had_trouble = self.fake.take_trouble(watch.directory());
        let is_clean = matches!(outcome, Ok(Ok(true)));
        if is_clean == had_trouble {
            self.watch = Some(watch);
            let what = match &outcome {
                Ok(Ok(true)) => "was clean".to_owned(),
                Ok(Ok(false)) => "reported a loss".to_owned(),
                Ok(Err(error)) => format!("failed with {error}"),
                Err(_) => "panicked".to_owned(),
            };
            return Err(format!(
                "the barrier {what}, and the fake's trouble was {had_trouble}"
            ));
        }
        match outcome {
            Ok(Ok(true)) => {
                let expected = std::mem::take(&mut self.expected);
                self.watch = Some(watch);
                let is_right = if std::mem::take(&mut self.had_loss) {
                    found.ends_with(&expected)
                } else {
                    found == expected
                };
                if is_right {
                    Ok(())
                } else {
                    Err(format!("the barrier found {found:?}, and not {expected:?}"))
                }
            }
            Ok(Ok(false)) => {
                self.expected.clear();
                self.had_loss = true;
                self.watch = Some(watch);
                Ok(())
            }
            Ok(Err(_)) | Err(_) => {
                self.watch = Some(watch);
                self.close();
                Ok(())
            }
        }
    }

    fn step(&mut self, choices: &mut impl Choices) -> Result<(), String> {
        match choices.below(16) {
            0..=3 => self.change(1 + choices.below(4)),
            4..=7 => self.barrier()?,
            8 => self.close(),
            9 => {
                if let Some(watch) = self.watch.take() {
                    self.forgotten += 1;
                    match watch.opening.as_ref().map(|opening| &opening.block) {
                        Some(Slot::Kernels(_)) => self.forgotten_pending += 1,
                        Some(Slot::Ours(_)) => self.forgotten_ready += 1,
                        Some(Slot::Gone) | None => {}
                    }
                    std::mem::forget(watch);
                    self.expected.clear();
                    self.had_loss = false;
                }
            }
            10 => self.fake.plan(|plan| plan.refuses_start = true),
            11 => self.fake.plan(|plan| plan.delay = 1 + choices.below(3)),
            12 => match choices.below(4) {
                0 => self.fake.plan(|plan| plan.never_ends_cancelled = true),
                1 => self.fake.plan(|plan| plan.fails_request = true),
                2 => self.fake.plan(|plan| plan.fails_port = true),
                _ => self.fake.send_foreign_packet(),
            },
            13 => match choices.below(2) {
                0 => self.fake.plan(|plan| plan.panics_in_start = true),
                _ => self.fake.plan(|plan| plan.panics_in_dequeue = true),
            },
            14 => {
                if let Some(late) = &mut self.late {
                    let is_planned = self.fake.plans_a_panic();
                    let polled = catch_unwind(AssertUnwindSafe(|| late.poll()));
                    self.note_panic("the late poll", is_planned, polled.is_err());
                }
            }
            _ => self.change(GATHERED_UNITS / 4 + 1),
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(), String> {
        self.fake.plan(|plan| *plan = Plan::default());
        self.close();
        if let Some(mut late) = self.late.take() {
            for _ in 0..4 {
                let polled = catch_unwind(AssertUnwindSafe(|| late.poll()));
                self.note_panic("the late poll", false, polled.is_err());
            }
        }
        if !self.unplanned_panics.is_empty() {
            return Err(format!(
                "a panic that the fake didn't plan, in {:?}",
                self.unplanned_panics
            ));
        }
        let counted = self.reclaim.budget.count();
        let ledger = self.fake.finish();
        let expected = Ledger {
            violations: Vec::new(),
            open_handles: self.forgotten * 2,
            never_taken: counted + self.forgotten_pending,
        };
        // <llm-prose>
        // `self.fake.finish()` already freed every block whose packet was never taken.
        // </llm-prose>
        let blocks = LIVE_BLOCKS.get() - self.blocks_before;
        if blocks != self.forgotten_ready as isize {
            return Err(format!(
                "{blocks} blocks are left, and {} watches were forgotten with one",
                self.forgotten_ready
            ));
        }
        if ledger == expected {
            Ok(())
        } else {
            Err(format!(
                "the ledger is {ledger:?}, and not {expected:?} ({counted} counted)"
            ))
        }
    }
}

fn run(choices: &mut impl Choices, steps: usize) -> Result<(), String> {
    let mut harness = Harness::new();
    let mut outcome = Ok(());
    for _ in 0..steps {
        outcome = outcome.and_then(|()| harness.step(choices));
    }
    outcome.and(harness.finish())
}

// --- Tests that pass ---

#[test]
fn random_sequences_keep_the_rule() {
    let seeds: u64 = if cfg!(miri) { 40 } else { 2_000 };
    for seed in 1..=seeds {
        let outcome = run(&mut Seeded(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)), 40);
        outcome.unwrap_or_else(|message| panic!("seed {seed}: {message}"));
    }
}

#[cfg(not(miri))]
mod with_hegel {
    use super::*;
    use hegel::{TestCase, generators as gs};

    struct Drawn<'a>(&'a TestCase);

    impl Choices for Drawn<'_> {
        fn below(&mut self, limit: usize) -> usize {
            self.0.draw(gs::integers::<usize>().max_value(limit - 1))
        }
    }

    #[hegel::test(test_cases = 500)]
    fn drawn_sequences_keep_the_rule(tc: TestCase) {
        let steps = tc.draw(gs::integers::<usize>().max_value(60));
        run(&mut Drawn(&tc), steps).unwrap_or_else(|message| panic!("{message}"));
    }
}

#[test]
fn a_change_is_in_the_next_barrier() {
    let mut harness = Harness::new();
    harness.barrier().expect("the watch opens");
    harness.change(1);
    harness.change(3);
    harness.barrier().expect("both batches are found");
    harness.barrier().expect("nothing is left");
    assert!(harness.watch.is_some() && !harness.had_loss);
    harness.finish().expect("the books are right");
}

#[test]
fn a_refused_start_gives_the_block_back() {
    let harness = Harness::new();
    harness.fake.plan(|plan| plan.refuses_start = true);
    let mut watch = Watch::open(&harness.fake, &[], &harness.reclaim).expect("it opens");
    watch.start().expect_err("the start is refused");
    assert!(matches!(watch.take(), Batch::Failed(_)));
    watch.start().expect_err("a dead watch starts nothing");
    assert_eq!(harness.reclaim.budget.count(), 0);
    assert_eq!(LIVE_BLOCKS.get() - harness.blocks_before, 0, "the block is freed");
    drop(watch);
    harness.finish().expect("the books are right");
}

#[test]
fn a_dead_watch_keeps_its_directory_open() {
    let dies = [
        |fake: &Fake| fake.plan(|plan| plan.refuses_start = true),
        |fake: &Fake| {
            fake.plan(|plan| plan.fails_request = true);
            fake.change(vec![record(1)]);
        },
        |fake: &Fake| fake.send_foreign_packet(),
        |fake: &Fake| fake.plan(|plan| plan.fails_port = true),
        |fake: &Fake| fake.plan(|plan| plan.panics_in_start = true),
        |fake: &Fake| fake.plan(|plan| plan.panics_in_dequeue = true),
    ];
    for (case, die) in dies.into_iter().enumerate() {
        let harness = Harness::new();
        let mut watch =
            Watch::open(&harness.fake, &[], &harness.reclaim).expect("it opens");
        // <llm-prose>
        // Cases 0 and 4 die while starting a request, whereas the others need an
        // outstanding request first.
        // </llm-prose>
        if case != 0 && case != 4 {
            watch.start().expect("the first request starts");
        }
        die(&harness.fake);
        let died = catch_unwind(AssertUnwindSafe(|| match watch.take() {
            Batch::Failed(_) => true,
            Batch::Nothing | Batch::Records(_) | Batch::Overflow => {
                watch.start().is_err()
            }
        }));
        assert_eq!(
            died.is_err(),
            case >= 4,
            "case {case}: a panic only where it's planned"
        );
        assert!(died.unwrap_or(true), "case {case}: the watch dies");
        assert!(watch.start().is_err(), "case {case}: a dead watch starts nothing");
        assert!(matches!(watch.take(), Batch::Failed(_)), "case {case}");
        let directory = watch.directory();
        assert!(harness.fake.is_open(directory), "case {case}: lookups still work");
        drop(watch);
        harness.finish().unwrap_or_else(|message| panic!("case {case}: {message}"));
    }
}

#[test]
fn a_panic_in_a_start_leaks_the_block() {
    let mut harness = Harness::new();
    harness.fake.plan(|plan| plan.panics_in_start = true);
    harness.barrier().expect("the watch dies");
    assert!(harness.watch.is_none());
    assert_eq!(harness.reclaim.budget.count(), 1);
    harness.finish().expect("the books are right");
}

#[test]
fn a_late_packet_gives_the_block_back() {
    let mut harness = Harness::new();
    harness.barrier().expect("the watch opens");
    harness.close();
    assert_eq!(harness.late_notices.load(Ordering::SeqCst), 0, "the packet was there");
    harness.barrier().expect("the watch opens");
    harness.fake.plan(|plan| plan.delay = 2);
    harness.close();
    assert_eq!(harness.late_notices.load(Ordering::SeqCst), 1);
    let budget = harness.reclaim.budget.clone();
    assert_eq!(budget.count(), 1);
    let late = harness.late.as_mut().expect("the late packets have an owner");
    assert_eq!(late.poll(), 1);
    assert_eq!(late.poll(), 0);
    assert_eq!(budget.count(), 0);
    harness.finish().expect("the books are right");
}

#[test]
fn a_block_is_leaked_if_nobody_owns_the_late_packets() {
    let mut harness = Harness::new();
    harness.barrier().expect("the watch opens");
    harness.late = None;
    harness.fake.plan(|plan| plan.delay = 1);
    harness.close();
    assert_eq!(harness.reclaim.budget.count(), 1);
    harness.finish().expect("the books are right");
}

#[test]
fn no_directory_opens_once_the_budget_is_used_up() {
    let mut harness = Harness::new();
    for _ in 0..LOST_REQUEST_LIMIT {
        harness.barrier().expect("the watch opens");
        harness.fake.plan(|plan| plan.never_ends_cancelled = true);
        harness.close();
    }
    assert_eq!(harness.reclaim.budget.count(), LOST_REQUEST_LIMIT);
    let refused =
        Watch::open(&harness.fake, &[], &harness.reclaim).expect_err("the limit");
    assert_eq!(refused.raw_os_error(), Some(TOO_MANY_LOST_REQUESTS));
    harness.finish().expect("the books are right");
}

fn buffer_with(records: &[Record]) -> (Vec<u32>, usize) {
    let (units, bytes) = encode(records);
    let mut buffer = vec![0; 64];
    buffer[..units.len()].copy_from_slice(&units);
    (buffer, bytes)
}

fn named(name: &str) -> Record {
    Record { action: 1, name: name.encode_utf16().collect() }
}

// <llm-prose>
// These byte counts were measured on ReFS when creating a single file with each name.
// </llm-prose>
#[test]
fn the_last_record_ends_with_its_name() {
    for (name, measured) in
        [("a", 14), ("ab", 16), ("abc", 18), ("abcd", 20), ("abcde", 22)]
    {
        let (buffer, bytes) = buffer_with(&[named(name)]);
        assert_eq!(bytes, measured, "{name}");
        assert_eq!(parse(&buffer, bytes), Some(vec![named(name)]));
        assert_eq!(parse(&buffer, bytes - 1), None, "{name}: a name that is cut off");
    }
}

#[test]
fn records_are_read_up_to_the_returned_bytes() {
    let batch = [named("a"), named("abc"), named("ab")];
    let (mut buffer, bytes) = buffer_with(&batch);
    assert_eq!(parse(&buffer, bytes), Some(batch.to_vec()));
    let (shorter, bytes) = encode(&[named("abcd")]);
    buffer[..shorter.len()].copy_from_slice(&shorter);
    assert_eq!(parse(&buffer, bytes), Some(vec![named("abcd")]));
}

#[test]
fn records_that_arent_well_formed_are_refused() {
    let (buffer, bytes) = buffer_with(&[named("a"), named("abc")]);
    for cut in 0..bytes {
        assert_eq!(parse(&buffer, cut), None, "{cut} of {bytes} bytes");
    }
    assert_eq!(parse(&buffer, 64 * 4 + 1), None, "more bytes than the buffer has");
    let changed = |index: usize, value: u32| {
        let mut buffer = buffer.clone();
        buffer[index] = value;
        parse(&buffer, bytes)
    };
    assert_eq!(changed(0, 18), None, "a next offset that isn't a multiple of four");
    assert_eq!(changed(0, 12), None, "a next offset inside the record's name");
    assert_eq!(changed(0, 4), None, "a next offset inside the record's header");
    assert_eq!(changed(0, 1 << 20), None, "a next offset behind the bytes");
    assert_eq!(changed(2, 1), None, "an odd length of the name");
    assert_eq!(changed(2, 1 << 20), None, "a name that is longer than the bytes");
    assert_eq!(changed(2, u32::MAX - 1), None, "a length that overflows");
}

// --- Planted mistakes that an ordinary run finds ---

fn overflow_then_barrier(mistake: Mistake) -> Result<(), String> {
    planted::plant(mistake);
    let mut harness = Harness::new();
    harness.barrier()?;
    harness.change(GATHERED_UNITS / 4 + 1);
    harness.change(1);
    harness.barrier()?;
    harness.barrier()?;
    harness.finish()
}

#[test]
fn zero_bytes_taken_as_nothing_are_noticed() {
    let outcome = overflow_then_barrier(Mistake::TakesZeroBytesAsNothing);
    assert!(outcome.is_err_and(|message| message.contains("the barrier was clean")));
}

#[test]
fn parsing_up_to_the_capacity_is_noticed() {
    let batch = [named("a"), named("abc")];
    let (buffer, _) = buffer_with(&batch);
    let (_, bytes) = encode(&[named("a")]);
    assert_eq!(parse(&buffer, bytes), None);
    planted::plant(Mistake::ParsesToTheCapacity);
    assert_eq!(parse(&buffer, bytes), Some(batch.to_vec()));
}

// <llm-prose>
// Neither mistake returns wrong data, so only the fake's `troubled` tracking can catch
// them.
// </llm-prose>
#[test]
fn a_loss_or_a_death_without_a_reason_is_noticed() {
    for mistake in [Mistake::LosesEveryBatch, Mistake::DiesOnEveryBatch] {
        for before in 0..4 {
            let mut harness = Harness::new();
            harness.barrier().expect("the watch opens");
            match before {
                0 => {}
                1 => {
                    harness.fake.plan(|plan| plan.fails_port = true);
                    harness.close();
                    harness.barrier().expect("a new watch opens");
                }
                2 => {
                    harness.fake.plan(|plan| plan.fails_request = true);
                    harness.change(1);
                    let watch = harness.watch.take().expect("the watch is there");
                    std::mem::forget(watch);
                    harness.forgotten += 1;
                    harness.forgotten_pending += 1;
                    harness.expected.clear();
                    harness.barrier().expect("a new watch opens");
                }
                _ => {
                    harness.fake.plan(|plan| plan.delay = 1);
                    harness.close();
                    harness.fake.plan(|plan| plan.fails_port = true);
                    let late = harness.late.as_mut().expect("the late packets are owned");
                    late.poll();
                    harness.barrier().expect("a new watch opens");
                }
            }
            planted::plant(mistake);
            harness.change(2);
            let outcome = harness.barrier();
            planted::unplant();
            let message = outcome.expect_err("the mistake is noticed");
            assert!(
                message.contains("the fake's trouble was false"),
                "{before}: {message}"
            );
        }
    }
}

#[test]
fn a_panic_that_the_fake_didnt_plan_is_noticed() {
    for mistake in [Mistake::PanicsInDrop, Mistake::PanicsInLatePoll] {
        let mut harness = Harness::new();
        harness.barrier().expect("the watch opens");
        planted::plant(mistake);
        harness.fake.plan(|plan| plan.delay = 1);
        harness.close();
        if let Some(late) = &mut harness.late {
            let polled = catch_unwind(AssertUnwindSafe(|| late.poll()));
            harness.note_panic("the late poll", false, polled.is_err());
        }
        planted::unplant();
        let message = harness.finish().expect_err("the panic is noticed");
        assert!(message.contains("didn't plan"), "{mistake:?}: {message}");
    }
}

#[test]
fn the_late_packets_owner_knows_when_nothing_more_can_come() {
    let mut harness = Harness::new();
    harness.barrier().expect("the watch opens");
    let mut late = harness.late.take().expect("the late packets are owned");
    assert_eq!(late.poll(), 0);
    assert!(!late.is_done(), "a watch is open");
    harness.fake.plan(|plan| plan.delay = 3);
    harness.close();
    let Harness { fake, reclaim, .. } = harness;
    let budget = reclaim.budget.clone();
    assert_eq!(late.poll(), 1);
    assert!(!late.is_done(), "the `Reclaim` is still there");
    drop(reclaim);
    assert_eq!(late.poll(), 1, "the packet is still late");
    assert!(!late.is_done());
    assert_eq!(late.poll(), 0);
    assert!(late.is_done());
    assert_eq!(budget.count(), 0, "the block came back");
    let ledger = fake.finish();
    assert_eq!(
        (ledger.violations, ledger.open_handles, ledger.never_taken),
        (Vec::new(), 0, 0)
    );
}

#[test]
fn a_second_close_is_noticed() {
    planted::plant(Mistake::ClosesTwice);
    let mut harness = Harness::new();
    harness.barrier().expect("the watch opens");
    harness.close();
    let outcome = harness.finish();
    assert!(outcome.is_err_and(|message| message.contains("closed twice")));
}

// --- Planted mistakes that only Miri finds: each of these has to fail ---

#[cfg(miri)]
mod must_fail_under_miri {
    use super::*;

    #[test]
    #[ignore = "undefined behavior on purpose"]
    fn reading_while_pending() {
        planted::plant(Mistake::ReadsWhilePending);
        let mut harness = Harness::new();
        harness.barrier().expect("the watch opens");
        harness.finish().expect("the books are right");
    }

    #[test]
    #[ignore = "undefined behavior on purpose"]
    fn freeing_after_the_close() {
        planted::plant(Mistake::FreesAfterClose);
        let mut harness = Harness::new();
        harness.barrier().expect("the watch opens");
        harness.fake.plan(|plan| plan.never_ends_cancelled = true);
        harness.close();
        let _ = harness.finish();
    }

    #[test]
    #[ignore = "undefined behavior on purpose"]
    fn accepting_a_foreign_packet() {
        planted::plant(Mistake::AcceptsAnyPacket);
        let mut harness = Harness::new();
        harness.barrier().expect("the watch opens");
        harness.fake.send_foreign_packet();
        let _ = harness.barrier();
        let _ = harness.finish();
    }

    #[test]
    #[ignore = "undefined behavior on purpose"]
    fn a_kernel_that_writes_after_refusing() {
        let mut harness = Harness::new();
        harness.fake.plan(|plan| {
            plan.refuses_start = true;
            plan.refusal_still_writes = true;
        });
        harness.barrier().expect("the watch dies");
        let _ = harness.finish();
    }

    #[test]
    #[ignore = "undefined behavior on purpose"]
    fn keeping_the_box_across_the_call() {
        let fake = Fake::new();
        let (directory, port) = fake.open(&[]).expect("the fake opens");
        let mut block = Block::new();
        let overlapped = &raw mut block.overlapped;
        let buffer = (&raw mut block.buffer).cast::<u32>();
        unsafe { Fake::read_changes(&directory, overlapped, buffer, BUFFER_UNITS) }
            .expect("the request starts");
        let moved = vec![block];
        fake.change(vec![record(1)]);
        let Dequeued::Packet { .. } = Fake::dequeue(&port) else {
            panic!("the packet is there");
        };
        assert_eq!(
            parse(&moved[0].buffer, units_of(&record(1)) * 4),
            Some(vec![record(1)])
        );
    }
}
