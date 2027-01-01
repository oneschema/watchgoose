// SPDX-License-Identifier: MPL-2.0

use super::common::{
    OTHER_SETTINGS, RETRY, Settings, check_location, check_no_daemon, create_file,
    failed_installation, run, text, wait_for_answer,
};
use crate::{
    cli::{
        daemon::DaemonOptions,
        launch::{Launcher, Location, SPAWN_TIMEOUT},
    },
    conversions,
    display::answers::{PartStatus, ServicePart},
    lock::{DaemonLock, LockError, LockOwner},
    paths::Paths,
    system::{
        find_state_dir, is_program, lock_owner, lock_path, open_log, spawn_in_background,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;
use watchgoose_sys::windows::security::{Sid, is_administrator};

const MARKER: &str = "Installed by `watchgoose install`";
const ELEVATED: &str = "a daemon for elevated shells can't be a service. Use a shell that doesn't \
                        run as administrator, or run `watchgoose start` here";
const RESTART_DELAY: Duration = Duration::from_secs(5);
const STOP_ATTEMPTS: u32 = 50;

pub fn install(location: &Location) -> Result<ServicePart, String> {
    check_shell(location)?;
    let description = Description::new(Settings::of_shell(location)?)?;
    let paths = location.paths(&DaemonOptions::default())?;
    let service = Service::of_user()?;
    let is_new = service.install(&description, location, &paths)?;
    Ok(ServicePart {
        status: PartStatus::of_install(is_new),
        file: Some(conversions::path(&service.file)),
        kind: "scheduled task",
        notes: vec![log_note(&paths)],
    })
}

pub fn uninstall(location: &Location) -> Result<ServicePart, String> {
    check_shell(location)?;
    let service = Service::of_user()?;
    let was_installed = service.has_task()? | service.description()?.is_some();
    if was_installed {
        service.remove(location)?;
    }
    Ok(ServicePart::new(PartStatus::of_uninstall(was_installed)))
}

pub fn start_installed(location: &Location) -> Result<bool, String> {
    if check_shell(location).is_err() {
        return Ok(false);
    }
    let service = Service::of_user()?;
    let Some(description) = service.description()? else {
        return Ok(false);
    };
    if !is_program(Path::new(&description.program)) {
        return Err(format!(
            "the service runs {}, which doesn't exist any more. Run `watchgoose \
             uninstall`, and then `watchgoose install`",
            description.program
        ));
    }
    if !service.has_task()? {
        let error = "the service's scheduled task is gone. Run `watchgoose install`";
        return Err(error.to_owned());
    }
    service.start(&location.paths(&DaemonOptions::default())?)?;
    Ok(true)
}

pub fn stop_installed(location: &Location) -> Result<bool, String> {
    if check_shell(location).is_err() {
        return Ok(false);
    }
    let service = Service::of_user()?;
    if lock_owner(&service.lock) == LockOwner::Nobody {
        return Ok(false);
    }
    service.stop(location)?;
    Ok(true)
}

// <llm-prose>
/// Runs in the scheduled task and restarts the daemon until it exits with 0 or the
/// service is stopped. Task Scheduler's own `RestartOnFailure` doesn't restart a program
/// that crashes or fails.
// </llm-prose>
pub fn supervise(location: &Location) -> Result<(), String> {
    let service = Service::of_user()?;
    let paths = location.paths(&DaemonOptions::default())?;
    let _lock = match DaemonLock::acquire(&service.lock) {
        Ok(lock) => lock,
        Err(LockError::Held { .. }) => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    // <llm-prose>
    // An interrupted `watchgoose stop` can leave its request behind.
    // </llm-prose>
    let _ = fs::remove_file(&service.stop_request);
    let log = open_log(&paths.log)?.ok_or("the service has no log file")?;
    while let Some(description) = service.description()? {
        let ended = log.try_clone().and_then(|stdout| {
            let mut command = Command::new(&description.program);
            command
                .args(["start", "--foreground", "--logfile=-", "--config-file"])
                .arg(&description.config_file)
                .envs(&description.environment)
                .stdin(Stdio::null())
                .stdout(stdout)
                .stderr(log.try_clone()?);
            spawn_in_background(&mut command)?.wait()
        });
        let problem = match ended {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => format!("the daemon has ended ({status})"),
            Err(error) => format!("the daemon can't be started: {error}"),
        };
        let delay = RESTART_DELAY.as_secs();
        let _ = writeln!(&log, "{problem}. It is started again in {delay} seconds");
        let restart = Instant::now() + RESTART_DELAY;
        while Instant::now() < restart {
            if service.stop_request.exists() {
                return Ok(());
            }
            thread::sleep(RETRY);
        }
    }
    Ok(())
}

fn check_shell(location: &Location) -> Result<(), String> {
    check_location(location)?;
    if is_administrator().map_err(|error| error.to_string())? {
        return Err(ELEVATED.to_owned());
    }
    Ok(())
}

fn log_note(paths: &Paths) -> String {
    format!("Its log is {}.", paths.log.as_path().display())
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Description {
    marker: String,
    program: String,
    config_file: String,
    environment: BTreeMap<String, String>,
}

impl Description {
    fn new(settings: Settings) -> Result<Self, String> {
        let Settings { program, config_file, environment } = settings;
        let text = |value: &OsStr| text(value, "the service").map(str::to_owned);
        let environment = environment
            .iter()
            .map(|(name, value)| Ok(((*name).to_owned(), text(value)?)))
            .collect::<Result<_, String>>()?;
        Ok(Self {
            marker: MARKER.to_owned(),
            program: text(program.as_os_str())?,
            config_file: text(config_file.as_os_str())?,
            environment,
        })
    }

    // <llm-prose>
    /// `conhost.exe --headless` gives the supervisor a console without a window. Without
    /// it, a terminal would open at each login.
    // </llm-prose>
    fn task(&self, user: &str) -> String {
        // <llm-prose>
        // Windows file names can't contain the other XML special characters.
        // </llm-prose>
        let program = self.program.replace('&', "&amp;");
        format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>watchgoose, a file system watcher. {MARKER}</Description></RegistrationInfo>
  <Triggers><LogonTrigger><UserId>{user}</UserId></LogonTrigger></Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec><Command>%SystemRoot%\System32\conhost.exe</Command><Arguments>--headless "{program}" supervise</Arguments></Exec>
  </Actions>
</Task>
"#
        )
    }
}

struct Service {
    file: PathBuf,
    // <llm-prose>
    /// The supervisor keeps this file locked while it runs. `schtasks` could tell us
    /// whether the task is running, but only in the system language.
    // </llm-prose>
    lock: PathBuf,
    // <llm-prose>
    /// Tells the supervisor not to restart the daemon. If the daemon keeps failing,
    /// there may be no daemon to stop, and the supervisor would keep running.
    // </llm-prose>
    stop_request: PathBuf,
    task: String,
    user: Sid,
}

impl Service {
    fn of_user() -> Result<Self, String> {
        let dir = find_state_dir(None).map_err(|error| error.to_string())?;
        let user = Sid::user().map_err(|error| error.to_string())?;
        Ok(Self {
            file: dir.join("service.json"),
            lock: dir.join("service.lock"),
            stop_request: dir.join("service.stop"),
            task: format!("watchgoose-{}", user.as_str()),
            user,
        })
    }

    fn install(
        &self,
        description: &Description,
        location: &Location,
        paths: &Paths,
    ) -> Result<bool, String> {
        let has_task = self.has_task()?;
        let is_new = match self.description()? {
            Some(existing) if existing == *description => false,
            None if !has_task => true,
            Some(_) | None => return Err(OTHER_SETTINGS.to_owned()),
        };
        if lock_owner(&self.lock) == LockOwner::Nobody {
            check_no_daemon(&lock_path(paths))?;
        }
        if is_new {
            let contents = serde_json::to_string_pretty(description)
                .expect("strings can be written as JSON");
            create_file(&self.file, &contents).map_err(|error| {
                format!("can't create {}: {error}", self.file.display())
            })?;
        }
        let created = if has_task { Ok(()) } else { self.create_task(description) };
        match created.and_then(|()| self.start(paths)) {
            Ok(()) => Ok(is_new),
            Err(error) if !is_new => Err(error),
            Err(error) => Err(failed_installation(&error, self.remove(location))),
        }
    }

    fn description(&self) -> Result<Option<Description>, String> {
        let file = self.file.display();
        let contents = match fs::read(&self.file) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("can't read {file}: {error}")),
        };
        match serde_json::from_slice::<Description>(&contents) {
            Ok(description) if description.marker == MARKER => Ok(Some(description)),
            Ok(_) | Err(_) => Err(format!(
                "{file} wasn't written by watchgoose, so watchgoose doesn't use or \
                 change it. Move it away, and try again"
            )),
        }
    }

    // <llm-prose>
    /// `schtasks` also fails if the task doesn't exist, and only says why in the system
    /// language. If it fails for another reason, creating the task fails too and reports the
    /// problem.
    // </llm-prose>
    fn has_task(&self) -> Result<bool, String> {
        let output =
            run(Command::new("schtasks").args(["/query", "/tn", &self.task, "/xml"]))
                .map_err(|error| format!("can't run `schtasks`: {error}"))?;
        if !output.status.success() {
            return Ok(false);
        }
        if String::from_utf8_lossy(&output.stdout).contains(MARKER) {
            return Ok(true);
        }
        Err(format!(
            "the scheduled task {} wasn't created by watchgoose, so watchgoose doesn't \
             use or change it. Delete it in Task Scheduler, and try again",
            self.task
        ))
    }

    fn create_task(&self, description: &Description) -> Result<(), String> {
        let xml = format!("\u{feff}{}", description.task(self.user.as_str()));
        let utf16: Vec<u8> = xml.encode_utf16().flat_map(u16::to_le_bytes).collect();
        // <llm-prose>
        // `schtasks` can't read the file while we have it open for writing.
        // </llm-prose>
        let written = NamedTempFile::new()
            .and_then(|mut file| file.write_all(&utf16).map(|()| file.into_temp_path()));
        let file = written.map_err(|error| format!("can't write a file: {error}"))?;
        self.schtasks("/create", &[OsStr::new("/xml"), file.as_os_str()])
    }

    // <llm-prose>
    /// Runs the task only once no supervisor holds the lock. An earlier one either
    /// restarts the daemon itself or is about to exit because its daemon was stopped.
    // </llm-prose>
    fn start(&self, paths: &Paths) -> Result<(), String> {
        let mut has_run = false;
        wait_for_answer(&paths.socket, SPAWN_TIMEOUT, &log_note(paths), || {
            if !has_run && lock_owner(&self.lock) == LockOwner::Nobody {
                self.schtasks("/run", &[])?;
                has_run = true;
            }
            Ok(true)
        })
    }

    fn remove(&self, location: &Location) -> Result<(), String> {
        if self.has_task()? {
            self.schtasks("/delete", &[OsStr::new("/f")])?;
        }
        if let Err(error) = fs::remove_file(&self.file)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(format!("can't delete {}: {error}", self.file.display()));
        }
        self.stop(location).map_err(|error| {
            format!(
                "the service won't start again, but it couldn't be stopped: {error}. To stop its \
                 daemon, run `watchgoose stop`"
            )
        })?;
        let _ = fs::remove_file(&self.lock);
        Ok(())
    }

    // <llm-prose>
    /// Asks the supervisor to exit. Ending the task would only stop `conhost.exe`, and
    /// `taskkill` needs permissions a user may not have over SSH. The supervisor may be
    /// starting another daemon at the same time, so we may have to stop that one too.
    // </llm-prose>
    fn stop(&self, location: &Location) -> Result<(), String> {
        let launcher = Launcher::new(location.clone(), |_| {})?;
        for _ in 0..STOP_ATTEMPTS {
            let is_supervised = lock_owner(&self.lock) != LockOwner::Nobody;
            if is_supervised {
                fs::write(&self.stop_request, "").map_err(|error| {
                    format!("can't write {}: {error}", self.stop_request.display())
                })?;
            }
            launcher.stop().map_err(|error| error.to_string())?;
            if !is_supervised {
                let _ = fs::remove_file(&self.stop_request);
                return Ok(());
            }
            thread::sleep(RETRY);
        }
        Err("the process that restarts the daemon is still running. End it in Task Manager, and \
             try again"
            .to_owned())
    }

    fn schtasks(&self, action: &str, args: &[&OsStr]) -> Result<(), String> {
        let mut command = Command::new("schtasks");
        command.args([action, "/tn", &self.task]).args(args);
        let why = match run(&mut command) {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => String::from_utf8_lossy(&output.stderr).into_owned(),
            Err(error) => error.to_string(),
        };
        Err(format!("`schtasks {action} /tn {}` failed: {}", self.task, why.trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROGRAM: &str = r"C:\my tools\R&D 100%\watchgoose.exe";

    fn settings() -> Settings {
        Settings {
            program: PROGRAM.into(),
            config_file: r"C:\Users\me\config.toml".into(),
            environment: vec![("PATH", r"C:\Windows;C:\my tools".into())],
        }
    }

    #[test]
    fn the_file_describes_how_the_daemon_runs() {
        let description = Description::new(settings()).expect("it can run");
        let expected = Description {
            marker: MARKER.to_owned(),
            program: PROGRAM.to_owned(),
            config_file: r"C:\Users\me\config.toml".to_owned(),
            environment: BTreeMap::from([(
                "PATH".to_owned(),
                r"C:\Windows;C:\my tools".to_owned(),
            )]),
        };
        assert_eq!(description, expected);
    }

    #[test]
    fn the_task_runs_the_supervisor_without_a_window() {
        let description = Description::new(settings()).expect("it can run");
        let task = description.task("S-1-5-21-1");
        for expected in [
            r"<Command>%SystemRoot%\System32\conhost.exe</Command>",
            r#"<Arguments>--headless "C:\my tools\R&amp;D 100%\watchgoose.exe" supervise</Arguments>"#,
            "<UserId>S-1-5-21-1</UserId>",
            MARKER,
        ] {
            assert!(task.contains(expected), "{expected}: {task}");
        }
    }

    #[test]
    fn a_file_of_somebody_else_stays_as_it_is() {
        let dir = tempfile::tempdir().expect("directory created");
        let service = Service {
            file: dir.path().join("service.json"),
            lock: dir.path().join("service.lock"),
            stop_request: dir.path().join("service.stop"),
            task: "watchgoose-test-that-does-not-exist".to_owned(),
            user: Sid::user().expect("we are a user"),
        };
        assert_eq!(service.description(), Ok(None));
        assert_eq!(service.has_task(), Ok(false));
        for contents in ["", "{}", r#"{"marker":"mine"}"#] {
            fs::write(&service.file, contents).expect("file written");
            let error = service.description().expect_err("the file isn't ours");
            assert!(error.contains("wasn't written by watchgoose"), "{error}");
        }
        let description = Description::new(settings()).expect("it can run");
        let contents = serde_json::to_string(&description).expect("it can be written");
        fs::write(&service.file, contents).expect("file written");
        assert_eq!(service.description(), Ok(Some(description)));
    }
}
