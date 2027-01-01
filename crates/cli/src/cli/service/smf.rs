// SPDX-License-Identifier: MPL-2.0

use super::common::{
    NO_HOME, OTHER_SETTINGS, Settings, check_location, check_no_daemon,
    failed_installation, run, text, wait_for_answer,
};
use crate::{
    cli::{
        daemon::DaemonOptions,
        launch::{Location, SPAWN_TIMEOUT},
    },
    conversions,
    display::answers::{PartStatus, ServicePart},
    system::{lock_path, state_home},
};
use nix::unistd::Uid;
use std::{
    collections::BTreeMap,
    env,
    io::{self, Write},
    path::Path,
    process::Command,
};
use tempfile::NamedTempFile;

const PFEXEC: &str = "/usr/bin/pfexec";
const SVCADM: &str = "/usr/sbin/svcadm";
const SVCCFG: &str = "/usr/sbin/svccfg";
const SVCPROP: &str = "/usr/bin/svcprop";
const SERVICE: &str = "site/watchy/daemon";
// <llm-prose>
/// `svccfg import` cuts off longer values without an error.
// </llm-prose>
const MAX_VALUE_LEN: usize = 4095;

pub fn install(location: &Location) -> Result<ServicePart, String> {
    check_location(location)?;
    let method = Method::new(Settings::of_shell(location)?)?;
    let paths = location.paths(&DaemonOptions::default())?;
    let instance = Instance::of_user();
    let is_new = instance.install(&method, &paths.socket, &lock_path(&paths))?;
    Ok(ServicePart {
        status: PartStatus::of_install(is_new),
        file: Some(conversions::path(Path::new(&instance.fmri()))),
        kind: "SMF service",
        notes: vec![
            "It also starts when the system boots.".to_owned(),
            format!("{}.", instance.log()),
        ],
    })
}

pub fn uninstall(location: &Location) -> Result<ServicePart, String> {
    check_location(location)?;
    Ok(ServicePart::new(PartStatus::of_uninstall(Instance::of_user().uninstall()?)))
}

pub fn start_installed(location: &Location) -> Result<bool, String> {
    if properties_for(location)?.is_none() {
        return Ok(false);
    }
    let paths = location.paths(&DaemonOptions::default())?;
    Instance::of_user().start(&paths.socket)?;
    Ok(true)
}

// <llm-prose>
/// Stops the service through SMF, which starts a daemon again even after a clean exit.
// </llm-prose>
pub fn stop_installed(location: &Location) -> Result<bool, String> {
    let properties = properties_for(location)?;
    properties.map_or(Ok(false), |properties| Instance::of_user().stop(&properties))
}

// <llm-prose>
/// Returns `None` if the service's daemon has another socket than this command.
// </llm-prose>
fn properties_for(location: &Location) -> Result<Option<Properties>, String> {
    if check_location(location).is_err() {
        return Ok(None);
    }
    let state_home = state_home().ok_or(NO_HOME)?;
    let properties = Instance::of_user().properties()?;
    Ok(properties.filter(|properties| properties.has_state_home(&state_home)))
}

struct Instance {
    user: Uid,
}

impl Instance {
    fn of_user() -> Self {
        Self { user: Uid::effective() }
    }

    fn fmri(&self) -> String {
        format!("svc:/{SERVICE}:uid{}", self.user)
    }

    fn log(&self) -> String {
        // <llm-prose>
        // `svcs -L` would also print this path, but only while the instance exists.
        // </llm-prose>
        let user = self.user;
        format!(
            "To see its log, run `tail /var/svc/log/site-watchy-daemon:uid{user}.log`"
        )
    }

    fn install(
        &self,
        method: &Method,
        socket: &Path,
        lock: &Path,
    ) -> Result<bool, String> {
        let existing = self.properties()?;
        if existing.as_ref().is_some_and(|existing| !method.is_in(existing)) {
            return Err(OTHER_SETTINGS.to_owned());
        }
        if existing.as_ref().is_none_or(|existing| existing.state() != "online") {
            check_no_daemon(lock)?;
        }
        if existing.is_some() {
            return self.start(socket).map(|()| false);
        }
        let started = self.import(method).and_then(|()| self.start(socket));
        started
            .map(|()| true)
            .map_err(|error| failed_installation(&error, self.uninstall().map(drop)))
    }

