// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "linux")]
use crate::system::Container;
#[cfg(unix)]
use crate::{
    cli::launch::SPAWN_TIMEOUT,
    system::{config_home, state_home},
};
use crate::{
    cli::launch::{
        Location, load_config,
        spawn::{SCM_CONFIG_VARIABLES, kill, wait_until},
    },
    conversation::{Conversation, JSON, request},
    display::human::in_parentheses,
    lock::LockOwner,
    system::{connect, is_program, lock_owner},
    value::Value,
};
use std::{
    env,
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
#[cfg(not(target_os = "illumos"))]
use std::{fs, io::Write};
#[cfg(not(target_os = "illumos"))]
use tempfile::NamedTempFile;

pub const NO_HOME: &str = "can't find your home directory. Set $HOME in your environment";
pub const OTHER_SETTINGS: &str = "the installed service has other settings, such as \
     another PATH. To replace it, run `watchgoose uninstall`, and then `watchgoose \
     install`";
pub const RETRY: Duration = Duration::from_millis(200);

// <llm-prose>
/// This is longer than the 45 seconds each service gives the daemon to stop, because
/// `systemctl` waits for the daemon to stop, and we wait after `launchctl bootout`.
// </llm-prose>
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

pub fn check_location(location: &Location) -> Result<(), String> {
    let problem = if location.socket.is_some() || location.test_state_dir.is_some() {
        "the service always uses the default socket. Leave out `--socket` and `--test-state-dir`"
    } else if is_in_container() {
        "a container can't have a service of its own. Run `watchgoose start` instead"
    } else {
        return Ok(());
    };
    Err(problem.to_owned())
}

fn is_in_container() -> bool {
    #[cfg(target_os = "linux")]
    return Container::current().is_some();
    #[cfg(not(target_os = "linux"))]
    false
}

pub struct Settings {
    pub program: PathBuf,
    pub config_file: PathBuf,
    pub environment: Vec<(&'static str, OsString)>,
}

impl Settings {
    pub fn of_shell(location: &Location) -> Result<Self, String> {
        let config_file = location.config_file()?.ok_or(NO_HOME)?;
        load_config(Some(&config_file))?;
        let program = env::current_exe().ok().filter(|program| is_program(program));
        let program = program.ok_or("can't find the file of this program. Try again")?;
        let search_path = env::var_os("PATH").ok_or("PATH isn't set")?;
        #[cfg(windows)]
        let search_path = without_empty_entries(&search_path)?;
        check_search_path(&search_path)?;
        let mut environment = vec![("PATH", search_path)];
        #[cfg(unix)]
        environment.extend([
            ("XDG_CONFIG_HOME", config_home().ok_or(NO_HOME)?.into()),
            ("XDG_STATE_HOME", state_home().ok_or(NO_HOME)?.into()),
        ]);
        // <llm-prose>
        // Watchgoose itself doesn't read `XDG_CONFIG_HOME` on Windows, but Git does.
        // </llm-prose>
        #[cfg(windows)]
        environment
            .extend(env::var_os("XDG_CONFIG_HOME").map(|dir| ("XDG_CONFIG_HOME", dir)));
        for name in SCM_CONFIG_VARIABLES {
            environment.extend(env::var_os(name).map(|value| (name, value)));
        }
        Ok(Self { program, config_file, environment })
    }
}

// <llm-prose>
/// On Windows, installers often leave an extra semicolon in `PATH`, where an empty
/// entry has no meaning.
// </llm-prose>
#[cfg(windows)]
fn without_empty_entries(path: &OsStr) -> Result<OsString, String> {
    let entries = env::split_paths(path).filter(|entry| !entry.as_os_str().is_empty());
    env::join_paths(entries).map_err(|error| format!("PATH can't be used: {error}"))
}

fn check_search_path(path: &OsStr) -> Result<(), String> {
    let Some(entry) = env::split_paths(path).find(|entry| !entry.is_absolute()) else {
        return Ok(());
    };
    Err(if entry.as_os_str().is_empty() {
        "PATH has an empty entry. Remove the extra colon, and try again".to_owned()
    } else {
        let entry = entry.display();
        format!(
            "PATH contains `{entry}`, which isn't an absolute path. Remove it, and try again"
        )
    })
}

pub fn text<'a>(value: &'a OsStr, kind: &str) -> Result<&'a str, String> {
    value.to_str().filter(|text| !text.contains(char::is_control)).ok_or_else(|| {
        format!(
            "{kind} can't contain {value:?}, because it isn't UTF-8 or has a control character"
        )
    })
}

