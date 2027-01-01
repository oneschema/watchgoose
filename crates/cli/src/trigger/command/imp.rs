// SPDX-License-Identifier: MPL-2.0

use crate::{
    clock::Clock,
    heap,
    json::{self, Style},
    root::{QueryOutput, Root, WatchEnd, moved},
    rows::{Files, RowName},
    system::{
        ArgsRoom, Opened, RunningCommand, canonicalize, is_start_retryable, name_from,
        open_if_special, open_without_waiting, program_in, shown_path,
    },
    trigger::definition::{Input, Redirect, TriggerSpec},
};
use gander::view::Tick;
use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{self, BufWriter, Seek, Write},
    mem,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use thiserror::Error;
use watchgoose_scm::LOCAL_VARIABLES;

impl TriggerSpec {
    pub(in crate::trigger) fn prepare(
        &self,
        root: &Root,
        socket: &Path,
        output: QueryOutput,
        since: Option<Tick>,
        outputs: Option<Outputs>,
    ) -> Result<Prepared, StartError> {
        let names = output.names.iter();
        let names_len: usize =
            names.map(|name| size_of::<RowName>() + name.as_bytes().len()).sum();
        let prepared = self.command(root, socket, output, since, outputs);
        if names_len >= heap::LARGE_LEN {
            heap::release();
        }
        prepared
    }

    fn command(
        &self,
        root: &Root,
        socket: &Path,
        output: QueryOutput,
        since: Option<Tick>,
        outputs: Option<Outputs>,
    ) -> Result<Prepared, StartError> {
        let QueryOutput { clock, files, names, warning, .. } = output;
        let relative_root = self.query.relative_root();
        let query_root = root.path().join(relative_root.to_path_buf());
        // <llm-prose>
        // `Command::current_dir` doesn't update `PWD`, and some programs (such as `sh` on
        // illumos) trust an inherited `PWD` without checking it. We canonicalize the path
        // because other programs ignore a `PWD` containing a symlink or `..`.
        //
        // On Windows, `canonicalize` also handles directories like `name.`, and omits
        // `\\?\` where possible because batch files can't run in a directory whose path
        // starts with it.
        // </llm-prose>
        let in_query_root = |dir: PathBuf| match &self.chdir {
            Some(chdir) => dir.join(chdir),
            None => dir,
        };
        let working_dir = in_query_root(root.on_disk().join(relative_root));
        let working_dir =
            canonicalize(&working_dir).map_err(|error| StartError::Spawn {
                program: self.program.clone(),
                dir: in_query_root(query_root.clone()),
                error,
            })?;
        // <llm-prose>
        // If a directory above the root was replaced with a symlink, `files` can be from
        // another directory, and a command that cleans up deleted files would remove too
        // much.
        // </llm-prose>
        if let Some(end) = moved(root.path()) {
            return Err(StartError::RootMoved(end));
        }
        let mut outputs = outputs.unwrap_or_else(|| Outputs::new(self, &working_dir));
        if outputs.open_special(root)? == PipeReader::Missing {
            return Ok(Prepared::NoReader(outputs));
        }

        let program = program_in(&self.program, &working_dir);
        let mut room = ArgsRoom::new(&program, &self.args);
        let mut command = Command::new(program);
        command.args(&self.args);
        let mut overflowed =
            self.max_files_stdin.is_some_and(|limit| names.len() > limit);
        if self.append_files {
            let fitting = names.iter().map(RowName::as_bytes);
            let fitting = fitting.take_while(|name| room.take(name));
            let before = command.get_args().len();
            command.args(
                fitting.map(|name| name_from(name).expect("the name is from a file")),
            );
            overflowed |= command.get_args().len() - before < names.len();
        }
        command
            .current_dir(&working_dir)
            .env("PWD", &working_dir)
            .env("WATCHMAN_ROOT", shown(root.path()))
            .env("WATCHMAN_SOCK", socket)
            .env("WATCHMAN_TRIGGER", self.name.to_string())
            .env("WATCHMAN_CLOCK", clock.to_string());
        for variable in LOCAL_VARIABLES {
            command.env_remove(variable);
        }
        // <llm-prose>
        // The daemon may have inherited `WATCHMAN_*` variables or `WATCHGOOSE_WARNING`
        // (for example, if a trigger's command started it), so we clear any of them that
        // aren't set for this run.
        // </llm-prose>
        let since = since.map(|tick| Clock { era: clock.era, tick }.to_string());
        let query_root = (!relative_root.is_root()).then_some(query_root);
        // <llm-prose>
        // `WATCHGOOSE_WARNING` is specific to watchgoose. We set it because files in an
        // unreadable directory are reported as deleted even though they may still exist.
        // </llm-prose>
        for (name, value) in [
            ("WATCHMAN_SINCE", since.map(OsString::from)),
            ("WATCHGOOSE_WARNING", warning.map(OsString::from)),
            ("WATCHMAN_RELATIVE_ROOT", query_root.as_deref().map(shown)),
            ("WATCHMAN_FILES_OVERFLOW", overflowed.then(|| "true".into())),
        ] {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        command.stdin(self.stdin(files, &names).map_err(StartError::Input)?);
        let dir = working_dir;
        Ok(Prepared::Ready(Box::new(PreparedCommand { command, dir, outputs })))
    }

    // <llm-prose>
    /// Writing input to a pipe could block until the command reads it, so we use a
    /// temporary file instead.
    // </llm-prose>
    fn stdin(&self, mut files: Files, names: &[RowName]) -> io::Result<Stdio> {
        let limit = self.max_files_stdin.unwrap_or(usize::MAX);
        let mut file = match self.stdin {
            Input::Nothing => return Ok(Stdio::null()),
            Input::Json => {
                files.truncate(limit);
                let mut file = BufWriter::new(tempfile::tempfile()?);
                json::write(&mut file, &files.into(), Style::Compact)?;
                file.write_all(b"\n")?;
                file
            }
            Input::NamePerLine => {
                let mut file = BufWriter::new(tempfile::tempfile()?);
                for name in names.iter().take(limit) {
                    file.write_all(name.as_bytes())?;
                    file.write_all(b"\n")?;
                }
                file
            }
        }
        .into_inner()?;
        file.rewind()?;
        Ok(file.into())
    }
}

// <llm-prose>
/// Formats paths as daemon answers do, so a command can compare `WATCHMAN_ROOT` with
/// paths in answers.
// </llm-prose>
fn shown(path: &Path) -> OsString {
    name_from(&shown_path(path)).expect("the path is from the system").into_owned()
}

pub(in crate::trigger) enum Prepared {
    Ready(Box<PreparedCommand>),
    NoReader(Outputs),
}

pub(in crate::trigger) struct PreparedCommand {
    command: Command,
    dir: PathBuf,
    outputs: Outputs,
}

impl PreparedCommand {
    pub(in crate::trigger) fn spawn(self) -> Result<RunningCommand, StartError> {
        let Self { mut command, dir, outputs: Outputs { stdout, stderr } } = self;
        if let Some(output) = stdout {
            command.stdout(output.into_file()?);
        }
        if let Some(output) = stderr {
            command.stderr(output.into_file()?);
        }
        let program = command.get_program().to_owned();
        RunningCommand::spawn(command).map_err(|error| StartError::Spawn {
            program,
            dir,
            error,
        })
    }
}

pub(in crate::trigger) struct Outputs {
    stdout: Option<Output>,
    stderr: Option<Output>,
}

impl Outputs {
    fn new(spec: &TriggerSpec, working_dir: &Path) -> Self {
        let unopened = |redirect: &Option<Redirect>| {
            let Redirect { path, append } = redirect.as_ref()?;
            Some(Output::Unopened { path: working_dir.join(path), append: *append })
        };
        Self { stdout: unopened(&spec.stdout), stderr: unopened(&spec.stderr) }
    }

