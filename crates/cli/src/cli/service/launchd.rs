// SPDX-License-Identifier: MPL-2.0

use super::common::{
    COMMAND_TIMEOUT, NO_HOME, OTHER_SETTINGS, RETRY, Settings, check_location,
    check_no_daemon, create_file, failed_installation, run, text, wait_for_answer,
};
use crate::{
    cli::{
        daemon::DaemonOptions,
        launch::{Location, SPAWN_TIMEOUT},
    },
    conversions,
    display::answers::{PartStatus, ServicePart},
    paths::Paths,
    system::{canonicalize, lock_path},
};
use nix::unistd::{Uid, User};
use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::Instant,
};

const LABEL: &str = "dev.watchgoose.daemon";
const LAUNCHCTL: &str = "/bin/launchctl";
const HEADER: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- Installed by `watchgoose install`"#;
const NO_SESSION: &str = "macOS only runs this service while you're logged in on the screen of \
                          the Mac, and you aren't. Log in there, and try again. To use \
                          watchgoose without that, run `watchgoose uninstall` if you \
                          installed the service, and then `watchgoose start`";
const PRIVACY: &str = "If macOS doesn't let it read a directory, such as Documents or one on an \
                       external drive, allow that for `watchgoose` in System Settings, \
                       under Privacy & Security.";

// <llm-prose>
/// `launchctl print` exits with 112 when there is no graphical session, and with 113
/// when launchd doesn't know about the service.
// </llm-prose>
const NO_DOMAIN_EXIT: i32 = 112;
const NO_SERVICE_EXIT: i32 = 113;

// <llm-prose>
/// `launchctl bootout` can exit with this while the daemon is still stopping.
// </llm-prose>
const IN_PROGRESS_EXIT: i32 = 36;

pub fn install(location: &Location) -> Result<ServicePart, String> {
    check_location(location)?;
    let settings = Settings::of_shell(location)?;
    let paths = location.paths(&DaemonOptions::default())?;
    let service = Service::of_user(&paths)?;
    let plist = render(&settings, paths.log.as_path())?;
    let is_new = service.install(&plist, &paths.socket, &lock_path(&paths))?;
    Ok(ServicePart {
        status: PartStatus::of_install(is_new),
        file: Some(conversions::path(&service.plist)),
        kind: "launch agent",
        notes: vec![format!("{}.", service.log), PRIVACY.to_owned()],
    })
}

pub fn uninstall(location: &Location) -> Result<ServicePart, String> {
    check_location(location)?;
    let paths = location.find_paths(&DaemonOptions::default())?;
    Ok(ServicePart::new(PartStatus::of_uninstall(Service::of_user(&paths)?.uninstall()?)))
}

// <llm-prose>
/// Returns `false` if there is no service, so the caller can start a daemon itself.
// </llm-prose>
pub fn start_installed(location: &Location) -> Result<bool, String> {
    if check_location(location).is_err() {
        return Ok(false);
    }
    let paths = location.paths(&DaemonOptions::default())?;
    Service::of_user(&paths)?.start_installed(&paths.socket)
}

// <llm-prose>
/// Stops a daemon that keeps failing. It isn't running between attempts, and only
/// launchd can cancel the next one.
// </llm-prose>
pub fn stop_installed(location: &Location) -> Result<bool, String> {
    if check_location(location).is_err() {
        return Ok(false);
    }
    let paths = location.find_paths(&DaemonOptions::default())?;
    Service::of_user(&paths)?.stop_installed()
}

struct Service {
    plist: PathBuf,
    launchctl: PathBuf,
    domain: String,
    log: String,
}

impl Service {
    // <llm-prose>
    /// Takes the home directory from the user database instead of `$HOME`, because that's
    /// where macOS looks for launch agents at login.
    // </llm-prose>
    fn of_user(paths: &Paths) -> Result<Self, String> {
        let uid = Uid::effective();
        let user = User::from_uid(uid).map_err(|error| error.to_string())?;
        let home = user.map(|user| user.dir).ok_or(NO_HOME)?;
        Ok(Self {
            plist: home.join("Library/LaunchAgents").join(format!("{LABEL}.plist")),
            launchctl: LAUNCHCTL.into(),
            domain: format!("gui/{uid}"),
            log: format!("Its log is {}", paths.log.as_path().display()),
        })
    }

