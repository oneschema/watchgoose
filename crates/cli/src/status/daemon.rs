// SPDX-License-Identifier: MPL-2.0

use super::{
    config,
    lookup::RootCheck,
    root::{describe_root, shared_limit},
};
use crate::{
    build::VERSION,
    conversions,
    error::CommandError,
    heap,
    paths::LogTarget,
    protocol,
    session::{Mode, Reply, Session},
    system::bytes_of,
    utf8::LeftOut,
    value::{Value, add_warning},
};
use watchy_types::{daemon_status, units::ProcessId};

pub async fn daemon_status(
    session: &mut Session,
    _: &[Value],
) -> Result<Reply, CommandError> {
    let start = match &session.host.mode {
        Mode::Daemon { start, .. } => start.clone(),
        Mode::CommandLine => return Err(CommandError::not_a_daemon()),
    };
    let environment = &session.host.environment;
    let registry = &session.host.registry;
    let accepted = session.caller.accepted;
    let listed = registry.list().await?;
    let limit = shared_limit(&environment.directory_fds, &listed);
    let mut roots = Vec::new();
    let mut left_out = LeftOut::default();
    let checks: Vec<_> =
        listed.iter().map(|listed| RootCheck::start(registry, &listed.path)).collect();
    for (listed, check) in listed.iter().zip(checks) {
        if accepted.include(&bytes_of(listed.path.as_os_str())) {
            roots.extend(describe_root(listed, check, limit.clone(), None).await);
        } else {
            left_out.roots += 1;
        }
    }
    let status = daemon_status::DaemonStatus {
        daemon_version: VERSION.to_owned(),
        program_modified: start.program_modified,
        process_id: ProcessId::current(),
        uptime_ms: start.at.elapsed().into(),
        memory: heap::process_memory(),
        socket: conversions::accepted_path(&environment.socket, accepted),
        log: match &session.host.log {
            LogTarget::Stderr => daemon_status::LogTarget::Stderr,
            LogTarget::File(path) => {
                daemon_status::LogTarget::File(conversions::accepted_path(path, accepted))
            }
        },
        config: config::daemon_config(&environment.config, accepted),
        limits: limit.into_iter().collect(),
        roots,
    };
    let mut reply = protocol::typed(&status)?;
    for message in reply.messages_mut() {
        add_warning(message, left_out.warning());
        registry.add_save_warning(message);
    }
    Ok(reply)
}
