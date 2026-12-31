// SPDX-License-Identifier: MPL-2.0

use super::output::{Failure, Format, Output, not_utf8};
use crate::{
    cli::{
        daemon::DaemonOptions,
        launch::{Connection, Launcher, Location, SiteSpawner},
    },
    conversions,
    display::answers::{
        SocketAnswer, StartAnswer, StopAnswer, write_socket, write_start, write_stop,
    },
    system::ToolStream,
};

pub struct Tool {
    pub launcher: Launcher,
    output: Output,
}

impl Tool {
    pub fn new(location: Location, output: Output) -> Result<Self, Failure> {
        let launcher = Launcher::new(
            location,
            DaemonOptions::default(),
            SiteSpawner::AsConfigured,
            output.warn(),
        )?;
        Ok(Self { launcher, output })
    }

    pub fn socket(&self) -> Result<(), Failure> {
        let socket = conversions::path(&self.launcher.paths.socket);
        self.output.answer(&SocketAnswer { socket }, write_socket)
    }

    pub fn start(&self) -> Result<(), Failure> {
        let socket = conversions::path(&self.launcher.paths.socket);
        if self.output.format == Format::Json && str::from_utf8(&socket.0).is_err() {
            return Err(not_utf8());
        }
        let (stream, is_new) = self.connect_or_start()?;
        self.launcher.wait_until_ready(&stream)?;
        self.output.answer(&StartAnswer { socket, is_new }, write_start)
    }

    pub fn stop(&self) -> Result<(), Failure> {
        // <llm-prose>
        // `watchy stop` must still stop daemons in other containers, so we skip `check`.
        // </llm-prose>
        let was_running = self.launcher.stop()?;
        self.output.answer(&StopAnswer { was_running }, write_stop)
    }

    fn connect_or_start(&self) -> Result<(ToolStream, Option<bool>), Failure> {
        let (stream, is_new) = match self.launcher.connect()? {
            Connection::Running(stream) => (stream, Some(false)),
            Connection::NotRunning(_) => {
                let started = self.launcher.start()?;
                (started.stream, started.is_new)
            }
        };
        self.launcher.check(&stream)?;
        Ok((stream, is_new))
    }
}