    fn uninstall(&self) -> Result<bool, String> {
        let Some(properties) = self.properties()? else { return Ok(false) };
        self.stop(&properties)?;
        // <llm-prose>
        // This leaves the empty service behind, because deleting that would also delete the
        // instances of other users.
        // </llm-prose>
        pfexec(&[SVCCFG, "delete", &self.fmri()])?;
        Ok(true)
    }

    fn import(&self, method: &Method) -> Result<(), String> {
        let write = || -> io::Result<NamedTempFile> {
            let mut file = NamedTempFile::with_suffix(".xml")?;
            file.write_all(method.manifest(self.user).as_bytes())?;
            Ok(file)
        };
        let file = write().map_err(|error| {
            format!("can't write a manifest for the service: {error}")
        })?;
        let path = file.path().to_str().ok_or("the path in TMPDIR isn't UTF-8")?;
        pfexec(&[SVCCFG, "import", path])
    }

    fn start(&self, socket: &Path) -> Result<(), String> {
        let before = self.installed()?;
        let action = if before.state() == "maintenance" { "clear" } else { "enable" };
        pfexec(&[SVCADM, action, &self.fmri()])?;
        // <llm-prose>
        // SMF starts a daemon again as soon as it ends, so the state can stay `online` while
        // the daemon keeps crashing. After `clear`, it can still be the old `maintenance` for a
        // moment.
        // </llm-prose>
        let is_running = || {
            let now = self.installed()?;
            let process = now.process();
            let changed = "restarter/state_timestamp";
            Ok((now.state() != "maintenance" || now.get(changed) == before.get(changed))
                && (process == before.process()
                    || process
                        .is_none_or(|process| Path::new("/proc").join(process).exists())))
        };
        wait_for_answer(socket, SPAWN_TIMEOUT, &self.log(), is_running)
    }

    // <llm-prose>
    /// The service is only disabled until the next boot (`-t`).
    // </llm-prose>
    fn stop(&self, properties: &Properties) -> Result<bool, String> {
        if properties.state() == "disabled" {
            return Ok(false);
        }
        pfexec(&[SVCADM, "disable", "-s", "-t", &self.fmri()])?;
        Ok(true)
    }

    fn installed(&self) -> Result<Properties, String> {
        self.properties()?.ok_or_else(|| format!("{} is gone", self.fmri()))
    }

    // <llm-prose>
    /// Returns `None` if there is no instance, and fails if it isn't ours.
    // </llm-prose>
    fn properties(&self) -> Result<Option<Properties>, String> {
        let fmri = self.fmri();
        let output = run(Command::new(SVCPROP).arg(&fmri).env("LC_ALL", "C"));
        let output = output.map_err(|error| format!("can't run {SVCPROP}: {error}"))?;
        if !output.status.success() {
            let why = String::from_utf8_lossy(&output.stderr);
            if why.contains("doesn't match any entities") {
                return Ok(None);
            }
            return Err(format!("`svcprop {fmri}` failed: {}", why.trim_end()));
        }
        let properties = Properties::parse(&String::from_utf8_lossy(&output.stdout));
        if properties.get("watchy/installed").is_none() {
            return Err(format!(
                "{fmri} wasn't installed by watchy, so watchy doesn't use or change it. To \
                 replace it, disable it with `pfexec svcadm disable -s {fmri}`, delete it with \
                 `pfexec svccfg delete {fmri}`, and try again"
            ));
        }
        Ok(Some(properties))
    }
}

struct Properties(BTreeMap<String, String>);

