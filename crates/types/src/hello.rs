// SPDX-License-Identifier: MPL-2.0

use crate::version::ProtocolVersion;
use std::fmt;
use thiserror::Error;
pub use watchgoose_types_versions::latest::hello::*;

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum Incompatible {
    #[error(
        "this program is watchgoose {}, which speaks {}, but the daemon is watchgoose \
         {}, which speaks {}. {}",
        program.version,
        Versions(&program.protocol_versions),
        daemon.version,
        Versions(&daemon.protocol_versions),
        what_to_update(program, daemon)
    )]
    NoCommonVersion { program: Speaker, daemon: Speaker },
    #[error(
        "the daemon is another development build of watchgoose than this program, and \
         their messages differ. The daemon is watchgoose {daemon_version}, and this \
         program is watchgoose {program_version}. Both have to be from the same build, \
         so update this program or restart the daemon"
    )]
    OtherBuild { program_version: String, daemon_version: String },
    #[error(
        "this program doesn't understand the daemon's response, so the two may not fit together. \
         The daemon is {}, and this program is watchgoose {program_version}. Restart the \
         daemon, so that it's from the same version",
        daemon_version.as_ref().map_or_else(
            || "an unknown version".to_owned(),
            |version| format!("watchgoose {version}")
        )
    )]
    UnreadableAnswer { program_version: String, daemon_version: Option<String> },
}

impl Incompatible {
    pub fn pick_version(
        program_version: &str,
        hello: &HelloAnswer,
    ) -> Result<ProtocolVersion, Self> {
        let ours = ProtocolVersion::ALL;
        let version =
            newest_common(&ours, &hello.protocol_versions).ok_or_else(|| {
                Self::NoCommonVersion {
                    program: Speaker {
                        version: program_version.to_owned(),
                        protocol_versions: ours.to_vec(),
                    },
                    daemon: Speaker {
                        version: hello.daemon_version.clone(),
                        protocol_versions: hello.protocol_versions.clone(),
                    },
                }
            })?;
        // <llm-prose>
        // `hello.fingerprint` is only for the daemon's newest protocol version. Any older
        // version is released, so we expect no fingerprint on our side either.
        // </llm-prose>
        let is_newest = hello.protocol_versions.iter().max() == Some(&version);
        let theirs = hello.fingerprint.clone().filter(|_| is_newest);
        if version.fingerprint() != theirs {
            return Err(Self::OtherBuild {
                program_version: program_version.to_owned(),
                daemon_version: hello.daemon_version.clone(),
            });
        }
        Ok(version)
    }

    pub fn remedy(&self) -> Remedy {
        match self {
            Self::NoCommonVersion { program, daemon } => what_to_update(program, daemon),
            Self::OtherBuild { .. } | Self::UnreadableAnswer { .. } => {
                Remedy::RestartDaemon
            }
        }
    }
}

// <llm-prose>
/// Another program answered on the socket but doesn't recognize `watchgoose-hello`. It
/// can be Watchman.
///
/// The error message omits the socket, so callers must name it.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error(
    "the program that listens there responded, but it doesn't know watchgoose's \
     protocol. It said: {answer}. Check which program it is"
)]
pub struct OtherProgram {
    pub answer: String,
}

