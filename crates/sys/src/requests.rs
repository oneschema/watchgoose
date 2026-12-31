// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Memory ownership for Windows `ReadDirectoryChangesW` requests.
//!
//! Each request hands the kernel a single allocation containing an `OVERLAPPED` and an
//! event buffer, called a _block_. The kernel writes to both after the call returns, from
//! other threads' system calls. Every `unsafe` block involved in this lives in this
//! module and in `requests/real.rs`. See "The memory of a request" in `docs/design.md`
//! for the contract and its supporting evidence.
//!
//! # The rule
//!
//! The kernel owns a block from the start of a request until its own packet is taken from
//! its own port, which returns ownership to us. A refused call returns the block
//! immediately. Any block whose packet can no longer be taken is leaked and counted in
//! `Budget`.
//!
//! # Invariants
//!
//! - **I-OWN:** A `Slot::Ours` owns its block as a `Box`, and no kernel request uses it.
//! - **I-KERNEL:** While an `InFlight` exists, no Rust reference to its block exists, and
//!   this module doesn't read, write, move, or free the block. Only `InFlight::into_box`
//!   ends this state, and only `take` and `Watch::start` call it.
//! - **I-ONE:** For each block, at most one `Box` or `InFlight` exists. `Box<Block>`
//!   isn't `Clone`, and `InFlight` is neither `Copy` nor `Clone`.
//! - **I-PORT:** A port is created together with its directory handle, belongs to a
//!   single opening, and is never exposed outside this module and `Kernel`.
//!
//! Which variant a `Slot` holds is checked only at runtime, and memory safety doesn't
//! depend on it. Only `Block::new` and `InFlight::into_box` create a `Box`, and
//! `Watch::start` gives up its `Box` before calling the kernel. Because of that, a wrong
//! slot could lose a result or leak a block, but it can't read or free a block the kernel
//! still owns.
//!
//! Neither `Opening` nor `Closed` implements `Drop`. Dropping a `Box` frees its block,
//! which I-OWN allows. Dropping an `InFlight` (for example while a panic unwinds) frees
//! nothing, and `mem::forget` also frees nothing and isn't counted.
//!
//! Safe code outside this module can't break the rule because no safe function callable
//! from the rest of the crate returns a pointer into a block or a port handle
//! (`InFlight::overlapped` and `InFlight::buffer` are private to this module), and blocks
//! change hands only inside `Watch::start` and `take`. Callers can borrow the directory
//! handle for lookups. Duplicating it would keep the request alive after close, which can
//! cause a late packet without affecting memory safety.
// </llm-prose>

#[cfg(windows)]
pub(crate) mod real;
#[cfg(test)]
mod tests;

use crate::root::LOST_REQUEST_LIMIT;
use std::{
    fmt, io,
    mem::{self, offset_of},
    ptr::NonNull,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
};
use watchy_core::errno::{TOO_MANY_LOST_REQUESTS, UNKNOWN_PACKET, WATCH_ENDED};

// <llm-prose>
/// Buffer size in 4-byte units (1 MiB on Windows). The first request on a handle fixes
/// how much the kernel gathers for it, so every request uses this size.
// </llm-prose>
pub(crate) const BUFFER_UNITS: usize = if cfg!(windows) { 1 << 18 } else { 1 << 8 };

// <llm-prose>
/// Win32's `OVERLAPPED` with integers in place of its pointer and union, so it is `Send`
/// and compiles on every operating system. `requests/real.rs` checks that the size and
/// alignment match.
// </llm-prose>
#[derive(Debug)]
#[repr(C)]
pub(crate) struct Overlapped {
    pub(crate) internal: usize,
    pub(crate) internal_high: usize,
    pub(crate) offset: u32,
    pub(crate) offset_high: u32,
    pub(crate) event: usize,
}

impl Overlapped {
    const ZERO: Self =
        Self { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event: 0 };
}

// <llm-prose>
/// The allocation handed to the kernel for a request. The buffer uses `u32` because
/// `ReadDirectoryChangesW` requires 4-byte alignment.
///
/// Every bit pattern is a valid `Block`, because it contains only integers and `repr(C)`
/// adds no padding between them (`Overlapped` ends at a multiple of four bytes).
// </llm-prose>
#[repr(C)]
pub(crate) struct Block {
    overlapped: Overlapped,
    buffer: [u32; BUFFER_UNITS],
}