    fn install(&self, plist: &str, socket: &Path, lock: &Path) -> Result<bool, String> {
        let job = self.job_unless_foreign()?;
        let existing = self.contents_unless_foreign()?;
        if existing.as_ref().is_some_and(|existing| existing != plist.as_bytes()) {
            return Err(OTHER_SETTINGS.to_owned());
        }
        if job == Job::NoSession {
            return Err(NO_SESSION.to_owned());
        }
        let is_new = existing.is_none();
        // <llm-prose>
        // If only the file was deleted, launchd still has the job with its old settings.
        // </llm-prose>
        if is_new && job.is_loaded() {
            self.remove()?;
        }
        if is_new || job != Job::Runs {
            check_no_daemon(lock)?;
        }
        if is_new {
            create_file(&self.plist, plist).map_err(|error| {
                format!("can't create {}: {error}", self.plist.display())
            })?;
        }
        match self.start(socket) {
            Ok(()) => Ok(is_new),
            Err(error) if !is_new => Err(error),
            Err(error) => Err(failed_installation(&error, self.remove())),
        }
    }

    fn uninstall(&self) -> Result<bool, String> {
        let is_loaded = self.job_unless_foreign()?.is_loaded();
        if self.contents_unless_foreign()?.is_none() && !is_loaded {
            return Ok(false);
        }
        self.remove().map(|()| true)
    }

    fn start_installed(&self, socket: &Path) -> Result<bool, String> {
        if self.contents_unless_foreign()?.is_none() {
            return Ok(false);
        }
        self.start(socket)?;
        Ok(true)
    }

    // <llm-prose>
    /// Returns `false` for a service that isn't ours, because `watchgoose stop` can still
    /// ask its daemon to stop.
    // </llm-prose>
    fn stop_installed(&self) -> Result<bool, String> {
        let Ok(Some(_)) = self.contents_unless_foreign() else { return Ok(false) };
        match self.job_unless_foreign() {
            Ok(Job::WaitsForRestart) => self.unload().map(|()| true),
            Ok(Job::NoSession | Job::Absent | Job::Stopped | Job::Runs) | Err(_) => {
                Ok(false)
            }
        }
    }

