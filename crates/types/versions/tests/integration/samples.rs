// SPDX-License-Identifier: MPL-2.0

use watchy_types_versions::{
    ProtocolVersion, SchemaFingerprint,
    v1::{
        error::{SystemError, SystemErrorKind},
        hello::{HelloAnswer, InstanceId},
        native_stat::NativeFileId,
        paths::PathBytes,
        stat::Timestamp,
        units::Unsigned,
    },
};

pub fn path(path: &str) -> PathBytes {
    PathBytes(path.as_bytes().to_vec())
}

pub fn denied() -> SystemError {
    SystemError {
        kind: SystemErrorKind::Denied,
        code: Some(13),
        message: "Permission denied (os error 13)".to_owned(),
    }
}

pub fn hello_answers() -> Vec<HelloAnswer> {
    let complete = HelloAnswer {
        protocol_versions: vec![ProtocolVersion::INITIAL],
        daemon_version: "0.1.0".to_owned(),
        instance_id: InstanceId("00112233445566778899aabbccddeeff".to_owned()),
        fingerprint: Some(SchemaFingerprint("0123456789abcdef".to_owned())),
        root_directory: Some(NativeFileId {
            dev: Unsigned(66_306),
            ino: Unsigned(2),
            ino_high: Unsigned(0),
        }),
        program_modified: Some(Timestamp { secs: 1_798_592_400, nanos: 5 }),
    };
    let with_nulls = HelloAnswer {
        fingerprint: None,
        root_directory: None,
        program_modified: None,
        ..complete.clone()
    };
    vec![complete, with_nulls]
}

// --- Roots ---

// --- Daemon ---

// --- Paths ---