pub fn check_no_daemon(lock: &Path) -> Result<(), String> {
    match lock_owner(lock) {
        LockOwner::Nobody => Ok(()),
        LockOwner::Daemon(owner) => Err(format!(
            "a daemon that isn't the service is running{}. Stop it with `watchgoose \
             stop`, and try again",
            in_parentheses(owner)
        )),
    }
}

#[cfg(not(target_os = "illumos"))]
pub fn create_file(path: &Path, contents: &str) -> io::Result<()> {
    let dir = path.parent().expect("a file of a service is in a directory");
    fs::create_dir_all(dir)?;
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(contents.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)?;
    Ok(())
}

pub fn wait_for_answer<F>(
    socket: &Path,
    timeout: Duration,
    log: &str,
    mut is_running: F,
) -> Result<(), String>
where
    F: FnMut() -> Result<bool, String>,
{
    let deadline = Instant::now() + timeout;
    loop {
        let Err(error) = ask_version(socket) else { return Ok(()) };
        let problem = if !is_running()? {
            "has ended".to_owned()
        } else if Instant::now() >= deadline {
            format!("didn't respond within {} seconds: {error}", timeout.as_secs())
        } else {
            thread::sleep(RETRY);
            continue;
        };
        return Err(format!("the service was started, but its daemon {problem}. {log}"));
    }
}

fn ask_version(socket: &Path) -> Result<(), String> {
    let stream = connect(socket).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    stream.set_read_timeout(Some(SPAWN_TIMEOUT)).map_err(|error| error.to_string())?;
    let answer = Conversation::new(&stream).exchange(&request("version", &[]), JSON)?;
    let error = answer.get("error").and_then(Value::as_str);
    error.map_or(Ok(()), |error| Err(error.to_owned()))
}

pub fn failed_installation(error: &str, removed: Result<(), String>) -> String {
    match removed {
        Ok(()) => format!("{error}\n\nThe service isn't installed"),
        Err(cleanup) => format!(
            "{error}\n\nThe service couldn't be removed again: {cleanup}\n\nTo try once more, run \
             `watchgoose uninstall`"
        ),
    }
}

pub fn run(command: &mut Command) -> io::Result<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if wait_until(&mut child, Instant::now() + COMMAND_TIMEOUT)?.is_none() {
        kill(&mut child);
        return Err(io::Error::other("it was still running after a minute"));
    }
    child.wait_with_output()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn empty_entries_of_a_search_path_are_left_out() {
        let path = without_empty_entries(OsStr::new(r"C:\bin;;C:\my tools;"));
        assert_eq!(path, Ok(r"C:\bin;C:\my tools".into()));
        let relative = check_search_path(OsStr::new(r"C:\bin;tools"));
        let error = relative.expect_err("it's relative");
        assert!(error.contains("PATH contains `tools`"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_search_path_only_has_absolute_paths() {
        assert_eq!(check_search_path(OsStr::new("/bin:/my tools")), Ok(()));
        for (path, expected) in [
            ("/bin:bin", "PATH contains `bin`"),
            (".:/bin", "PATH contains `.`"),
            ("/bin:", "extra colon"),
            (":/bin", "extra colon"),
            ("/bin::/sbin", "extra colon"),
        ] {
            let error = check_search_path(OsStr::new(path)).expect_err("it's relative");
            assert!(error.contains(expected), "{path}: {error}");
        }
    }
}