    fn contents_unless_foreign(&self) -> Result<Option<Vec<u8>>, String> {
        let plist = self.plist.display();
        match fs::read(&self.plist) {
            Ok(contents) if contents.starts_with(HEADER.as_bytes()) => Ok(Some(contents)),
            Ok(_) => Err(format!(
                "{plist} wasn't installed by watchgoose, so watchgoose doesn't use or \
                 change it. To replace it, run `launchctl bootout {}`, delete it, and \
                 try again",
                self.target()
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("can't read {plist}: {error}")),
        }
    }

    fn start(&self, socket: &Path) -> Result<(), String> {
        match self.job_unless_foreign()? {
            Job::NoSession => return Err(NO_SESSION.to_owned()),
            Job::Absent => self.bootstrap()?,
            Job::Stopped | Job::WaitsForRestart | Job::Runs => self.kickstart()?,
        }
        wait_for_answer(socket, SPAWN_TIMEOUT, &self.log, || {
            match self.job_unless_foreign()? {
                Job::Runs => Ok(true),
                // <llm-prose>
                // Right after `watchgoose stop`, launchd can still treat the old process
                // as running, so `kickstart` does nothing.
                // </llm-prose>
                Job::Stopped => self.kickstart().map(|()| true),
                Job::NoSession | Job::Absent | Job::WaitsForRestart => Ok(false),
            }
        })
    }

    // <llm-prose>
    /// `launchctl bootstrap` fails with the same "Input/output error" for a disabled
    /// service as for other errors, so we check whether it's disabled ourselves.
    // </llm-prose>
    fn bootstrap(&self) -> Result<(), String> {
        let plist = self.plist.to_string_lossy();
        let bootstrap = self.launchctl(&["bootstrap", &self.domain, &plist]);
        let Err(error) = bootstrap else { return Ok(()) };
        let services =
            self.launchctl(&["print-disabled", &self.domain]).unwrap_or_default();
        let is_disabled = |state| services.contains(&format!("\"{LABEL}\" => {state}"));
        Err(if ["disabled", "true"].into_iter().any(is_disabled) {
            format!(
                "the service is disabled in launchd. To allow it again, run `launchctl enable \
                 {}`, and try again",
                self.target()
            )
        } else {
            format!(
                "{error}\n\nIf watchgoose is switched off in System Settings, under \
                 General, Login Items & Extensions, switch it on there, and try again"
            )
        })
    }

    fn kickstart(&self) -> Result<(), String> {
        self.launchctl(&["kickstart", &self.target()]).map(drop)
    }

    fn remove(&self) -> Result<(), String> {
        self.unload()?;
        match fs::remove_file(&self.plist) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("can't delete {}: {error}", self.plist.display())),
        }
    }

    // <llm-prose>
    /// `launchctl bootout` returns before the daemon has exited, and the service can't
    /// be loaded again until then.
    // </llm-prose>
    fn unload(&self) -> Result<(), String> {
        if self.job_unless_foreign()?.is_loaded() {
            let args = ["bootout", &self.target()];
            let output = self.run(&args)?;
            match output.status.code() {
                Some(0 | IN_PROGRESS_EXIT) => {}
                Some(_) | None => return Err(failure(&args, &output)),
            }
        }
        let deadline = Instant::now() + COMMAND_TIMEOUT;
        while self.job_unless_foreign()?.is_loaded() {
            if Instant::now() >= deadline {
                let seconds = COMMAND_TIMEOUT.as_secs();
                return Err(format!(
                    "the daemon is still running after {seconds} seconds"
                ));
            }
            thread::sleep(RETRY);
        }
        Ok(())
    }

    fn job_unless_foreign(&self) -> Result<Job, String> {
        let args = ["print", &self.target()];
        let output = self.run(&args)?;
        match output.status.code() {
            Some(NO_DOMAIN_EXIT) => return Ok(Job::NoSession),
            Some(NO_SERVICE_EXIT) => return Ok(Job::Absent),
            Some(0) => {}
            Some(_) | None => return Err(failure(&args, &output)),
        }
        let printed = String::from_utf8_lossy(&output.stdout);
        let (Some(file), Some(state)) =
            (field(&printed, "path"), field(&printed, "state"))
        else {
            return Err(format!(
                "`launchctl print {}` doesn't say which file the service has, or whether it runs",
                self.target()
            ));
        };
        let file = Path::new(file);
        let is_same = || canonicalize(file).ok() == canonicalize(&self.plist).ok();
        if file != self.plist && !(file.exists() && is_same()) {
            return Err(format!(
                "launchd uses {} for {LABEL}, not {}. To remove that service, run `launchctl \
                 bootout {}`, and remove it with whatever installed it",
                file.display(),
                self.plist.display(),
                self.target()
            ));
        }
        Ok(Job::from_state(state))
    }

    fn target(&self) -> String {
        format!("{}/{LABEL}", self.domain)
    }

    fn launchctl(&self, args: &[&str]) -> Result<String, String> {
        let output = self.run(args)?;
        if !output.status.success() {
            return Err(failure(args, &output));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn run(&self, args: &[&str]) -> Result<Output, String> {
        run(Command::new(&self.launchctl).args(args))
            .map_err(|error| format!("`launchctl {}` failed: {error}", args.join(" ")))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Job {
    NoSession,
    Absent,
    // <llm-prose>
    /// The daemon exited with code 0, so launchd doesn't restart it.
    // </llm-prose>
    Stopped,
    WaitsForRestart,
    Runs,
}

impl Job {
    fn is_loaded(self) -> bool {
        match self {
            Self::NoSession | Self::Absent => false,
            Self::Stopped | Self::WaitsForRestart | Self::Runs => true,
        }
    }

    // <llm-prose>
    /// Every other state, such as `xpcproxy` or `SIGTERMed`, represents a process that
    /// is starting or stopping.
    // </llm-prose>
    fn from_state(state: &str) -> Self {
        match state {
            "not running" => Self::Stopped,
            "spawn scheduled" => Self::WaitsForRestart,
            _ => Self::Runs,
        }
    }
}

// <llm-prose>
/// Finds a field of the service itself. Nested fields can have the same names, and are
/// indented further.
// </llm-prose>
fn field<'a>(printed: &'a str, name: &str) -> Option<&'a str> {
    printed
        .lines()
        .find_map(|line| line.strip_prefix('\t')?.strip_prefix(name)?.strip_prefix(" = "))
}

fn failure(args: &[&str], output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let why =
        stderr.lines().next().map_or_else(|| output.status.to_string(), str::to_owned);
    format!("`launchctl {}` failed: {why}", args.join(" "))
}

fn render(settings: &Settings, log: &Path) -> Result<String, String> {
    let Settings { program, config_file, environment } = settings;
    let program = escaped(program.as_os_str())?;
    let config_file = escaped(config_file.as_os_str())?;
    let log = escaped(log.as_os_str())?;
    let mut variables = String::new();
    for (name, value) in environment {
        let value = escaped(value)?;
        variables +=
            &format!("        <key>{name}</key>\n        <string>{value}</string>\n");
    }
    Ok(format!(
        r#"{HEADER}. `watchgoose uninstall` deletes this file. -->
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{program}</string>
        <string>start</string>
        <string>--foreground</string>
        <string>--logfile=-</string>
        <string>--config-file={config_file}</string>
    </array>
    <key>EnvironmentVariables</key>
    <dict>
{variables}    </dict>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>ExitTimeOut</key>
    <integer>45</integer>
    <key>StandardErrorPath</key>
    <string>{log}</string>
</dict>
</plist>
"#
    ))
}

fn escaped(value: &OsStr) -> Result<String, String> {
    let text = text(value, "a launch agent")?;
    Ok(text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::DaemonLock;
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::{ffi::OsStrExt, fs::PermissionsExt, net::UnixListener},
    };
    use tempfile::TempDir;

    // --- The service ---

    const FAKE_LAUNCHCTL: &str = r#"#!/bin/sh
cd "${0%/*}" || exit 9
case "$1" in print*) ;; *) echo "$*" >> calls ;; esac
if [ -e "fail-$1" ]; then echo "$1 went wrong" >&2; echo "Try again as root" >&2; exit 5; fi
case "$1" in
    print)
        [ "$2" = gui/7/dev.watchgoose.daemon ] || exit 9
        [ ! -e no-session ] || exit 112
        [ -e state ] || exit 113
        printf 'gui/7/dev.watchgoose.daemon = {\n\tpath = %s\n\tstate = %s\n\n' \
            "$(cat file)" "$(cat state)"
        printf '\tresource coalition = {\n\t\tstate = active\n\t}\n}\n' ;;
    print-disabled) if [ -e disabled ]; then cat disabled; fi ;;
    bootstrap)
        printf '%s' "$3" > file
        if [ -e crash ]; then printf 'spawn scheduled'; else printf running; fi > state ;;
    kickstart)
        if [ -e late ]; then rm late; printf 'not running'
        elif [ -e crash ]; then printf 'spawn scheduled'
        else printf running; fi > state ;;
    bootout) rm state; if [ -e slow ]; then exit 36; fi ;;