impl Block {
    fn new() -> Box<Self> {
        // <llm-prose>
        // SAFETY: `Box::<MaybeUninit<Block>>::assume_init` requires an initialized
        // `Block`, meaning every byte is initialized and holds a valid value for its
        // field.
        //
        // - `Box::new_zeroed` returns memory filled with `0` bytes (per `std`'s docs for
        //   `Box::new_zeroed`), so every byte is initialized.
        // - `Block` contains only `usize` and `u32` fields (through `Overlapped` and the
        //   buffer array), and zero is valid for both.
        //
        // We allocate directly on the heap because `Block` is too large for the stack.
        // The returned `Box<Block>` owns a fresh allocation, establishing I-OWN for the
        // slot that receives it.
        // </llm-prose>
        let block = unsafe { Box::<Self>::new_zeroed().assume_init() };
        #[cfg(test)]
        tests::count_block(1);
        block
    }
}

#[cfg(test)]
impl Drop for Block {
    fn drop(&mut self) {
        tests::count_block(-1);
    }
}

// <llm-prose>
/// System calls used by this module.
///
/// # Safety
///
/// Implementations must uphold the guarantees below. For the real Windows implementation
/// these correspond to the statements in "The memory of a request" in `docs/design.md`,
/// and the test fake implements them directly.
///
/// For a call `read_changes(directory, overlapped, buffer, units)`, let the _regions_ be
/// the `size_of::<Overlapped>()` bytes at `overlapped` and the `4 * units` bytes at
/// `buffer`, and let `port` be the port returned by `open` alongside `directory`.
///
/// - **K-ERR:** If `read_changes` returns `Err`, nothing reads or writes the regions
///   because of that call after it returns, and `dequeue(port)` never returns a packet
///   for it.
/// - **K-WRITES:** If `read_changes` returns `Ok` or unwinds, any reads or writes to the
///   regions caused by that call happen only between the start of `read_changes` and the
///   return of the `dequeue(port)` call that yields `Dequeued::Packet` with this
///   `overlapped`. Those accesses behave like another thread accessing memory through the
///   given pointers, and every byte written is initialized.
/// - **K-PACKET:** `dequeue(port)` returns `Dequeued::Packet` with a pointer equal to
///   `overlapped` at most once per `read_changes` call, and only for a call made on the
///   directory opened with `port`.
/// - **K-CLOSE:** Dropping a `Directory` or a `Port` closes its handle once.
// </llm-prose>
pub(crate) unsafe trait Kernel {
    type Directory: Send;
    type Port: Send;

    // <llm-prose>
    /// Opens `path`, creates a new port, and associates the directory with it.
    // </llm-prose>
    fn open(&self, path: &[u16]) -> io::Result<(Self::Directory, Self::Port)>;

    // <llm-prose>
    /// Starts a `ReadDirectoryChangesW` request. `Ok` means Windows accepted it and its
    /// packet will arrive at the directory's port, while `Err` means Windows refused it.
    ///
    /// # Safety
    ///
    /// Using the _regions_ and K-WRITES defined in the trait documentation:
    ///
    /// - `overlapped` must be valid for reads and writes of an `Overlapped` and properly
    ///   aligned, `buffer` must be valid for reads and writes of `units` values of `u32`
    ///   and properly aligned, and both regions must be initialized.
    /// - From the start of the call until either `read_changes` returns `Err` or the
    ///   `dequeue` call in K-WRITES returns, the caller must not read or write either
    ///   region, no Rust reference to any part of them may exist, and their allocation
    ///   must not be freed. If neither event happens, these obligations hold forever.
    // </llm-prose>
    unsafe fn read_changes(
        directory: &Self::Directory,
        overlapped: *mut Overlapped,
        buffer: *mut u32,
        units: usize,
    ) -> io::Result<()>;

    // <llm-prose>
    /// Takes a packet from `port` without blocking.
    // </llm-prose>
    fn dequeue(port: &Self::Port) -> Dequeued;

    // <llm-prose>
    /// Requests cancellation of outstanding requests on `directory`, as `CancelIoEx`
    /// does. Returning doesn't mean those requests have finished.
    // </llm-prose>
    fn cancel(directory: &Self::Directory);
}

