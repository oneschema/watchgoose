// SPDX-License-Identifier: MPL-2.0

use super::{
    common::{
        NO_HOME, OTHER_SETTINGS, Settings, check_location, check_no_daemon, create_file,
        failed_installation, run, wait_for_answer,
    },
    unit::{MARKER, render},
};
use crate::{
    cli::{
        daemon::DaemonOptions,
        launch::{Location, SPAWN_TIMEOUT},
    },
    conversions,
    display::answers::{PartStatus, ServicePart},
    system::{canonicalize, config_home, lock_path},
};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const UNIT_NAME: &str = "watchgoose.service";
const NO_SESSION: &str = ". XDG_RUNTIME_DIR isn't set. Log in as this user directly, instead of \
                          with `su` or `sudo`, and try again";
const LOG: &str = "To see its log, run `journalctl --user --unit=watchgoose.service`";

pub fn install(location: &Location) -> Result<ServicePart, String> {
    check_location(location)?;
    let service = Service::of_user()?;
    let Settings { program, config_file, environment } = Settings::of_shell(location)?;
    let unit = render(&program, &config_file, &environment)?;
    let paths = location.paths(&DaemonOptions::default())?;
    let is_new = service.install(&unit, &paths.socket, &lock_path(&paths))?;
    Ok(ServicePart {
        status: PartStatus::of_install(is_new),
        file: Some(conversions::path(&service.unit)),
        kind: "systemd user service",
        notes: vec![format!("{LOG}.")],
    })
}

pub fn uninstall(location: &Location) -> Result<ServicePart, String> {
    check_location(location)?;
    Ok(ServicePart::new(PartStatus::of_uninstall(Service::of_user()?.uninstall()?)))
}

// <llm-prose>
/// Returns `false` if there is no service, so the caller can start a daemon itself. In a
/// container, a unit in a shared home directory belongs to the host, whose daemon sees
/// other files.
// </llm-prose>
pub fn start_installed(location: &Location) -> Result<bool, String> {
    if check_location(location).is_err() {
        return Ok(false);
    }
    let paths = location.paths(&DaemonOptions::default())?;
    Service::of_user()?.start_installed(&paths.socket)
}

// <llm-prose>
/// Stops the service through systemd, because a daemon that keeps failing isn't running
/// between attempts, and only systemd can cancel the next one.
// </llm-prose>
pub fn stop_installed(location: &Location) -> Result<bool, String> {
    if check_location(location).is_err() {
        return Ok(false);
    }
    Service::of_user()?.stop_installed()
}

struct Service {
    unit: PathBuf,
    systemctl: PathBuf,
}

impl Service {
    fn of_user() -> Result<Self, String> {
        let unit = config_home().ok_or(NO_HOME)?.join("systemd/user").join(UNIT_NAME);
        Ok(Self { unit, systemctl: "systemctl".into() })
    }

    fn install(&self, unit: &str, socket: &Path, lock: &Path) -> Result<bool, String> {
        let state = self.property("ActiveState")?;
        self.is_loaded_unless_foreign()?;
        let existing = self.contents_unless_foreign()?;
        if existing.as_ref().is_some_and(|existing| existing != unit.as_bytes()) {
            return Err(OTHER_SETTINGS.to_owned());
        }
        if state != "active" {
            check_no_daemon(lock)?;
        }
        let is_new = existing.is_none();
        if is_new {
            create_file(&self.unit, unit).map_err(|error| {
                format!("can't create the unit {}: {error}", self.unit.display())
            })?;
        }
        match self.enable_and_start(socket) {
            Ok(()) => Ok(is_new),
            Err(error) if !is_new => Err(error),
            Err(error) => Err(failed_installation(&error, self.remove())),
        }
    }

    fn uninstall(&self) -> Result<bool, String> {
        let is_loaded = self.is_loaded_unless_foreign()?;
        if self.contents_unless_foreign()?.is_some() {
            return self.remove().map(|()| true);
        }
        if is_loaded {
            return Err(format!(
                "{} is gone, but systemd still has the service. To remove it, run `systemctl --user \
                 disable --now {UNIT_NAME}`, and then `systemctl --user daemon-reload`",
                self.unit.display()
            ));
        }
        Ok(false)
    }