esac
"#;
    const TARGET: &str = "gui/7/dev.watchgoose.daemon";

    struct Launchd {
        dir: TempDir,
        service: Service,
    }

    impl Launchd {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("directory created");
            let launchctl = dir.path().join("launchctl");
            fs::write(&launchctl, FAKE_LAUNCHCTL).expect("file written");
            fs::set_permissions(&launchctl, fs::Permissions::from_mode(0o700))
                .expect("mode set");
            let service = Service {
                plist: dir.path().join("agents/dev.watchgoose.daemon.plist"),
                launchctl,
                domain: "gui/7".to_owned(),
                log: "Its log is /its/log".to_owned(),
            };
            Self { dir, service }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn set(&self, name: &str, contents: &str) {
            fs::write(self.path(name), contents).expect("file written");
        }

        fn run_daemon(&self) {
            let listener = UnixListener::bind(self.path("sock")).expect("socket created");
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = BufReader::new(stream.expect("a client connects"));
                    stream.read_line(&mut String::new()).expect("a request arrives");
                    writeln!(stream.get_mut(), r#"{{"version":"1"}}"#)
                        .expect("answer sent");
                }
            });
        }

        fn install(&self, plist: &str) -> Result<bool, String> {
            self.service.install(plist, &self.path("sock"), &self.path("lock"))
        }

        fn start_installed(&self) -> Result<bool, String> {
            self.service.start_installed(&self.path("sock"))
        }

        fn bootstrap_call(&self) -> String {
            format!("bootstrap gui/7 {}", self.service.plist.display())
        }

        fn calls(&self) -> Vec<String> {
            let calls = fs::read_to_string(self.path("calls")).unwrap_or_default();
            let _ = fs::remove_file(self.path("calls"));
            calls.lines().map(str::to_owned).collect()
        }

        fn plist(&self) -> Option<String> {
            fs::read_to_string(&self.service.plist).ok()
        }
    }

    fn plist_with(rest: &str) -> String {
        format!("{HEADER}. {rest} -->\n")
    }

    #[test]
    fn a_service_is_installed_once_and_removed_once() {
        let launchd = Launchd::new();
        launchd.run_daemon();
        let plist = plist_with("1");
        assert_eq!(launchd.install(&plist), Ok(true));
        assert_eq!(launchd.plist().as_ref(), Some(&plist));
        assert_eq!(launchd.calls(), [launchd.bootstrap_call()]);

        let _lock =
            DaemonLock::acquire(&launchd.path("lock")).expect("it's the service's");
        assert_eq!(launchd.install(&plist), Ok(false));
        assert_eq!(launchd.install(&plist_with("2")), Err(OTHER_SETTINGS.to_owned()));
        assert_eq!(launchd.plist().as_ref(), Some(&plist));
        launchd.calls();

        assert_eq!(launchd.service.uninstall(), Ok(true));
        assert_eq!(launchd.plist(), None);
        assert_eq!(launchd.calls(), [format!("bootout {TARGET}")]);
        assert_eq!(launchd.service.uninstall(), Ok(false));
        assert_eq!(launchd.calls(), [""; 0]);
    }

    #[test]
    fn a_launch_agent_of_somebody_else_stays_as_it_is() {
        let launchd = Launchd::new();
        fs::create_dir(launchd.path("agents")).expect("directory created");
        fs::write(&launchd.service.plist, "<plist/>").expect("file written");
        for used in [
            launchd.install(&plist_with("")),
            launchd.service.uninstall(),
            launchd.start_installed(),
        ] {
            let error = used.expect_err("the file isn't ours");
            assert!(error.contains("wasn't installed by watchgoose"), "{error}");
        }
        assert_eq!(launchd.plist().as_deref(), Some("<plist/>"));

        fs::remove_file(&launchd.service.plist).expect("file removed");
        launchd.set("file", "/etc/passwd");
        launchd.set("state", "running");
        let error = launchd.install(&plist_with("")).expect_err("it has another file");
        assert!(error.contains("launchd uses /etc/passwd for"), "{error}");
        assert_eq!((launchd.plist(), launchd.calls()), (None, Vec::new()));
    }

    #[test]
    fn a_daemon_that_isnt_the_service_is_in_the_way() {
        let launchd = Launchd::new();
        let _lock =
            DaemonLock::acquire(&launchd.path("lock")).expect("nobody has the lock");
        let error = launchd.install(&plist_with("")).expect_err("a daemon is running");
        assert!(error.contains("Stop it with `watchgoose stop`"), "{error}");
        assert_eq!((launchd.plist(), launchd.calls()), (None, Vec::new()));
    }

    #[test]
    fn a_stopped_service_is_started() {
        let launchd = Launchd::new();
        launchd.run_daemon();
        assert_eq!(launchd.start_installed(), Ok(false));
        assert_eq!(launchd.install(&plist_with("")), Ok(true));
        launchd.calls();
        for state in ["not running", "spawn scheduled"] {
            launchd.set("state", state);
            assert_eq!(launchd.start_installed(), Ok(true));
            assert_eq!(launchd.calls(), [format!("kickstart {TARGET}")]);
        }
        fs::remove_file(launchd.path("state")).expect("file removed");
        assert_eq!(launchd.start_installed(), Ok(true), "it wasn't loaded");
        assert_eq!(launchd.calls(), [launchd.bootstrap_call()]);
    }

    #[test]
    fn only_a_service_that_waits_for_its_restart_is_unloaded_by_a_stop() {
        let launchd = Launchd::new();
        launchd.run_daemon();
        let stop = || launchd.service.stop_installed();
        assert_eq!(stop(), Ok(false), "there is no service");
        assert_eq!(launchd.install(&plist_with("")), Ok(true));
        launchd.calls();
        for state in ["running", "not running"] {
            launchd.set("state", state);
            assert_eq!(stop(), Ok(false));
        }
        assert_eq!(launchd.calls(), [""; 0]);

        launchd.set("state", "spawn scheduled");
        assert_eq!(stop(), Ok(true));
        assert_eq!(launchd.calls(), [format!("bootout {TARGET}")]);
        assert_eq!(launchd.plist(), Some(plist_with("")));
        assert_eq!(stop(), Ok(false), "it has stopped");
        assert_eq!(launchd.start_installed(), Ok(true));
        assert_eq!(launchd.calls(), [launchd.bootstrap_call()]);

        launchd.set("state", "spawn scheduled");
        launchd.set("fail-bootout", "");
        let error = stop().expect_err("launchd can't stop it");
        assert!(error.contains("bootout went wrong"), "{error}");
        launchd.calls();
        launchd.set("file", "/etc/passwd");
        assert_eq!(stop(), Ok(false), "launchd has another service");
        fs::write(&launchd.service.plist, "<plist/>").expect("file written");
        assert_eq!(stop(), Ok(false), "the file isn't ours");
        assert_eq!(launchd.calls(), [""; 0]);
    }

    #[test]
    fn without_a_graphical_session_a_service_can_only_be_removed() {
        let launchd = Launchd::new();
        launchd.set("no-session", "");
        assert_eq!(launchd.install(&plist_with("")), Err(NO_SESSION.to_owned()));
        assert_eq!(launchd.plist(), None);
        create_file(&launchd.service.plist, &plist_with("")).expect("file created");
        assert_eq!(launchd.start_installed(), Err(NO_SESSION.to_owned()));
        assert_eq!(launchd.service.uninstall(), Ok(true));
        assert_eq!((launchd.plist(), launchd.calls()), (None, Vec::new()));
    }

    #[test]
    fn a_failed_installation_is_undone() {
        let launchd = Launchd::new();
        launchd.set("fail-bootstrap", "");
        let failed = format!(
            "`launchctl {}` failed: bootstrap went wrong\n\nIf watchgoose is \
             switched off in System Settings, under General, Login Items & Extensions, switch it \
             on there, and try again\n\nThe service isn't installed",
            launchd.bootstrap_call()
        );
        assert_eq!(launchd.install(&plist_with("")), Err(failed));
        launchd.set("disabled", "\t\t\"dev.watchgoose.daemon\" => disabled\n");
        let error = launchd.install(&plist_with("")).expect_err("it is disabled");
        assert!(error.contains(&format!("run `launchctl enable {TARGET}`")), "{error}");
        assert_eq!(launchd.plist(), None);

        fs::remove_file(launchd.path("fail-bootstrap")).expect("file removed");
        launchd.set("crash", "");
        let error = launchd.install(&plist_with("")).expect_err("the daemon has ended");
        assert!(error.contains("daemon has ended. Its log is /its/log"), "{error}");
        assert_eq!(launchd.plist(), None);

        launchd.set("fail-bootout", "");
        let error = launchd.install(&plist_with("")).expect_err("the daemon has ended");
        assert!(error.contains("bootout went wrong"), "{error}");
        assert!(error.ends_with("run `watchgoose uninstall`"), "{error}");
        assert_eq!(launchd.plist(), Some(plist_with("")));
    }

    #[test]
    fn a_service_whose_file_was_deleted_is_replaced_or_removed() {
        let launchd = Launchd::new();
        launchd.run_daemon();
        let bootout = format!("bootout {TARGET}");
        launchd.set("file", launchd.service.plist.to_str().expect("it is UTF-8"));
        for state in ["running", "not running"] {
            launchd.set("state", state);
            assert_eq!(launchd.install(&plist_with("new")), Ok(true));
            assert_eq!(launchd.calls(), [bootout.clone(), launchd.bootstrap_call()]);
            fs::remove_file(&launchd.service.plist).expect("file removed");
        }
        launchd.set("slow", "");
        assert_eq!(launchd.service.uninstall(), Ok(true));
        assert_eq!(launchd.calls(), [bootout]);
        assert_eq!(launchd.service.uninstall(), Ok(false));
    }

    #[test]
    fn a_service_that_launchd_took_for_running_is_started_again() {
        let launchd = Launchd::new();
        create_file(&launchd.service.plist, &plist_with("")).expect("file created");
        launchd.set("file", launchd.service.plist.to_str().expect("it is UTF-8"));
        launchd.set("state", "not running");
        launchd.set("late", "");
        launchd.set("crash", "");
        let error = launchd.start_installed().expect_err("the daemon has ended");
        assert!(error.contains("its daemon has ended"), "{error}");
        let kickstart = format!("kickstart {TARGET}");
        assert_eq!(launchd.calls(), [kickstart.clone(), kickstart]);
    }

    // --- The file ---

    #[test]
    fn the_file_has_the_settings_of_this_shell() {
        let settings = Settings {
            program: "/my & bin/watchgoose".into(),
            config_file: "/home/<me>/watchgoose.toml".into(),
            environment: vec![("PATH", "/bin:/a \"b\" 5%".into())],
        };
        let rendered = render(&settings, Path::new("/state/log"));
        let rendered = rendered.expect("a plist can represent these paths");
        let expected = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- Installed by `watchgoose install`. `watchgoose uninstall` deletes this file. -->
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>dev.watchgoose.daemon</string>
    <key>ProgramArguments</key>
    <array>
        <string>/my &amp; bin/watchgoose</string>
        <string>start</string>
        <string>--foreground</string>
        <string>--logfile=-</string>
        <string>--config-file=/home/&lt;me&gt;/watchgoose.toml</string>
    </array>
    <key>EnvironmentVariables</key>
    <dict>
        <key>PATH</key>
        <string>/bin:/a "b" 5%</string>
    </dict>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>ExitTimeOut</key>
    <integer>45</integer>
    <key>StandardErrorPath</key>
    <string>/state/log</string>
</dict>
</plist>
"#;
        assert_eq!(rendered, expected);
        for value in [OsStr::new("/a\nb"), OsStr::from_bytes(b"/a\xff")] {
            let environment = vec![("PATH", value.to_owned())];
            let settings =
                Settings { program: "/a".into(), config_file: "/b".into(), environment };
            let error = render(&settings, Path::new("/log"));
            let error = error.expect_err("a plist can't represent this");
            assert!(error.contains("can't contain"), "{error}");
        }
    }
}