#[derive(Debug)]
pub(crate) enum Dequeued {
    Empty,
    // <llm-prose>
    /// `overlapped` is the address passed when the request started. It is only compared,
    /// never dereferenced.
    // </llm-prose>
    Packet {
        overlapped: *mut Overlapped,
        outcome: Outcome,
    },
    Failed(io::Error),
}

#[derive(Debug)]
pub(crate) enum Outcome {
    // <llm-prose>
    /// Number of record bytes written by the kernel. Zero means the kernel dropped
    /// events.
    // </llm-prose>
    Bytes(u32),
    Failed(io::Error),
}

// <llm-prose>
/// Counts leaked blocks and blocks from closed openings with an outstanding request.
// </llm-prose>
#[derive(Clone, Debug, Default)]
pub(crate) struct Budget(Arc<AtomicUsize>);

impl Budget {
    pub(crate) fn count(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }

    fn add(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    fn remove(&self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

// <llm-prose>
/// A block the kernel may still write to (I-KERNEL). It can't be read through, and
/// dropping it frees nothing and counts the block in `Budget`.
// </llm-prose>
struct InFlight {
    block: NonNull<Block>,
    budget: Budget,
    // <llm-prose>
    /// True once `drop` shouldn't increment `Budget`, either because this block is
    /// already counted or because `into_box` reclaimed it.
    // </llm-prose>
    is_counted: bool,
}

// <llm-prose>
// SAFETY: `Send` promises that moving an `InFlight` to another thread can't cause
// undefined behavior through safe code.
//
// - The only field that isn't already `Send` is `block: NonNull<Block>`.
// - Safe code can't read or write through `block`, because the field is private to this
//   module and safe code here only takes its address (`overlapped`, `buffer`) or drops
//   `InFlight`.
// - `into_box` is `unsafe`, and its contract doesn't depend on which thread runs it: the
//   block is on the heap and returns only with its packet, whichever thread dequeues it.
//   A request continues when its originating thread exits because the handle has a
//   completion port and the request has no event object (measured, as statement 7 in
//   `docs/design.md` explains). Even if Windows did end the request, there would be an
//   error packet and no write after that packet.
// - `Block` itself is `Send` (it contains only integers), so the `Box<Block>` returned by
//   `into_box` may be created and dropped on any thread.
// </llm-prose>
unsafe impl Send for InFlight {}

impl InFlight {
    fn new(block: Box<Block>, budget: &Budget) -> Self {
        let Some(block) = NonNull::new(Box::into_raw(block)) else {
            unreachable!("`Box::into_raw` returns a non-null pointer");
        };
        Self { block, budget: budget.clone(), is_counted: false }
    }

    // <llm-prose>
    /// Relies on `Block` being `repr(C)` with `overlapped` as its first field. The cast
    /// reads nothing, keeping I-KERNEL intact.
    // </llm-prose>
    fn overlapped(&self) -> *mut Overlapped {
        self.block.as_ptr().cast()
    }

    // <llm-prose>
    /// We use `wrapping_add` instead of `add` because `wrapping_add` is safe. Computing
    /// the address reads nothing, keeping I-KERNEL intact, and the result stays inside
    /// the allocation because the offset is that of `Block`'s `buffer` field.
    // </llm-prose>
    fn buffer(&self) -> *mut u32 {
        self.block.as_ptr().cast::<u8>().wrapping_add(offset_of!(Block, buffer)).cast()
    }

    fn count(&mut self) {
        if !mem::replace(&mut self.is_counted, true) {
            self.budget.add();
        }
    }

    // <llm-prose>
    /// Reclaims the block from the kernel.
    ///
    /// # Safety
    ///
    /// The kernel must be finished with the block: for the `read_changes` call this
    /// `InFlight` was created for, either that call returned `Err`, or `dequeue` on the
    /// directory's port has returned a packet whose `overlapped` pointer equals
    /// `self.overlapped()`.
    // </llm-prose>
    unsafe fn into_box(mut self) -> Box<Block> {
        if self.is_counted {
            self.budget.remove();
        }
        self.is_counted = true;
        let block = self.block;
        // <llm-prose>
        // Dropping `self` before building the `Box` keeps I-ONE obvious.
        // </llm-prose>
        drop(self);
        // <llm-prose>
        // SAFETY: `Box::from_raw` requires a pointer from `Box::into_raw` on a
        // `Box<Block>` using the global allocator, whose memory hasn't been freed or
        // wrapped in another `Box` since, currently holds a valid `Block`, and isn't
        // accessed by anything else while the new `Box` is used.
        //
        // - `block` came from `Box::into_raw` in `InFlight::new`, the only constructor
        //   for `InFlight`.
        // - No other `Box` exists for it because `InFlight::new` consumed the previous
        //   one, `InFlight` isn't `Copy` or `Clone`, and `into_box` consumes `self`, so
        //   this line runs at most once per `InFlight::new` (I-ONE).
        // - Nothing in this module frees a block except by dropping a `Box`.
        // - The memory holds a valid `Block` because it did when `InFlight::new` received
        //   it, the kernel wrote only initialized bytes since (K-WRITES), and every bit
        //   pattern is valid for `Block`.
        // - The kernel no longer accesses it: by this function's safety contract and
        //   K-ERR or K-WRITES, any kernel access finished before `read_changes` returned
        //   `Err` or before `dequeue` returned the packet, both of which happened before
        //   this call.
        //
        // I-OWN holds for the returned `Box`.
        // </llm-prose>
        unsafe { Box::from_raw(block.as_ptr()) }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        // <llm-prose>
        // We don't free the block here because the kernel may still write to it
        // (I-KERNEL).
        // </llm-prose>
        self.count();
    }
}

impl fmt::Debug for InFlight {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InFlight").field("block", &self.block).finish_non_exhaustive()
    }
}

enum Slot {
    Ours(Box<Block>),
    Kernels(InFlight),
    // <llm-prose>
    /// The opening has failed and won't start more requests. Its block was freed if it
    /// was ours, or leaked if it was the kernel's.
    // </llm-prose>
    Gone,
}

// <llm-prose>
/// `port` was created for `directory` (I-PORT). Both handles stay open even if the
/// opening fails, because a running sync still looks up files through `directory`.
// </llm-prose>
struct Opening<K: Kernel> {
    directory: K::Directory,
    port: K::Port,
    block: Slot,
}

enum Taken {
    Empty(InFlight),
    Ours(Box<Block>, Outcome),
    // <llm-prose>
    /// The port failed or returned a packet that doesn't match this request. The
    /// `InFlight` has been dropped, leaking the block.
    // </llm-prose>
    Broken(io::Error),
}

// <llm-prose>
/// `port` must belong to the directory that `block`'s request was started on. Both
/// `Watch` and `Closed` go through this helper so a single place decides whether a packet
/// returns the block.
// </llm-prose>
fn take<K: Kernel>(port: &K::Port, block: InFlight) -> Taken {
    match K::dequeue(port) {
        Dequeued::Empty => Taken::Empty(block),
        Dequeued::Failed(error) => Taken::Broken(error),
        Dequeued::Packet { overlapped, outcome } => {
            let is_ours = overlapped == block.overlapped();
            #[cfg(test)]
            let is_ours = is_ours || tests::planted::accepts_any_packet();
            if !is_ours {
                return Taken::Broken(io::Error::from_raw_os_error(UNKNOWN_PACKET));
            }
            // <llm-prose>
            // SAFETY: `into_box` requires that `dequeue` on the request's directory port
            // has returned a packet whose pointer equals `block.overlapped()`.
            //
            // - Both callers pass the port and `InFlight` from the same `Opening`:
            //   `Watch::take` passes them directly, and `Closed::poll` passes fields that
            //   `Watch::drop` moved from one `Opening`. `Watch::start` created that
            //   `InFlight` for a request on that opening's directory, and `Watch::open`
            //   received the directory and port from one `Kernel::open` call.
            // - `K::dequeue(port)` just returned this packet, and the comparison above
            //   confirmed that `overlapped == block.overlapped()`.
            // - By K-PACKET, this packet belongs to a `read_changes` call with this
            //   pointer on this directory. Only one such call can be unanswered at a
            //   time, because `Watch::start` requires `Slot::Ours`, which is restored
            //   only once the earlier request's packet is taken here, and a refused call
            //   leaves the slot permanently `Gone`.
            // </llm-prose>
            let block = unsafe { block.into_box() };
            Taken::Ours(block, outcome)
        }
    }
}

// <llm-prose>
/// Remnant of an opening whose directory handle was closed with a request still
/// outstanding. It keeps the port to wait for the final packet alongside the `InFlight`
/// block (I-KERNEL).
// </llm-prose>
pub(crate) struct Closed<K: Kernel> {
    port: K::Port,
    block: InFlight,
}

impl<K: Kernel> Closed<K> {
    pub(crate) fn poll(self) -> Option<Self> {
        let Self { port, block } = self;
        match take::<K>(&port, block) {
            Taken::Empty(block) => Some(Self { port, block }),
            Taken::Ours(..) | Taken::Broken(_) => None,
        }
    }
}

// <llm-prose>
/// A record from the kernel's buffer: `action` is a `FILE_ACTION_*` constant, and `name`
/// is a `\`-separated UTF-16 path relative to the directory.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Record {
    pub(crate) action: u32,
    pub(crate) name: Vec<u16>,
}

// <llm-prose>
/// Parses `FILE_NOTIFY_INFORMATION` records from the first `bytes` bytes of `buffer`,
/// returning `None` if malformed so the caller treats the whole batch as lost.
///
/// Each record contains the byte offset to the next record (0 for the last), the action,
/// the name length in bytes, and the name. Records start at 4-byte boundaries, but the
/// last one ends with its name, so `bytes` doesn't have to be a multiple of four.
///
/// Offsets and lengths are checked against `bytes` rather than `buffer`'s size because
/// older records still sit past `bytes`.
// </llm-prose>
fn parse(buffer: &[u32], bytes: usize) -> Option<Vec<Record>> {
    const HEADER_BYTES: usize = 12;
    #[cfg(target_endian = "big")]
    compile_error!("the names are read as little-endian UTF-16 units");
    #[cfg(test)]
    let bytes =
        if tests::planted::parses_to_the_capacity() { buffer.len() * 4 } else { bytes };
    if bytes > buffer.len() * 4 {
        return None;
    }
    let mut records = Vec::new();
    let mut at = 0;
    loop {
        let [next, action, name_bytes, name @ ..] = buffer.get(at / 4..)? else {
            return None;
        };
        let name_bytes = *name_bytes as usize;
        let end = at.checked_add(HEADER_BYTES)?.checked_add(name_bytes)?;
        if !name_bytes.is_multiple_of(2) || end > bytes {
            return None;
        }
        let mut units: Vec<u16> = name[..name_bytes.div_ceil(4)]
            .iter()
            .flat_map(|unit| [*unit as u16, (*unit >> 16) as u16])
            .collect();
        units.truncate(name_bytes / 2);
        records.push(Record { action: *action, name: units });
        let next = *next as usize;
        if next == 0 {
            return Some(records);
        }
        let next_at = at.checked_add(next)?;
        if !next.is_multiple_of(4) || next_at < end {
            return None;
        }
        at = next_at;
    }
}

pub(crate) struct Reclaim<K: Kernel> {
    late: mpsc::Sender<Closed<K>>,
    on_late: OnLate,
    budget: Budget,
}

impl<K: Kernel> Clone for Reclaim<K> {
    fn clone(&self) -> Self {
        Self {
            late: self.late.clone(),
            on_late: self.on_late.clone(),
            budget: self.budget.clone(),
        }
    }
}

impl<K: Kernel> fmt::Debug for Reclaim<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reclaim").field("budget", &self.budget).finish_non_exhaustive()
    }
}