    // <llm-prose>
    /// Asks systemd for the unit if this shell's configuration directory doesn't have it,
    /// because the service can be installed from a shell with another `XDG_CONFIG_HOME`.
    // </llm-prose>
    fn find_installed(mut self) -> Result<Option<Self>, String> {
        if self.contents_unless_foreign()?.is_none() {
            self.unit = self.property("FragmentPath").unwrap_or_default().into();
            if self.contents_unless_foreign()?.is_none() {
                return Ok(None);
            }
        }
        Ok(Some(self))
    }

    fn start_installed(self, socket: &Path) -> Result<bool, String> {
        let Some(service) = self.find_installed()? else { return Ok(false) };
        service.start(&["start", UNIT_NAME], socket)?;
        Ok(true)
    }

    // <llm-prose>
    /// Returns `false` for a unit that isn't ours, because `watchgoose stop` can still
    /// ask its daemon to stop.
    // </llm-prose>
    fn stop_installed(self) -> Result<bool, String> {
        let Ok(Some(service)) = self.find_installed() else { return Ok(false) };
        let state = service.property("ActiveState")?;
        let is_ours = service.is_loaded_unless_foreign().unwrap_or(false);
        if !is_ours || ["inactive", "failed"].contains(&&*state) {
            return Ok(false);
        }
        service.systemctl(&["stop", UNIT_NAME])?;
        Ok(true)
    }