    #[cfg_attr(not(test), expect(unused_variables))]
    pub(in crate::trigger) fn open_special(
        &mut self,
        root: &Root,
    ) -> Result<PipeReader, StartError> {
        for output in [&mut self.stdout, &mut self.stderr].into_iter().flatten() {
            #[cfg(test)]
            root.run_hook(|hooks| &mut hooks.before_redirect);
            if output.open_if_special()? == PipeReader::Missing {
                return Ok(PipeReader::Missing);
            }
        }
        Ok(PipeReader::NotMissing)
    }
}

enum Output {
    Special(File),
    // <llm-prose>
    /// Kept unopened until right before spawning, because the file may be renamed or
    /// belong to another trigger before then.
    // </llm-prose>
    Unopened {
        path: PathBuf,
        append: bool,
    },
}

impl Output {
    fn open_if_special(&mut self) -> Result<PipeReader, StartError> {
        let Self::Unopened { path, append } = self else {
            return Ok(PipeReader::NotMissing);
        };
        match open_if_special(OpenOptions::new().write(true).append(*append), path) {
            Ok(Opened::Special(file)) => *self = Self::Special(file),
            Ok(Opened::Ordinary) => {}
            Ok(Opened::NoReader) => return Ok(PipeReader::Missing),
            Err(error) => {
                return Err(StartError::Redirect { path: mem::take(path), error });
            }
        }
        Ok(PipeReader::NotMissing)
    }

    fn into_file(self) -> Result<File, StartError> {
        let (path, append) = match self {
            Self::Special(file) => return Ok(file),
            Self::Unopened { path, append } => (path, append),
        };
        let mut options = OpenOptions::new();
        options.create(true).write(true).append(append).truncate(!append);
        open_without_waiting(&options, &path)
            .map_err(|error| StartError::Redirect { path, error })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::trigger) enum PipeReader {
    Missing,
    NotMissing,
}

#[derive(Debug, Error)]
pub(in crate::trigger) enum StartError {
    #[error("its input can't be written to a temporary file: {0}")]
    Input(io::Error),
    #[error("can't open {} for its output: {error}", path.display())]
    Redirect { path: PathBuf, error: io::Error },
    #[error("can't run {} in {}: {error}", program.display(), dir.display())]
    Spawn { program: OsString, dir: PathBuf, error: io::Error },
    #[error("{}", .0.reason)]
    RootMoved(WatchEnd),
}

impl StartError {
    pub(in crate::trigger) fn is_retryable(&self) -> bool {
        match self {
            // <llm-prose>
            // `tempfile` can wrap an error and lose its OS error code, so we check
            // `ErrorKind` here.
            // </llm-prose>
            Self::Input(error) => {
                let is_full = [io::ErrorKind::StorageFull, io::ErrorKind::QuotaExceeded];
                is_full.contains(&error.kind()) || is_start_retryable(error)
            }
            Self::Redirect { error, .. } | Self::Spawn { error, .. } => {
                is_start_retryable(error)
            }
            Self::RootMoved(_) => false,
        }
    }
}