pub(crate) type OnLate = Arc<dyn Fn() + Send + Sync>;

// <llm-prose>
/// Holds closed openings whose packets haven't arrived yet. After `OnLate` fires, the
/// owner must call `poll` periodically until no openings remain.
// </llm-prose>
pub(crate) struct Late<K: Kernel> {
    arrivals: mpsc::Receiver<Closed<K>>,
    waiting: Vec<Closed<K>>,
    is_cut_off: bool,
}

impl<K: Kernel> Late<K> {
    pub(crate) fn poll(&mut self) -> usize {
        #[cfg(test)]
        tests::planted::in_late_poll();
        loop {
            match self.arrivals.try_recv() {
                Ok(closed) => self.waiting.push(closed),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.is_cut_off = true;
                    break;
                }
            }
        }
        let waiting = mem::take(&mut self.waiting);
        self.waiting = waiting.into_iter().filter_map(Closed::poll).collect();
        self.waiting.len()
    }

    // <llm-prose>
    /// True if the last `poll` found nothing waiting and the channel disconnected, so the
    /// owner can exit without leaking a block.
    // </llm-prose>
    pub(crate) fn is_done(&self) -> bool {
        self.is_cut_off && self.waiting.is_empty()
    }
}

pub(crate) fn reclaimer<K: Kernel>(
    budget: Budget,
    on_late: OnLate,
) -> (Reclaim<K>, Late<K>) {
    let (late, arrivals) = mpsc::channel();
    let reclaim = Reclaim { late, on_late, budget };
    (reclaim, Late { arrivals, waiting: Vec::new(), is_cut_off: false })
}