    fn contents_unless_foreign(&self) -> Result<Option<Vec<u8>>, String> {
        let unit = self.unit.display();
        match fs::read(&self.unit) {
            Ok(contents) if contents.starts_with(MARKER.as_bytes()) => Ok(Some(contents)),
            Ok(_) => Err(format!(
                "{unit} wasn't installed by watchgoose, so watchgoose doesn't use or \
                 change it. To start it, run `systemctl --user start {UNIT_NAME}`. To \
                 replace it, disable it with `systemctl --user disable --now \
                 {UNIT_NAME}`, delete it, and try again"
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("can't read the unit {unit}: {error}")),
        }
    }

    fn enable_and_start(&self, socket: &Path) -> Result<(), String> {
        self.systemctl(&["daemon-reload"])?;
        self.start(&["enable", "--now", UNIT_NAME], socket)
    }

    fn start(&self, systemctl: &[&str], socket: &Path) -> Result<(), String> {
        if !self.is_loaded_unless_foreign()? {
            return Err(format!(
                "systemd doesn't load the unit {}. Its user manager needs the same \
                 XDG_CONFIG_HOME as this shell. To use watchgoose without a service, run \
                 `watchgoose uninstall`, and then `watchgoose start`",
                self.unit.display()
            ));
        }
        self.systemctl(systemctl)?;
        self.wait_for_answer(socket, SPAWN_TIMEOUT)
    }

    fn wait_for_answer(&self, socket: &Path, timeout: Duration) -> Result<(), String> {
        let is_running = || Ok(self.property("ActiveState")? == "active");
        wait_for_answer(socket, timeout, LOG, is_running)
    }

    fn remove(&self) -> Result<(), String> {
        if self.is_loaded_unless_foreign()? {
            self.systemctl(&["disable", "--now", UNIT_NAME])?;
        }
        fs::remove_file(&self.unit)
            .map_err(|error| format!("can't delete {}: {error}", self.unit.display()))?;
        self.systemctl(&["daemon-reload"]).map(drop).map_err(|error| {
            format!(
                "{} was deleted, but systemd may still know the service: {error}\n\nTo finish, run \
                 `systemctl --user daemon-reload`",
                self.unit.display()
            )
        })
    }

    fn is_loaded_unless_foreign(&self) -> Result<bool, String> {
        let loaded = self.property("FragmentPath")?;
        let ours = canonicalize(&self.unit).ok();
        if !loaded.is_empty() && canonicalize(Path::new(&loaded)).ok() != ours {
            return Err(format!(
                "systemd uses {loaded} for {UNIT_NAME}, not {}. If you installed it with \
                 watchgoose, run this again from the shell that you installed it from. \
                 Otherwise, disable it with `systemctl --user disable --now \
                 {UNIT_NAME}`, and remove it with whatever installed it",
                self.unit.display()
            ));
        }
        Ok(!loaded.is_empty())
    }

    fn property(&self, name: &str) -> Result<String, String> {
        let shown =
            self.systemctl(&["show", "--value", "--property", name, UNIT_NAME])?;
        Ok(shown.trim_end_matches('\n').to_owned())
    }

    fn systemctl(&self, args: &[&str]) -> Result<String, String> {
        let mut command = Command::new(&self.systemctl);
        let why = match run(command.arg("--user").args(args)) {
            Ok(output) if output.status.success() => {
                return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
            }
            Ok(output) if output.stderr.is_empty() => output.status.to_string(),
            Ok(output) => String::from_utf8_lossy(&output.stderr).into_owned(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err("can't find `systemctl`. If this system has it, add it to PATH, and try again"
                    .to_owned());
            }
            Err(error) => error.to_string(),
        };
        let hint = env::var_os("XDG_RUNTIME_DIR").map_or(NO_SESSION, |_| "");
        let why = why.trim_end();
        Err(format!("`systemctl --user {}` failed: {why}{hint}", args.join(" ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::DaemonLock;
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::{fs::PermissionsExt, net::UnixListener},
        thread,
    };
    use tempfile::TempDir;
    use watchgoose_types::units::ProcessId;

    const SYSTEMCTL: &str = r#"#!/bin/sh
cd "${0%/*}" || exit 9
[ "$1" = --user ] || exit 9
[ "$2" = show ] || echo "$*" >> calls
if [ -e "fail-$2" ]; then echo "$2 went wrong" >&2; exit 1; fi
case "$2" in
    show)
        if [ "$5" = ActiveState ]; then
            if [ -e active ]; then echo active
            elif [ -e activating ]; then echo activating
            else echo inactive; fi
        elif [ -e fragment ]; then cat fragment
        elif [ -e config/watchgoose.service ]; then echo "$PWD/config/watchgoose.service"; fi ;;
    start | enable) [ -e crash ] || touch active ;;
    disable | stop) rm -f active activating ;;
esac
"#;

    const VERSION: &str = r#"{"version":"1"}"#;

    struct Systemd {
        dir: TempDir,
        service: Service,
    }

    impl Systemd {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("directory created");
            let systemctl = dir.path().join("systemctl");
            fs::write(&systemctl, SYSTEMCTL).expect("file written");
            fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o700))
                .expect("mode set");
            let unit = dir.path().join("config").join(UNIT_NAME);
            let service = Service { unit, systemctl };
            Self { dir, service }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn set(&self, name: &str) {
            fs::write(self.path(name), "").expect("file written");
        }

        fn unset(&self, name: &str) {
            fs::remove_file(self.path(name)).expect("file removed");
        }

