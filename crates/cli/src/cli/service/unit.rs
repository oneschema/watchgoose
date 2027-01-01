// SPDX-License-Identifier: MPL-2.0

use super::common::text;
use std::{
    ffi::{OsStr, OsString},
    path::Path,
};

pub const MARKER: &str = "# Installed by `watchgoose install`";

pub fn render(
    program: &Path,
    config_file: &Path,
    environment: &[(&str, OsString)],
) -> Result<String, String> {
    if program.as_os_str().as_encoded_bytes().iter().any(|c| b"'\"\\".contains(c)) {
        return Err(format!(
            "systemd can't run {}, because the path has a quote or a backslash. Move \
             watchgoose to another directory, and try again",
            program.display()
        ));
    }
    let mut variables = String::new();
    for (name, value) in environment {
        variables += &format!("Environment=\"{name}={}\"\n", escaped(value)?);
    }
    let program = escaped(program.as_os_str())?;
    // <llm-prose>
    // systemd expands `$NAME` in the arguments of `ExecStart=`, but not in
    // `Environment=` or the program path.
    // </llm-prose>
    let config_file = escaped(config_file.as_os_str())?.replace('$', "$$");
    Ok(format!(
        r#"{MARKER}. `watchgoose uninstall` deletes this file.
# To change the service, run `systemctl --user edit watchgoose.service`.
[Unit]
Description=watchgoose, a file system watcher

[Service]
Type=exec
{variables}ExecStart="{program}" start --foreground --logfile=- "--config-file={config_file}"
Restart=on-failure
RestartSec=5
TimeoutStopSec=45

[Install]
WantedBy=default.target
"#
    ))
}

fn escaped(value: &OsStr) -> Result<String, String> {
    let text = text(value, "a systemd unit")?;
    Ok(text.replace('\\', r"\\").replace('"', "\\\"").replace('%', "%%"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs, io,
        os::unix::{ffi::OsStrExt, fs::PermissionsExt},
        process::Command,
    };

    fn rendered(program: &Path) -> Result<String, String> {
        let config_file = Path::new("/home/me/$a \"b\" 5%.toml");
        let environment = [
            ("PATH", "/usr/bin:/my tools/100%:/$x\\\"y".into()),
            ("XDG_CONFIG_HOME", "/home/me/.config".into()),
            ("XDG_STATE_HOME", "/home/a:b/state".into()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
        ];
        render(program, config_file, &environment)
    }

    #[test]
    fn the_unit_has_the_environment_of_this_shell() {
        let rendered = rendered(Path::new("/home/me/my $bin/100%/watchgoose"));
        let rendered = rendered.expect("systemd can represent these paths");
        let expected = r##"# Installed by `watchgoose install`. `watchgoose uninstall` deletes this file.
# To change the service, run `systemctl --user edit watchgoose.service`.
[Unit]
Description=watchgoose, a file system watcher

[Service]
Type=exec
Environment="PATH=/usr/bin:/my tools/100%%:/$x\\\"y"
Environment="XDG_CONFIG_HOME=/home/me/.config"
Environment="XDG_STATE_HOME=/home/a:b/state"
Environment="GIT_CONFIG_NOSYSTEM=1"
ExecStart="/home/me/my $bin/100%%/watchgoose" start --foreground --logfile=- "--config-file=/home/me/$$a \"b\" 5%%.toml"
Restart=on-failure
RestartSec=5
TimeoutStopSec=45

[Install]
WantedBy=default.target
"##;
        assert_eq!(rendered, expected);
    }

    #[test]
    fn what_a_unit_cant_represent_is_refused() {
        for (program, expected) in
            [("/a'b/watchgoose", "has a quote"), ("/a\\b/watchgoose", "or a backslash")]
        {
            let error = rendered(Path::new(program)).expect_err("systemd can't run this");
            assert!(error.contains(expected), "{expected}: {error}");
        }
        for (value, expected) in
            [(OsStr::new("/a\nb"), r"/a\nb"), (OsStr::from_bytes(b"/a\xff"), r"/a\xFF")]
        {
            let file = Path::new("/file");
            let error = render(file, file, &[("PATH", value.to_owned())]);
            let error = error.expect_err("systemd can't represent this");
            assert!(error.contains(expected), "{expected}: {error}");
        }
    }

    #[test]
    fn systemd_accepts_the_unit() {
        let dir = tempfile::tempdir().expect("directory created");
        let program = dir.path().join("my $bin/100%/watchgoose");
        fs::create_dir_all(program.parent().expect("it has a parent")).expect("created");
        fs::write(&program, "#!/bin/sh\n").expect("file written");
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700))
            .expect("mode set");
        let rendered = rendered(&program).expect("systemd can represent these paths");
        let file = dir.path().join("watchgoose.service");
        fs::write(&file, rendered).expect("file written");
        let mut verify = Command::new("systemd-analyze");
        verify.env("HOME", dir.path()).env("XDG_RUNTIME_DIR", dir.path());
        let output = match verify.args(["--user", "verify"]).arg(&file).output() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                eprintln!("skipped, because `systemd-analyze` isn't installed");
                return;
            }
            output => output.expect("`systemd-analyze` ran"),
        };
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(!stderr.contains("watchgoose.service"), "{stderr}");
    }
}