#[derive(Debug)]
pub(crate) enum Batch {
    Nothing,
    Records(Vec<Record>),
    Overflow,
    Failed(io::Error),
}

// <llm-prose>
/// Safe wrapper around one opening of a root's directory.
///
/// `start` and `take` remove the block from its slot first and put it back only when
/// everything succeeds. After an error or a panic, the watch is _dead_: it starts no more
/// requests and future `start` and `take` calls fail, though the directory stays open for
/// lookups until the watch is dropped.
///
/// Dropping the watch cancels any outstanding request, closes the directory handle, and
/// polls the port once without waiting. If the packet hasn't arrived, the remainder is
/// sent to `Late` (or leaked if `Late` is already gone).
// </llm-prose>
pub(crate) struct Watch<K: Kernel> {
    opening: Option<Opening<K>>,
    reclaim: Reclaim<K>,
}

impl<K: Kernel> Watch<K> {
    // <llm-prose>
    /// Opens `path` (in the format the kernel expects) without starting a request yet.
    /// Fails if too many blocks are leaked or waiting on closed openings.
    ///
    /// This is the only constructor for `Opening`, and it opens the directory itself so
    /// the port is guaranteed to be new and associated (I-PORT).
    // </llm-prose>
    pub(crate) fn open(
        kernel: &K,
        path: &[u16],
        reclaim: &Reclaim<K>,
    ) -> io::Result<Self> {
        if reclaim.budget.count() >= LOST_REQUEST_LIMIT {
            return Err(io::Error::from_raw_os_error(TOO_MANY_LOST_REQUESTS));
        }
        let (directory, port) = kernel.open(path)?;
        let opening = Opening { directory, port, block: Slot::Ours(Block::new()) };
        Ok(Self { opening: Some(opening), reclaim: reclaim.clone() })
    }

