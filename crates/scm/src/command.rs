// SPDX-License-Identifier: MPL-2.0

use crate::{
    error::ScmError,
    id::{CommitId, ObjectId},
};
use std::{
    env,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

pub(crate) const TIME_LIMIT: Duration = Duration::from_secs(10 * 60);

// <llm-prose>
/// These variables would point Git at another repository (for example, if a Git hook
/// starts the daemon) or change how it reads paths, so we strip them when running `git`,
/// `jj`, and trigger commands.
///
/// Most come from `git rev-parse --local-env-vars`. That command also lists
/// `GIT_NO_REPLACE_OBJECTS`, which we set instead.
// </llm-prose>
pub const LOCAL_VARIABLES: [&str; 19] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_CONFIG",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_DIR",
    "GIT_GRAFT_FILE",
    "GIT_ICASE_PATHSPECS",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_NAMESPACE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_REPLACE_REF_BASE",
    "GIT_SHALLOW_FILE",
    "GIT_WORK_TREE",
    "GIT_GLOB_PATHSPECS",
    "GIT_LITERAL_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
];

#[derive(Clone, Debug)]
pub(crate) struct Git {
    dir: PathBuf,
    store: Option<PathBuf>,
}

impl Git {
    pub(crate) fn in_working_copy(dir: PathBuf) -> Self {
        Self { dir, store: None }
    }

    pub(crate) fn with_store(dir: PathBuf, store: PathBuf) -> Self {
        Self { dir, store: Some(store) }
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn has_own_store(&self) -> bool {
        self.store.is_some()
    }

    pub(crate) async fn has_object(&self, id: &CommitId) -> Result<bool, ScmError> {
        let found = self.run(["cat-file", "-e", &id.to_string()], None).await?;
        match found.code {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            Some(_) | None => Err(found.failed()),
        }
    }

    pub(crate) async fn run<const N: usize>(
        &self,
        args: [&str; N],
        input: Option<Vec<u8>>,
    ) -> Result<Finished, ScmError> {
        // <llm-prose>
        // Git's `core.fsmonitor` might be configured to call watchgoose itself.
        // </llm-prose>
        let mut all = vec![OsString::from("-c"), OsString::from("core.fsmonitor=false")];
        if let Some(store) = &self.store {
            all.extend(["--git-dir".into(), store.into()]);
            all.extend(["--work-tree".into(), self.dir.clone().into()]);
        }
        all.extend(args.map(OsString::from));
        run("git", self.command(), &self.dir, &all, input).await
    }

    fn command(&self) -> Command {
        let mut command = clean_command("git");
        // <llm-prose>
        // - `GIT_NO_LAZY_FETCH` stops a partial clone from using the network.
        // - `GIT_NO_REPLACE_OBJECTS` makes Git use the tree that the commit ID actually
        //   names.
        // - `GIT_OPTIONAL_LOCKS=0` stops Git from writing the index, which can be inside
        //   the root.
        // </llm-prose>
        command
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C");
        // <llm-prose>
        // If `.git` is broken, Git must fail instead of walking up to an ancestor
        // repository.
        // </llm-prose>
        if let Some(parent) = self.dir.parent() {
            command.env("GIT_CEILING_DIRECTORIES", parent);
        }
        command
    }
}

#[expect(clippy::disallowed_methods, reason = "this removes the variables")]
fn clean_command(program: &str) -> Command {
    let mut command = Command::new(program);
    for variable in LOCAL_VARIABLES {
        command.env_remove(variable);
    }
    // <llm-prose>
    // Variables like `GIT_TRACE=1` make Git write to stderr, which we treat as a problem.
    // On Windows, `git_trace` is the same variable, so we match case-insensitively.
    // </llm-prose>
    const TRACE: &[u8] = b"GIT_TRACE";
    for (variable, _) in env::vars_os() {
        let start = variable.as_encoded_bytes().get(..TRACE.len());
        if start.is_some_and(|start| start.eq_ignore_ascii_case(TRACE)) {
            command.env_remove(variable);
        }
    }
    command
}

pub(crate) async fn jj<const N: usize>(
    dir: &Path,
    args: [&str; N],
) -> Result<Finished, ScmError> {
    // <llm-prose>
    // Without `--ignore-working-copy`, jj would take a jj snapshot of the working copy,
    // which writes into the root.
    // </llm-prose>
    let mut all: Vec<OsString> =
        ["--ignore-working-copy", "--no-pager", "--color=never"].map(Into::into).into();
    all.extend(args.map(OsString::from));
    run("jj", clean_command("jj"), dir, &all, None).await
}

async fn run(
    program: &'static str,
    mut command: Command,
    dir: &Path,
    args: &[OsString],
    input: Option<Vec<u8>>,
) -> Result<Finished, ScmError> {
    let stdin = if input.is_some() { Stdio::piped() } else { Stdio::null() };
    command
        .args(args)
        .current_dir(dir)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let spawned = command.spawn().map_err(|error| {
        ScmError::unless_stopped(error, |error| ScmError::Spawn { program, error })
    });
    let mut child = spawned?;
    // <llm-prose>
    // `git check-ignore` writes output as it reads input, so we feed stdin concurrently
    // with reading output. Writing all of stdin first could leave both processes blocked
    // on full pipes.
    // </llm-prose>
    let stdin = child.stdin.take();
    let write = async move {
        let (Some(mut stdin), Some(input)) = (stdin, input) else { return Ok(()) };
        match stdin.write_all(&input).await {
            // <llm-prose>
            // The child's exit status and stderr will explain why it stopped reading.
            // </llm-prose>
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            result => result,
        }
    };
    let words = args.iter().map(|arg| format!(" {}", arg.display()));
    let command = program.to_owned() + &words.collect::<String>();
    let finish = async { tokio::join!(write, child.wait_with_output()) };
    let Ok((written, output)) = timeout(TIME_LIMIT, finish).await else {
        return Err(ScmError::TimedOut { command, dir: dir.to_owned() });
    };
    let output = written.and(output);
    let output = output.map_err(|error| {
        ScmError::unless_stopped(error, |error| ScmError::Pipe { program, error })
    })?;
    Ok(Finished {
        command,
        dir: dir.to_owned(),
        code: output.status.code(),
        stdout: output.stdout,
        stderr: String::from_utf8_lossy(&output.stderr).trim_end().to_owned(),
    })
}

#[derive(Debug)]
pub(crate) struct Finished {
    command: String,
    dir: PathBuf,
    pub(crate) code: Option<i32>,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: String,
}

impl Finished {
    pub(crate) fn output(self) -> Result<Vec<u8>, ScmError> {
        if self.code == Some(0) { Ok(self.stdout) } else { Err(self.failed()) }
    }

