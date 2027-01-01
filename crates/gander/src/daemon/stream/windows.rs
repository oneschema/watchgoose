// SPDX-License-Identifier: MPL-2.0

use super::Opened;
use std::{io, path::Path, time::Duration};
use tokio::{
    net::windows::named_pipe::{ClientOptions, NamedPipeClient},
    time::sleep,
};
use watchgoose_sys::windows::security::why_not_ours;

pub(in crate::daemon) type Stream = NamedPipeClient;

const ERROR_PIPE_BUSY: i32 = 231;
const RETRY: Duration = Duration::from_millis(1);

// <llm-prose>
/// We haven't checked the pipe's owner yet, so we rely on Tokio's defaults not letting
/// the server impersonate us.
// </llm-prose>
pub(in crate::daemon) async fn connect(pipe: &Path) -> io::Result<Opened> {
    let stream = loop {
        match ClientOptions::new().open(pipe) {
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                sleep(RETRY).await;
            }
            opened => break opened?,
        }
    };
    Ok(match why_not_ours(&stream)? {
        None => Opened::Ours(stream),
        Some(reason) => Opened::NotOurs { reason: reason.to_string() },
    })
}