impl Properties {
    // <llm-prose>
    /// Parses lines such as `start/environment astring A=1\ 2 B=3`. The values of a property
    /// are separated by newlines here, because ours can contain spaces.
    // </llm-prose>
    fn parse(output: &str) -> Self {
        let parse_line = |line: &str| {
            let mut words = line.splitn(3, ' ');
            let (name, _type, escaped) = (words.next()?, words.next()?, words.next()?);
            let mut value = String::with_capacity(escaped.len());
            let mut chars = escaped.chars();
            while let Some(c) = chars.next() {
                value.push(match c {
                    '\\' => chars.next()?,
                    ' ' => '\n',
                    c => c,
                });
            }
            Some((name.to_owned(), value))
        };
        Self(output.lines().filter_map(parse_line).collect())
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    fn state(&self) -> &str {
        self.get("restarter/state").unwrap_or("uninitialized")
    }

    fn process(&self) -> Option<&str> {
        self.get("restarter/start_pid")
    }

    fn has_state_home(&self, state_home: &Path) -> bool {
        let variable = format!("XDG_STATE_HOME={}", state_home.display());
        let environment = self.get("start/environment").unwrap_or_default();
        environment.lines().any(|line| line == variable)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Method {
    exec: String,
    environment: Vec<String>,
}

impl Method {
    fn new(settings: Settings) -> Result<Self, String> {
        let Settings { program, config_file, mut environment } = settings;
        environment.push(("HOME", env::home_dir().ok_or(NO_HOME)?.into()));
        for name in ["LOGNAME", "USER"] {
            environment.extend(env::var_os(name).map(|value| (name, value)));
        }
        let environment = environment
            .iter()
            .map(|(name, value)| {
                checked(format!("{name}={}", text(value, "an SMF service")?))
            })
            .collect::<Result<_, _>>()?;
        let program = quoted(text(program.as_os_str(), "an SMF service")?);
        let config_file = quoted(text(config_file.as_os_str(), "an SMF service")?);
        let exec = format!("{program} daemon --logfile=- --config-file={config_file}");
        // <llm-prose>
        // SMF replaces tokens such as `%i` in a method, but not in its environment.
        // </llm-prose>
        Ok(Self { exec: checked(exec.replace('%', "%%"))?, environment })
    }

    fn is_in(&self, properties: &Properties) -> bool {
        properties.get("start/exec") == Some(&self.exec)
            && properties.get("start/environment") == Some(&self.environment.join("\n"))
    }

    fn manifest(&self, user: Uid) -> String {
        let mut variables = String::new();
        for variable in &self.environment {
            let (name, value) = variable.split_once('=').expect("it has a name");
            let value = escaped(value);
            variables +=
                &format!("          <envvar name=\"{name}\" value=\"{value}\"/>\n");
        }
        let exec = escaped(&self.exec);
        // <llm-prose>
        // - The method context must be in the start method. Without it, SMF runs the daemon as
        //   root.
        // - Without `ignore_error`, a crash of any program in the daemon's process group also
        //   ends the daemon.
        // </llm-prose>
        format!(
            r#"<?xml version="1.0"?>
<!DOCTYPE service_bundle SYSTEM "/usr/share/lib/xml/dtd/service_bundle.dtd.1">
<service_bundle type="manifest" name="watchy">
  <service name="{SERVICE}" type="service" version="1">
    <instance name="uid{user}" enabled="false">
      <dependency name="multi-user" grouping="require_all" restart_on="none" type="service">
        <service_fmri value="svc:/milestone/multi-user:default"/>
      </dependency>
      <exec_method type="method" name="start" exec="{exec}" timeout_seconds="0">
        <method_context working_directory=":default" project=":default" resource_pool=":default">
          <method_credential user="{user}" group=":default" supp_groups=":default" privileges=":default" limit_privileges=":default"/>
          <method_environment>
{variables}          </method_environment>
        </method_context>
      </exec_method>
      <exec_method type="method" name="stop" exec=":kill" timeout_seconds="45"/>
      <property_group name="startd" type="framework">
        <propval name="duration" type="astring" value="child"/>
        <propval name="ignore_error" type="astring" value="core,signal"/>
      </property_group>
      <property_group name="watchy" type="application">
        <propval name="installed" type="astring" value="1"/>
      </property_group>
    </instance>
  </service>
</service_bundle>
"#
        )
    }
}

fn checked(value: String) -> Result<String, String> {
    if value.len() > MAX_VALUE_LEN {
        return Err(format!(
            "SMF can't store more than {MAX_VALUE_LEN} bytes in one value. Shorten this one, and \
             try again: {value}"
        ));
    }
    Ok(value)
}

fn quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

fn escaped(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;")
}

fn pfexec(args: &[&str]) -> Result<(), String> {
    let why = match run(Command::new(PFEXEC).args(args).env("LC_ALL", "C")) {
        Ok(output) if output.status.success() => return Ok(()),
        Ok(output) if output.stderr.is_empty() => output.status.to_string(),
        Ok(output) => String::from_utf8_lossy(&output.stderr).into_owned(),
        Err(error) => error.to_string(),
    };
    let mut error = format!("`pfexec {}` failed: {}", args.join(" "), why.trim_end());
    if why.to_lowercase().contains("permission denied") {
        error += ". Your account needs the rights profile `Service Management`. Ask an \
                  administrator for it";
        if args.contains(&"import") {
            error += ", or run `watchy start` to use watchy without a service";
        }
    }
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, os::unix::ffi::OsStringExt, process::Stdio};

    const ODD: &str = r#"/my 100% bin/it's \"$x" é&<b>"#;

    fn settings(program: &str) -> Settings {
        Settings {
            program: program.into(),
            config_file: "/home/me/config.toml".into(),
            environment: vec![("PATH", ODD.into())],
        }
    }

    #[test]
    fn the_shell_of_smf_gets_the_program_as_it_is() {
        let method = Method::new(settings(ODD)).expect("SMF can represent this");
        let exec = method.exec.replace("%%", "%");
        let script = format!("printf '%s\\n' {exec}");
        let output = Command::new("/sbin/sh").args(["-c", &script]).output();
        let output = output.expect("the shell ran");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("{ODD}\ndaemon\n--logfile=-\n--config-file=/home/me/config.toml\n")
        );
    }

    #[test]
    fn smf_accepts_the_manifest() {
        let method = Method::new(settings(ODD)).expect("SMF can represent this");
        let mut file = NamedTempFile::with_suffix(".xml").expect("file created");
        let manifest = method.manifest(Uid::from_raw(1234));
        for part in [
            "<instance name=\"uid1234\" enabled=\"false\">",
            "<method_credential user=\"1234\"",
            "<envvar name=\"PATH\" value=\"/my 100% bin/it's \\&quot;$x&quot; é&amp;&lt;b>\"/>",
        ] {
            assert!(manifest.contains(part), "{part}: {manifest}");
        }
        file.write_all(manifest.as_bytes()).expect("file written");
        let mut validate = Command::new(SVCCFG);
        validate.arg("validate").arg(file.path()).stdin(Stdio::null());
        let output = validate.output().expect("`svccfg` ran");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success() && stderr.is_empty(), "{stderr}");
    }