    fn opening(&mut self) -> &mut Opening<K> {
        self.opening.as_mut().expect("the opening is there until the watch is dropped")
    }

    pub(crate) fn directory(&self) -> &K::Directory {
        let opening = self.opening.as_ref();
        &opening.expect("the opening is there until the watch is dropped").directory
    }

    pub(crate) fn start(&mut self) -> io::Result<()> {
        let budget = self.reclaim.budget.clone();
        let opening = self.opening();
        let mut block = match mem::replace(&mut opening.block, Slot::Gone) {
            Slot::Gone => return Err(io::Error::from_raw_os_error(WATCH_ENDED)),
            Slot::Kernels(block) => {
                opening.block = Slot::Kernels(block);
                return Ok(());
            }
            Slot::Ours(block) => block,
        };
        block.overlapped = Overlapped::ZERO;
        // <llm-prose>
        // We create the `InFlight` before calling `read_changes` so that if the call
        // unwinds, the block is leaked and counted rather than freed, and the slot stays
        // `Gone`.
        // </llm-prose>
        let block = InFlight::new(block, &budget);
        let overlapped = block.overlapped();
        let buffer = block.buffer();
        // <llm-prose>
        // SAFETY: `K::read_changes` requires two things:
        //
        // 1. Both pointers are valid for reads and writes of their sizes, properly
        //    aligned, and initialized. They are the field addresses of the `Block` that
        //    `InFlight::new` just took from a `Box<Block>` (see `overlapped` and
        //    `buffer`), carrying the provenance of `Box::into_raw`'s pointer, which spans
        //    the entire allocation. `Block::new` initialized every byte, and every later
        //    write was either by a `Box` owner or by the kernel with initialized bytes
        //    (K-WRITES).
        // 2. Until `read_changes` returns `Err` or `dequeue` returns the packet, nothing
        //    outside the kernel accesses the regions, no Rust reference to them exists,
        //    and the allocation isn't freed. `InFlight::new` consumed the `Box`, so no
        //    reference exists now. The only remaining pointers into the allocation are
        //    `block` and the local variables `overlapped` and `buffer`. This function
        //    only passes `overlapped` and `buffer` to `read_changes` and never accesses
        //    memory through them, and by I-KERNEL nothing reads, writes, moves, or frees
        //    through `block` until `into_box` is called, which happens only in the `Err`
        //    arm below or in `take` after the packet arrives. If neither happens, `block`
        //    is eventually dropped or forgotten, and both leave the allocation leaked
        //    forever.
        // </llm-prose>
        let started = unsafe {
            K::read_changes(&opening.directory, overlapped, buffer, BUFFER_UNITS)
        };
        match started {
            Ok(()) => {
                #[cfg(test)]
                tests::planted::while_pending(&block);
                opening.block = Slot::Kernels(block);
                Ok(())
            }
            Err(error) => {
                // <llm-prose>
                // SAFETY: `into_box` requires that the `read_changes` call for this
                // `InFlight` either returned `Err` or had its packet dequeued. The call
                // above is the one `block` was created for, and this is its `Err` arm.
                // </llm-prose>
                drop(unsafe { block.into_box() });
                Err(error)
            }
        }
    }