        fn run_daemon(&self, answer: &'static str) {
            let listener = UnixListener::bind(self.path("sock")).expect("socket created");
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = BufReader::new(stream.expect("a client connects"));
                    stream.read_line(&mut String::new()).expect("a request arrives");
                    writeln!(stream.get_mut(), "{answer}").expect("answer sent");
                }
            });
        }

        fn install(&self, unit: &str) -> Result<bool, String> {
            self.service.install(unit, &self.path("sock"), &self.path("lock"))
        }

        fn service(&self) -> Service {
            let Service { unit, systemctl } = &self.service;
            Service { unit: unit.clone(), systemctl: systemctl.clone() }
        }

        fn start_installed(&self) -> Result<bool, String> {
            self.service().start_installed(&self.path("sock"))
        }

        fn calls(&self) -> Vec<String> {
            let calls = fs::read_to_string(self.path("calls")).unwrap_or_default();
            let _ = fs::remove_file(self.path("calls"));
            let calls =
                calls.lines().map(|call| call.strip_prefix("--user ").unwrap_or(call));
            calls.map(str::to_owned).collect()
        }

        fn unit(&self) -> Option<String> {
            fs::read_to_string(&self.service.unit).ok()
        }
    }

    const RELOAD: &str = "daemon-reload";
    const ENABLE: &str = "enable --now watchgoose.service";
    const START: &str = "start watchgoose.service";
    const STOP: &str = "stop watchgoose.service";
    const DISABLE: &str = "disable --now watchgoose.service";

    fn rendered(rest: &str) -> String {
        format!("{MARKER}. {rest}\n")
    }

    #[test]
    fn a_service_is_installed_once_and_removed_once() {
        let systemd = Systemd::new();
        systemd.run_daemon(VERSION);
        let unit = rendered("1");
        assert_eq!(systemd.install(&unit), Ok(true));
        assert_eq!(systemd.unit().as_ref(), Some(&unit));
        assert_eq!(systemd.calls(), [RELOAD, ENABLE]);

        let _lock =
            DaemonLock::acquire(&systemd.path("lock")).expect("it's the service's");
        assert_eq!(systemd.install(&unit), Ok(false));
        assert_eq!(systemd.calls(), [RELOAD, ENABLE]);

        let error = systemd.install(&rendered("2")).expect_err("it's installed already");
        assert!(error.contains("run `watchgoose uninstall`"), "{error}");
        assert_eq!(systemd.unit().as_ref(), Some(&unit));

        assert_eq!(systemd.service.uninstall(), Ok(true));
        assert_eq!(systemd.unit(), None);
        assert_eq!(systemd.calls(), [DISABLE, RELOAD]);
        assert_eq!(systemd.service.uninstall(), Ok(false));
        assert_eq!(systemd.calls(), [""; 0]);
    }

    #[test]
    fn a_unit_of_somebody_else_stays_as_it_is() {
        let systemd = Systemd::new();
        fs::create_dir(systemd.path("config")).expect("directory created");
        fs::write(&systemd.service.unit, "[Unit]\n").expect("file written");
        for used in [
            systemd.install(&rendered("")),
            systemd.service.uninstall(),
            systemd.start_installed(),
        ] {
            let error = used.expect_err("the unit isn't ours");
            assert!(error.contains("wasn't installed by watchgoose"), "{error}");
        }
        assert_eq!(systemd.unit().as_deref(), Some("[Unit]\n"));

        fs::remove_file(&systemd.service.unit).expect("file removed");
        fs::write(systemd.path("fragment"), "/etc/passwd").expect("file written");
        let error = systemd.install(&rendered("")).expect_err("there is another unit");
        assert!(
            error.contains("systemd uses /etc/passwd for watchgoose.service"),
            "{error}"
        );
        assert_eq!(systemd.unit(), None);
        assert_eq!(systemd.calls(), [""; 0]);
    }

    #[test]
    fn a_daemon_that_isnt_the_service_is_in_the_way() {
        let systemd = Systemd::new();
        let _lock =
            DaemonLock::acquire(&systemd.path("lock")).expect("nobody has the lock");
        let error = systemd.install(&rendered("")).expect_err("a daemon is running");
        let owner = format!("is running (process {}). Stop it", ProcessId::current());
        assert!(error.contains(&owner), "{error}");
        assert_eq!((systemd.unit(), systemd.calls()), (None, Vec::new()));
    }

    #[test]
    fn only_an_installed_service_that_systemd_uses_is_started() {
        let systemd = Systemd::new();
        systemd.run_daemon(VERSION);
        assert_eq!(systemd.start_installed(), Ok(false));
        assert_eq!(systemd.install(&rendered("")), Ok(true));
        systemd.calls();
        assert_eq!(systemd.start_installed(), Ok(true));
        assert_eq!(systemd.calls(), [START]);

        fs::write(systemd.path("fragment"), "/etc/passwd").expect("file written");
        let error = systemd.start_installed().expect_err("systemd uses another unit");
        assert!(error.contains("systemd uses /etc/passwd"), "{error}");
        systemd.set("fragment");
        let error = systemd.start_installed().expect_err("systemd uses no unit");
        assert!(error.contains("the same XDG_CONFIG_HOME"), "{error}");
        assert_eq!(systemd.calls(), [""; 0]);
    }

    #[test]
    fn a_service_that_runs_or_waits_for_its_restart_is_stopped() {
        let systemd = Systemd::new();
        systemd.run_daemon(VERSION);
        let stop = || systemd.service().stop_installed();
        assert_eq!(stop(), Ok(false), "there is no service");
        assert_eq!(systemd.install(&rendered("")), Ok(true));
        systemd.calls();
        assert_eq!(stop(), Ok(true));
        assert_eq!(systemd.calls(), [STOP]);
        assert_eq!(stop(), Ok(false), "it has stopped");
        assert_eq!(systemd.calls(), [""; 0]);
        systemd.set("activating");
        assert_eq!(stop(), Ok(true));
        assert_eq!(systemd.calls(), [STOP]);

        systemd.set("active");
        systemd.set("fail-stop");
        let error = stop().expect_err("systemd can't stop it");
        assert!(error.contains("stop went wrong"), "{error}");
        assert_eq!(systemd.calls(), [STOP]);
        systemd.set("fail-show");
        let error = stop().expect_err("there is no user manager");
        assert!(error.contains("show went wrong"), "{error}");
    }

    #[test]
    fn a_service_of_somebody_else_isnt_stopped_through_systemd() {
        let systemd = Systemd::new();
        systemd.set("active");
        fs::create_dir(systemd.path("config")).expect("directory created");
        fs::write(&systemd.service.unit, "[Unit]\n").expect("file written");
        assert_eq!(systemd.service().stop_installed(), Ok(false));
        fs::write(&systemd.service.unit, rendered("")).expect("file written");
        fs::write(systemd.path("fragment"), "/etc/passwd").expect("file written");
        assert_eq!(systemd.service().stop_installed(), Ok(false));
        assert_eq!(systemd.calls(), [""; 0]);
    }

    #[test]
    fn a_service_from_a_shell_with_another_config_directory_is_started() {
        let systemd = Systemd::new();
        systemd.run_daemon(VERSION);
        let other = systemd.path("other");
        fs::write(systemd.path("fragment"), other.to_str().expect("it is UTF-8"))
            .expect("file written");
        assert_eq!(systemd.start_installed(), Ok(false), "that unit is gone");
        fs::write(&other, "[Unit]\n").expect("file written");
        let error = systemd.start_installed().expect_err("the unit isn't ours");
        assert!(error.contains("wasn't installed by watchgoose"), "{error}");
        assert_eq!(systemd.calls(), [""; 0]);
        fs::write(&other, rendered("")).expect("file written");
        assert_eq!(systemd.start_installed(), Ok(true));
        assert_eq!(systemd.calls(), [START]);
        systemd.set("fail-show");
        assert_eq!(systemd.start_installed(), Ok(false), "there is no user manager");
    }

    #[test]
    fn a_service_without_its_unit_is_no_success() {
        let systemd = Systemd::new();
        let unit = systemd.service.unit.to_str().expect("it is UTF-8");
        fs::write(systemd.path("fragment"), unit).expect("file written");
        let error = systemd.service.uninstall().expect_err("systemd has the service");
        assert!(
            error.contains("`systemctl --user disable --now watchgoose.service`"),
            "{error}"
        );
        assert!(error.contains("`systemctl --user daemon-reload`"), "{error}");
        assert_eq!(systemd.calls(), [""; 0]);
    }

    #[test]
    fn a_failed_reload_after_the_removal_says_what_is_left_to_do() {
        let systemd = Systemd::new();
        systemd.run_daemon(VERSION);
        assert_eq!(systemd.install(&rendered("")), Ok(true));
        systemd.set("fail-daemon-reload");
        let error = systemd.service.uninstall().expect_err("systemd can't reload");
        assert!(error.contains("watchgoose.service was deleted"), "{error}");
        assert!(error.ends_with("run `systemctl --user daemon-reload`"), "{error}");
        assert_eq!(systemd.unit(), None);
    }

    #[test]
    fn a_failed_installation_is_undone() {
        let systemd = Systemd::new();
        systemd.set("fail-enable");
        let error = systemd.install(&rendered("")).expect_err("it can't start");
        let failed = "`systemctl --user enable --now watchgoose.service` failed: enable went wrong";
        assert!(error.starts_with(failed), "{error}");
        assert!(error.ends_with("\n\nThe service isn't installed"), "{error}");
        assert_eq!(systemd.unit(), None);
        assert_eq!(systemd.calls(), [RELOAD, ENABLE, DISABLE, RELOAD]);

        systemd.set("fail-disable");
        let error = systemd.install(&rendered("")).expect_err("it can't start");
        assert!(error.contains("enable went wrong"), "{error}");
        assert!(error.contains("disable went wrong"), "{error}");
        assert!(error.ends_with("run `watchgoose uninstall`"), "{error}");
        systemd.unset("fail-disable");
        assert_eq!(systemd.service.uninstall(), Ok(true));
        assert_eq!(systemd.unit(), None);
    }

    #[test]
    fn a_daemon_that_ends_at_once_is_an_error() {
        let systemd = Systemd::new();
        systemd.set("crash");
        let error = systemd.install(&rendered("")).expect_err("the daemon has ended");
        assert!(error.contains("its daemon has ended"), "{error}");
        assert!(
            error.contains("`journalctl --user --unit=watchgoose.service`"),
            "{error}"
        );
        assert_eq!(systemd.unit(), None);
    }

    #[test]
    fn a_daemon_that_doesnt_answer_is_an_error() {
        let systemd = Systemd::new();
        systemd.set("active");
        let wait = || {
            let error =
                systemd.service.wait_for_answer(&systemd.path("sock"), Duration::ZERO);
            error.expect_err("the daemon isn't ready")
        };
        assert!(wait().contains("didn't respond within 0 seconds"), "{}", wait());
        systemd.run_daemon(r#"{"error":"not yet"}"#);
        assert!(wait().contains("0 seconds: not yet"), "{}", wait());
    }

    #[test]
    fn a_unit_that_systemd_doesnt_load_is_removed() {
        let systemd = Systemd::new();
        systemd.set("fragment");
        let error = systemd.install(&rendered("")).expect_err("it isn't loaded");
        assert!(error.contains("the same XDG_CONFIG_HOME"), "{error}");
        assert!(error.ends_with("The service isn't installed"), "{error}");
        assert_eq!(systemd.unit(), None);
        assert_eq!(systemd.calls(), [RELOAD, RELOAD]);
    }

    #[test]
    fn without_systemd_other_ways_are_suggested() {
        let service = Service {
            unit: "/no/such/directory/watchgoose.service".into(),
            systemctl: "/no/such/program".into(),
        };
        let nowhere = Path::new("/no/such/directory/file");
        let error =
            service.install("", nowhere, nowhere).expect_err("there is no systemd");
        assert!(error.contains("can't find `systemctl`"), "{error}");
        assert_eq!(service.start_installed(nowhere), Ok(false));

        let mut systemd = Systemd::new();
        fs::create_dir(systemd.path("config")).expect("directory created");
        fs::write(&systemd.service.unit, rendered("")).expect("file written");
        systemd.service.systemctl = "/no/such/program".into();
        let error = systemd.start_installed().expect_err("the service can't be started");
        assert!(error.contains("can't find `systemctl`"), "{error}");
        assert!(!error.contains("watchgoose start"), "{error}");
    }
}