    #[test]
    fn the_output_of_svcprop_is_unescaped() {
        let output = "start/exec astring \\'/my\\ bin/a\\\\b\\'\\ daemon\n\
                      start/environment astring A=1\\ 2 B=3\n\
                      restarter/start_pid count 12\n\
                      restarter/state astring online\n\
                      dependency/empty astring\n";
        let properties = Properties::parse(output);
        assert_eq!(properties.state(), "online");
        assert_eq!(properties.process(), Some("12"));
        let method = |environment: &[&str]| Method {
            exec: r"'/my bin/a\b' daemon".to_owned(),
            environment: environment.iter().copied().map(str::to_owned).collect(),
        };
        assert!(method(&["A=1 2", "B=3"]).is_in(&properties));
        assert!(!method(&["A=1 2", "B=4"]).is_in(&properties));
        assert_eq!(Properties::parse("").state(), "uninitialized");
    }

    #[test]
    fn the_state_directory_is_found_anywhere_in_the_environment() {
        for environment in [
            "XDG_STATE_HOME=/my\\ state",
            "XDG_STATE_HOME=/my\\ state PATH=/bin",
            "PATH=/bin XDG_STATE_HOME=/my\\ state",
            "PATH=/bin XDG_STATE_HOME=/my\\ state HOME=/home/me",
        ] {
            let output = format!("start/environment astring {environment}\n");
            let properties = Properties::parse(&output);
            assert!(properties.has_state_home(Path::new("/my state")), "{environment}");
            for other in ["/my", "/my state/other", "/bin"] {
                let found = properties.has_state_home(Path::new(other));
                assert!(!found, "{other}: {environment}");
            }
        }
        assert!(!Properties::parse("").has_state_home(Path::new("/my state")));
    }

    #[test]
    fn what_smf_cant_store_is_refused() {
        for (value, expected) in [
            (OsString::from("/a\nb"), r"/a\nb"),
            (OsString::from_vec(b"/a\xff".to_vec()), r"/a\xFF"),
            ("a".repeat(MAX_VALUE_LEN - 4).into(), "more than 4095 bytes"),
        ] {
            let mut settings = settings("/watchy");
            settings.environment = vec![("PATH", value)];
            let error = Method::new(settings).expect_err("SMF can't store this");
            assert!(error.contains(expected), "{expected}: {error}");
        }
        let mut settings = settings("/watchy");
        settings.environment = vec![("PATH", "a".repeat(MAX_VALUE_LEN - 5).into())];
        Method::new(settings).expect("it just fits");
    }
}