    pub(crate) fn take(&mut self) -> Batch {
        let opening = self.opening();
        let block = match mem::replace(&mut opening.block, Slot::Gone) {
            Slot::Gone => {
                return Batch::Failed(io::Error::from_raw_os_error(WATCH_ENDED));
            }
            Slot::Ours(block) => {
                opening.block = Slot::Ours(block);
                return Batch::Nothing;
            }
            Slot::Kernels(block) => block,
        };
        let (block, bytes) = match take::<K>(&opening.port, block) {
            Taken::Empty(block) => {
                opening.block = Slot::Kernels(block);
                return Batch::Nothing;
            }
            Taken::Broken(error) | Taken::Ours(_, Outcome::Failed(error)) => {
                return Batch::Failed(error);
            }
            Taken::Ours(block, Outcome::Bytes(bytes)) => (block, bytes),
        };
        let records =
            if bytes == 0 { None } else { parse(&block.buffer, bytes as usize) };
        opening.block = Slot::Ours(block);
        #[cfg(test)]
        if bytes == 0 && tests::planted::takes_zero_bytes_as_nothing() {
            return Batch::Nothing;
        }
        #[cfg(test)]
        if records.is_some() && tests::planted::loses_every_batch() {
            return Batch::Overflow;
        }
        #[cfg(test)]
        if records.is_some() && tests::planted::dies_on_every_batch() {
            opening.block = Slot::Gone;
            return Batch::Failed(io::Error::from_raw_os_error(WATCH_ENDED));
        }
        records.map_or(Batch::Overflow, Batch::Records)
    }
}

impl<K: Kernel> Drop for Watch<K> {
    fn drop(&mut self) {
        let Some(Opening { directory, port, block }) = self.opening.take() else {
            return;
        };
        #[cfg(test)]
        tests::planted::in_drop();
        let Slot::Kernels(mut block) = block else { return };
        // <llm-prose>
        // Neither canceling nor closing guarantees the request has ended, so the kernel
        // still owns the block. We count it in `Budget` from now until its packet
        // arrives.
        // </llm-prose>
        block.count();
        K::cancel(&directory);
        #[cfg(test)]
        tests::planted::before_closing(&directory);
        drop(directory);
        #[cfg(test)]
        let block = tests::planted::after_the_close(block);
        if let Some(closed) = (Closed::<K> { port, block }).poll() {
            let _ = self.reclaim.late.send(closed);
            (self.reclaim.on_late)();
        }
    }
}

impl<K: Kernel> fmt::Debug for Watch<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match self.opening.as_ref().map(|opening| &opening.block) {
            None | Some(Slot::Gone) => "dead",
            Some(Slot::Ours(_)) => "ready",
            Some(Slot::Kernels(_)) => "pending",
        };
        f.debug_struct("Watch").field("state", &state).finish_non_exhaustive()
    }
}
