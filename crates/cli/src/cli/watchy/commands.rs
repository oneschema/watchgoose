// SPDX-License-Identifier: MPL-2.0

use super::{
    client::DaemonClient,
    output::{Failure, Format, Output, not_utf8},
};
use crate::{
    cli::{
        daemon::DaemonOptions,
        launch::{Connection, Launcher, Location, SiteSpawner},
    },
    commands::watches::{IS_NEW, UNLESS_COVERED},
    conversation::{BSER, JSON},
    conversions,
    display::{
        answers::{
            ListAnswer, ListedRoot, SocketAnswer, StartAnswer, StopAnswer, UnwatchAnswer,
            WatchAnswer, write_socket, write_start, write_stop, write_unwatch,
            write_watch,
        },
        command_line::{Arg, Shell},
        daemon_status::{write_daemon_status, write_list},
        overview::{Overview, write_overview},
        page::WriteText,
        path_status::write_path_status,
        printable::Printable,
        root_status::write_root_status,
    },
    system::{self, ToolStream},
    value::{Object, Value},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    env,
    path::{Path, PathBuf},
};
use watchy_types::{
    daemon_status::DaemonStatus,
    paths::PathBytes,
    root_status::{RootState, RootStatus},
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

    pub fn overview(&self) -> Result<(), Failure> {
        let Connection::Running(stream) = self.launcher.connect()? else {
            return self.output.answer(&Overview::Daemon(None), write_overview);
        };
        self.launcher.check(&stream)?;
        let mut client = self.client(&stream);
        if let Ok(directory) = env::current_dir() {
            let request = vec![Value::text("root-status"), Value::path(&directory)];
            let status: RootStatus = self.ask(&mut client, request)?;
            if status.state != RootState::NotWatched {
                return self.output.answer(&Overview::Root(status), write_overview);
            }
        }
        let status = self.ask(&mut client, vec![Value::text("daemon-status")])?;
        self.output.answer(&Overview::Daemon(Some(Box::new(status))), write_overview)
    }

    pub fn watch(&self, directory: &Path) -> Result<(), Failure> {
        let directory = system::canonicalize(directory).map_err(|error| {
            Failure::Failed(format!("can't open {}: {error}", directory.display()))
        })?;
        if !directory.is_dir() {
            let message = format!("{} isn't a directory", directory.display());
            return Err(Failure::Failed(message));
        }
        let path = conversions::path(&directory);
        let (stream, _) = self.connect_or_start()?;
        let mut client = self.client(&stream);
        let options = Value::object([(UNLESS_COVERED, Value::Bool(true))]);
        let answer =
            client.ask(vec![Value::text("watch"), Value::path(&directory), options])?;
        self.pass_on_warning(&answer);
        let root = path_in(&answer, "watch")?;
        let Some(&Value::Bool(is_new)) = answer.get(IS_NEW) else {
            return Err(Failure::Failed(format!(
                "the daemon's answer has no `{IS_NEW}`"
            )));
        };
        let answer = WatchAnswer { path, root, is_new };
        self.output.answer(&answer, write_watch)
    }

    pub fn unwatch(&self, directory: &Path) -> Result<(), Failure> {
        let directory = absolute(directory)?;
        let stream = self.connect()?;
        let mut client = self.client(&stream);
        let before = match self.output.format {
            Format::Text => root_status(&mut client, &directory),
            Format::Json => None,
        };
        let request = vec![Value::text("watch-del"), Value::path(&directory)];
        let answer = client.ask(request).map_err(|error| {
            self.why_not_watched(&mut client, &directory).unwrap_or(error)
        })?;
        self.pass_on_warning(&answer);
        let root = path_in(&answer, "root")?;
        let deleted_triggers = before.and_then(|before| match before.state {
            RootState::Watched(watched) if before.path == root => {
                Some(watched.triggers.len() as u64)
            }
            RootState::Watched(_)
            | RootState::NotWatched
            | RootState::Restoring
            | RootState::Ended(_) => None,
        });
        self.output.answer(&UnwatchAnswer { root, deleted_triggers }, write_unwatch)
    }

    pub fn list(&self) -> Result<(), Failure> {
        let stream = self.connect()?;
        let mut client = self.client(&stream);
        let request = vec![Value::text("daemon-status")];
        let status: DaemonStatus = self.ask(&mut client, request)?;
        match self.output.format {
            Format::Text => self.output.text(&status, write_list),
            Format::Json => {
                let roots = status.roots.into_iter().map(ListedRoot::from).collect();
                Output::json(&ListAnswer { roots })
            }
        }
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
        let was_running = self.launcher.stop(None)?;
        self.output.answer(&StopAnswer { was_running }, write_stop)
    }

    pub fn daemon_status(&self) -> Result<(), Failure> {
        self.show_status(vec![Value::text("daemon-status")], write_daemon_status)
    }

    pub fn root_status(&self, path: &Path) -> Result<(), Failure> {
        let request = vec![Value::text("root-status"), Value::path(&absolute(path)?)];
        self.show_status(request, write_root_status)
    }

    pub fn path_status(&self, path: &Path) -> Result<(), Failure> {
        let request = vec![Value::text("path-status"), Value::path(&absolute(path)?)];
        self.show_status(request, write_path_status)
    }

    fn show_status<T: Serialize + DeserializeOwned>(
        &self,
        request: Vec<Value>,
        write: WriteText<T>,
    ) -> Result<(), Failure> {
        let stream = self.connect()?;
        let status: T = self.ask(&mut self.client(&stream), request)?;
        self.output.answer(&status, write)
    }

    fn ask<T: DeserializeOwned>(
        &self,
        client: &mut DaemonClient<'_>,
        request: Vec<Value>,
    ) -> Result<T, Failure> {
        let answer = client.ask_versioned(request)?;
        self.pass_on_warning(&answer);
        Ok(client.decode(answer)?)
    }

    fn pass_on_warning(&self, answer: &Object) {
        if let Some(warning) = answer.get("warning").and_then(Value::as_str) {
            self.output.warn()(warning);
        }
    }

    fn why_not_watched(
        &self,
        client: &mut DaemonClient<'_>,
        directory: &Path,
    ) -> Option<String> {
        let status = root_status(client, directory)?;
        if status.path == conversions::path(directory)
            && status.state != RootState::NotWatched
        {
            return None;
        }
        match status.state {
            RootState::NotWatched | RootState::Ended(_) => {
                Some(format!("{} isn't watched", directory.display()))
            }
            RootState::Restoring | RootState::Watched(_) => {
                let unwatch =
                    self.shell().watchy(&[Arg::Is("unwatch"), Arg::Path(&status.path)]);
                Some(format!(
                    "{} is only watched as a part of {}. To end that watch and delete its triggers, \
                     run `{unwatch}`",
                    directory.display(),
                    Printable::path(&status.path, None).as_str(),
                ))
            }
        }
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

    fn connect(&self) -> Result<ToolStream, Failure> {
        match self.launcher.connect()? {
            Connection::Running(stream) => {
                self.launcher.check(&stream)?;
                Ok(stream)
            }
            Connection::NotRunning(_) => {
                let socket = conversions::path(&self.launcher.paths.socket);
                Err(Failure::NotRunning { socket })
            }
        }
    }

    // <llm-prose>
    // Talking JSON to the daemon under `--json` lets it omit individual non-UTF-8 paths
    // instead of forcing us to drop the whole field.
    // </llm-prose>
    fn client<'a>(&'a self, stream: &'a ToolStream) -> DaemonClient<'a> {
        let encoding = match self.output.format {
            Format::Json => JSON,
            Format::Text => BSER,
        };
        DaemonClient::new(stream, encoding, &self.launcher.paths.socket, self.shell())
    }

    fn shell(&self) -> Shell<'_> {
        Shell { socket: self.output.socket.as_ref(), home: None }
    }
}

fn root_status(client: &mut DaemonClient<'_>, path: &Path) -> Option<RootStatus> {
    let request = vec![Value::text("root-status"), Value::path(path)];
    let answer = client.ask_versioned(request).ok()?;
    client.decode(answer).ok()
}

fn path_in(answer: &Object, field: &str) -> Result<PathBytes, String> {
    let path = answer.get(field).and_then(Value::as_string);
    let path = path.ok_or_else(|| format!("the daemon's answer has no `{field}`"))?;
    Ok(PathBytes(path.to_vec()))
}

fn absolute(path: &Path) -> Result<PathBuf, Failure> {
    watchy_sys::absolute(path).map_err(|error| {
        Failure::Failed(format!("can't find the path {}: {error}", path.display()))
    })
}
