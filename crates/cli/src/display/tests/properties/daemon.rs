// SPDX-License-Identifier: MPL-2.0

use super::{
    check_claims, check_escapes, check_width,
    generators::{count, millis, outside_text, path, printable_path},
    root::{root, root_with_any_numbers, unreliable_root},
};
use crate::display::{
    daemon_status::write_daemon_status, tests::samples::daemon::daemon as daemon_with,
};
use hegel::{TestCase, generators as gs};
use watchgoose_types::{
    daemon_status::{DaemonStatus, LogTarget, ProcessMemory},
    units::{ByteSize, ProcessId},
};

#[hegel::composite]
fn daemon(tc: &TestCase) -> DaemonStatus {
    let log = match tc.draw(gs::integers::<u8>().max_value(2)) {
        0 => LogTarget::File(tc.draw(gs::optional(path()))),
        1 => LogTarget::Stderr,
        _ => LogTarget::Other(tc.draw(outside_text())),
    };
    DaemonStatus {
        daemon_version: tc.draw(outside_text()),
        program_modified: None,
        process_id: ProcessId(tc.draw(gs::integers::<u32>())),
        uptime_ms: tc.draw(millis()),
        memory: tc.draw(gs::optional(memory())),
        socket: tc.draw(gs::optional(path())),
        log,
        ..daemon_with(tc.draw(gs::vecs(root()).max_size(4)))
    }
}

#[hegel::composite]
fn memory(tc: &TestCase) -> ProcessMemory {
    ProcessMemory { now: ByteSize(tc.draw(count())), peak: ByteSize(tc.draw(count())) }
}

#[hegel::test]
fn daemon_status_has_no_foreign_escapes(tc: TestCase) {
    let status = tc.draw(daemon());
    check_escapes(&tc, &status, write_daemon_status);
}

#[hegel::test(test_cases = 1000)]
fn daemon_status_doesnt_vouch_for_an_unreliable_root(tc: TestCase) {
    let status = daemon_with(vec![tc.draw(unreliable_root())]);
    check_claims(&status, write_daemon_status);
}

#[hegel::test]
fn daemon_status_fits_in_narrow_terminals(tc: TestCase) {
    let path = tc.draw(printable_path());
    let status = DaemonStatus {
        process_id: ProcessId(tc.draw(gs::integers::<u32>())),
        uptime_ms: tc.draw(millis()),
        memory: Some(tc.draw(memory())),
        socket: Some(path.clone()),
        log: LogTarget::Stderr,
        ..daemon_with(vec![root_with_any_numbers(&tc, &path)])
    };
    check_width(&tc, &status, &path, write_daemon_status);
}
