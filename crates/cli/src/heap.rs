// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Allocators usually retain freed memory, so a long-running daemon could hold onto
//! memory from one large answer long after sending it.
// </llm-prose>

#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "macos")]
use std::{ffi::c_void, ptr};
use watchgoose_types::daemon_status::ProcessMemory;
#[cfg(target_os = "linux")]
use watchgoose_types::units::ByteSize;

pub const LARGE_LEN: usize = 1024 * 1024;

// <llm-prose>
/// Tunes glibc's allocator to retain less freed memory.
///
/// Call this while the process still has only one thread. A thread receives a separate
/// part of the heap, called an _arena_, on its first allocation and keeps it, so the
/// arena limit would come too late for threads that already have one.
// </llm-prose>
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn configure() {
    // <llm-prose>
    // We cap the process at eight arenas instead of glibc's default of eight per core,
    // because each arena retains some of the memory freed in it.
    //
    // Threads sharing an arena contend for it. Answering eight clients that each
    // requested every file in a 100,000-file tree took about twice as long with two
    // arenas as with glibc's default. With eight arenas, it took the same time as the
    // default.
    // </llm-prose>
    const MAX_ARENAS: i32 = 8;
    // <llm-prose>
    // This is glibc's initial value, but setting it explicitly stops glibc from raising
    // it after a large mapping is freed. Otherwise, buffers would come from arenas that
    // could keep their memory.
    // </llm-prose>
    const MIN_MAPPED_LEN: i32 = 128 * 1024;
    for (parameter, value) in
        [(libc::M_ARENA_MAX, MAX_ARENAS), (libc::M_MMAP_THRESHOLD, MIN_MAPPED_LEN)]
    {
        // <llm-prose>
        // SAFETY: `mallopt` takes no pointers. Because glibc doesn't guarantee that
        // `mallopt` is thread-safe, no other thread may be running during the call. That
        // holds because only `run_daemon` calls `configure`, before the process starts a
        // second thread.
        //
        // If a call fails, the only effect is higher memory use, so we ignore the return
        // value.
        // </llm-prose>
        unsafe { libc::mallopt(parameter, value) };
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn configure() {}

// <llm-prose>
/// glibc walks the entire heap here, so call this only after freeing something large or
/// after a root changes.
// </llm-prose>
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn release() {
    // <llm-prose>
    // SAFETY: `malloc_trim` takes no pointers, glibc documents it as thread-safe, and it
    // releases only free memory.
    // </llm-prose>
    unsafe { libc::malloc_trim(0) };
}

#[cfg(target_os = "macos")]
pub fn release() {
    // <llm-prose>
    // The `libc` crate doesn't bind this function, so we declare it from macOS's
    // `malloc/malloc.h`.
    // </llm-prose>
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
    }
    // <llm-prose>
    // SAFETY: `malloc/malloc.h` documents that a null `zone` applies to all zones, so
    // passing null is valid. A `goal` of 0 requests releasing as much as possible.
    // </llm-prose>
    unsafe { malloc_zone_pressure_relief(ptr::null_mut(), 0) };
}

#[cfg(not(any(all(target_os = "linux", target_env = "gnu"), target_os = "macos")))]
pub fn release() {}

#[cfg(target_os = "linux")]
pub fn process_memory() -> Option<ProcessMemory> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let bytes_of = |field: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(field))?;
        let kib: u64 = line.trim().strip_suffix(" kB")?.parse().ok()?;
        Some(ByteSize(kib * 1024))
    };
    Some(ProcessMemory { now: bytes_of("VmRSS:")?, peak: bytes_of("VmHWM:")? })
}

#[cfg(not(target_os = "linux"))]
pub fn process_memory() -> Option<ProcessMemory> {
    None
}