    pub(crate) fn line(self) -> Result<String, ScmError> {
        let invalid = self.invalid();
        let mut line = String::from_utf8(self.output()?).map_err(|_| invalid)?;
        if line.ends_with('\n') {
            line.pop();
        }
        Ok(line)
    }

    pub(crate) fn commit_id(self) -> Result<CommitId, ScmError> {
        let invalid = self.invalid();
        ObjectId::parse(&self.line()?).map(CommitId).ok_or(invalid)
    }

    pub(crate) fn failed(self) -> ScmError {
        let Self { command, dir, code, stderr, stdout: _ } = self;
        let message = match (stderr.is_empty(), code) {
            (false, _) => stderr,
            (true, Some(code)) => format!("it exited with status {code}"),
            (true, None) => "it was killed by a signal".to_owned(),
        };
        ScmError::Failed { command, dir, message }
    }

    pub(crate) fn invalid(&self) -> ScmError {
        ScmError::Output { command: self.command.clone() }
    }
}

pub(crate) fn records(output: &[u8]) -> impl Iterator<Item = &[u8]> {
    output.split(|byte| *byte == 0).filter(|record| !record.is_empty())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{collections::BTreeSet, ffi::OsStr};

    #[tokio::test]
    async fn git_doesnt_inherit_the_variables_of_a_repository() {
        let git = Git::in_working_copy("/".into());
        let listed = git.run(["rev-parse", "--local-env-vars"], None).await;
        let names = listed.and_then(Finished::output).expect("git runs");
        let names = String::from_utf8(names).expect("the names are text");
        let command = git.command();
        let changed: BTreeSet<_> =
            command.as_std().get_envs().map(|(name, _)| name).collect();
        assert!(!names.is_empty());
        for name in names.lines() {
            assert!(changed.contains(OsStr::new(name)), "{name} is inherited");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_command_that_hangs_is_stopped() {
        let args = [OsString::from("1000000")];
        let result = run("sleep", clean_command("sleep"), Path::new("/"), &args, None);
        let error = result.await.expect_err("it never ends");
        assert_eq!(
            error.to_string(),
            "`sleep 1000000` in / didn't finish within 10 minutes, so it was stopped"
        );
    }
}