impl OtherProgram {
    pub fn from_hello_error(error: &str) -> Option<Self> {
        error.contains("unknown command").then(|| Self { answer: error.to_owned() })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remedy {
    RestartDaemon,
    UpdateProgram,
}

impl fmt::Display for Remedy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::RestartDaemon => "Install the newer watchgoose, and restart the daemon",
            Self::UpdateProgram => "Update this program",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Speaker {
    pub version: String,
    pub protocol_versions: Vec<ProtocolVersion>,
}

fn newest_common(
    ours: &[ProtocolVersion],
    theirs: &[ProtocolVersion],
) -> Option<ProtocolVersion> {
    ours.iter().filter(|version| theirs.contains(version)).max().copied()
}

fn what_to_update(program: &Speaker, daemon: &Speaker) -> Remedy {
    if program.protocol_versions.iter().max() > daemon.protocol_versions.iter().max() {
        Remedy::RestartDaemon
    } else {
        Remedy::UpdateProgram
    }
}

struct Versions<'a>(&'a [ProtocolVersion]);

impl fmt::Display for Versions<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(versions) = self;
        match versions {
            [] => f.write_str("no version of the protocol"),
            [version] => write!(f, "version {version} of the protocol"),
            [first, middle @ .., last] => {
                write!(f, "versions {first}")?;
                for version in middle {
                    write!(f, ", {version}")?;
                }
                write!(f, " and {last} of the protocol")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::SchemaFingerprint;

    fn versions(numbers: &[u32]) -> Vec<ProtocolVersion> {
        numbers.iter().copied().map(ProtocolVersion).collect()
    }

    #[test]
    fn the_newest_common_version_is_used() {
        for (ours, theirs, expected) in [
            (&[1][..], &[1][..], Some(1)),
            (&[1, 2, 3], &[1, 2], Some(2)),
            (&[1, 2], &[2, 3], Some(2)),
            (&[1], &[2, 3], None),
            (&[1], &[], None),
        ] {
            let picked = newest_common(&versions(ours), &versions(theirs));
            assert_eq!(picked, expected.map(ProtocolVersion), "{ours:?}, {theirs:?}");
        }
    }

    #[test]
    fn the_error_says_what_to_update() {
        let speaker = |version: &str, numbers: &[u32]| Speaker {
            version: version.to_owned(),
            protocol_versions: versions(numbers),
        };
        let old = speaker("0.1.0", &[1]);
        let new = speaker("0.9.0", &[3, 4, 5]);
        let error = |program: &Speaker, daemon: &Speaker| {
            let (program, daemon) = (program.clone(), daemon.clone());
            Incompatible::NoCommonVersion { program, daemon }.to_string()
        };
        assert_eq!(
            error(&old, &new),
            "this program is watchgoose 0.1.0, which speaks version 1 of the protocol, \
             but the daemon is watchgoose 0.9.0, which speaks versions 3, 4 and 5 of the \
             protocol. Update this program"
        );
        assert_eq!(
            error(&new, &old),
            "this program is watchgoose 0.9.0, which speaks versions 3, 4 and 5 of the \
             protocol, but the daemon is watchgoose 0.1.0, which speaks version 1 of the \
             protocol. Install the newer watchgoose, and restart the daemon"
        );
    }

    #[test]
    fn another_development_build_isnt_used() {
        let latest = ProtocolVersion::LATEST;
        let hello = |newest: ProtocolVersion, fingerprint: Option<&str>| HelloAnswer {
            protocol_versions: vec![latest, newest],
            daemon_version: "0.1.0".to_owned(),
            instance_id: InstanceId("00".to_owned()),
            root_directory: None,
            fingerprint: fingerprint.map(|text| SchemaFingerprint(text.to_owned())),
            program_modified: None,
        };
        let pick = |hello: &HelloAnswer| Incompatible::pick_version("0.1.0", hello);
        let ours = latest.fingerprint();
        let same = HelloAnswer { fingerprint: ours.clone(), ..hello(latest, None) };
        assert_eq!(pick(&same), Ok(latest));
        let other_build = Incompatible::OtherBuild {
            program_version: "0.1.0".to_owned(),
            daemon_version: "0.1.0".to_owned(),
        };
        assert_eq!(pick(&hello(latest, Some("other"))), Err(other_build.clone()));
        // <llm-prose>
        // A daemon with a newer version has released `latest`, so the two builds differ
        // if `latest` is still unreleased here.
        // </llm-prose>
        let newer = hello(ProtocolVersion(latest.0 + 1), Some("other"));
        let expected = ours.is_some().then_some(other_build);
        assert_eq!(pick(&newer).err(), expected);
    }
}
