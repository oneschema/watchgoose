// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Containers created by programs such as distrobox share the home directory (and so the
//! daemon's socket) with the host, but have their own `/usr`. A daemon on one side would
//! give wrong answers to a client on the other.
//!
//! Each container therefore has its own state directory.
// </llm-prose>

use std::{env, fs, os::unix::fs::MetadataExt, path::Path};

const SHORT_ID: usize = 12;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Container {
    name: String,
    // <llm-prose>
    /// A fallback name using the container's ID, in case `name` makes the socket path too
    /// long.
    // </llm-prose>
    short: Option<String>,
}

impl Container {
    pub fn current() -> Option<Self> {
        let read_mounts =
            || fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        let variable = env::var("CONTAINER_ID").ok();
        Self::find(Path::new("/"), read_mounts, variable.as_deref())
    }

    fn find<F>(root: &Path, read_mounts: F, variable: Option<&str>) -> Option<Self>
    where
        F: FnOnce() -> String,
    {
        // <llm-prose>
        // Podman creates this file, leaving it empty unless the container is privileged.
        // Distrobox creates it under Docker too.
        // </llm-prose>
        let info = fs::read_to_string(root.join("run/.containerenv")).ok();
        let default_engine = match &info {
            Some(_) | None if root.join(".dockerenv").exists() => "docker",
            Some(_) => "podman",
            None => return None,
        };
        let field = |name: &str| {
            let mut lines = info.as_ref()?.lines();
            let value = lines.find_map(|line| line.strip_prefix(name))?;
            Some(value.strip_prefix('=')?.trim_matches('"'))
        };
        // <llm-prose>
        // `engine` includes a version (for example, `podman-6.2.1`). Dropping it keeps
        // updates from changing the container's name.
        // </llm-prose>
        let engine = field("engine").and_then(|engine| engine.split('-').next());
        let engine =
            engine.filter(|engine| is_file_name(engine)).unwrap_or(default_engine);
        // <llm-prose>
        // Podman stores a user's containers separately from the superuser's, so both can
        // have the same name.
        // </llm-prose>
        let prefix = if field("rootless") == Some("0") { "root-" } else { "" };
        let full = |name: &str| format!("{prefix}{engine}-{name}");
        let mounts;
        let id = match field("id").and_then(short_id) {
            Some(id) => Some(id),
            None => {
                mounts = read_mounts();
                id_from_mounts(&mounts)
            }
        };
        let name = field("name").filter(|name| is_file_name(name)).or(id);
        let name = name.or(variable.filter(|name| is_file_name(name)));
        Some(Self {
            // <llm-prose>
            // Without a name or ID, the device and inode number of `/` still distinguish
            // containers, though they can change when the container restarts.
            // </llm-prose>
            name: name.map_or_else(|| full(&RootId::of(root).0.replace(':', "-")), full),
            short: id.map(full),
        })
    }

    #[cfg(test)]
    pub fn named(name: &str) -> Self {
        Self { name: name.to_owned(), short: Some("short".to_owned()) }
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        [Some(&self.name), self.short.as_ref()].into_iter().flatten().map(String::as_str)
    }
}

fn is_file_name(name: &str) -> bool {
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte);
    !name.is_empty() && name.bytes().all(is_plain)
}

fn short_id(id: &str) -> Option<&str> {
    let is_id = id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit());
    is_id.then(|| &id[..SHORT_ID])
}

// <llm-prose>
/// Docker and Podman mount files into a container from a directory named after its ID,
/// such as `/var/lib/docker/containers/ID/hostname`.
// </llm-prose>
fn id_from_mounts(mounts: &str) -> Option<&str> {
    // <llm-prose>
    // `/run/.containerenv` comes first because containers that share a network (for
    // example, in a pod) also share the files in `/etc`, which can come from another
    // container's directory.
    // </llm-prose>
    let targets =
        ["/run/.containerenv", "/etc/hostname", "/etc/hosts", "/etc/resolv.conf"];
    targets.into_iter().find_map(|wanted| {
        mounts.lines().find_map(|line| {
            let mut fields = line.split(' ').skip(3);
            let source = fields.next()?;
            let target = fields.next()?;
            source.split('/').find_map(short_id).filter(|_| target == wanted)
        })
    })
}

// <llm-prose>
/// The device and inode number of `/`. Two processes with the same `RootId` see the same
/// files, aside from individual mounts such as a private `/tmp`.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
struct RootId(String);

impl RootId {
    fn of(root: &Path) -> Self {
        Self(match fs::metadata(root) {
            Ok(metadata) => format!("{}:{}", metadata.dev(), metadata.ino()),
            Err(error) => format!("unknown ({error})"),
        })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const ID: &str = "b8b25a9151402cbc36a1df3e14629e738955c2e9076771db13cc237d93b28d70";

    fn root_with(files: &[(&str, &str)]) -> TempDir {
        let root = tempfile::tempdir().expect("directory created");
        fs::create_dir(root.path().join("run")).expect("directory created");
        for (name, contents) in files {
            fs::write(root.path().join(name), contents).expect("file written");
        }
        root
    }

    fn mount(id: &str, target: &str) -> String {
        format!("3 1 0:41 /containers/{id}/userdata/file {target} rw - tmpfs tmpfs rw\n")
    }

    fn names(
        files: &[(&str, &str)],
        mounts: &str,
        variable: Option<&str>,
    ) -> Vec<String> {
        let root = root_with(files);
        let container = Container::find(root.path(), || mounts.to_owned(), variable);
        container.iter().flat_map(Container::names).map(str::to_owned).collect()
    }

    const ENV: &str = "run/.containerenv";

    #[test]
    fn a_container_has_the_name_from_its_file() {
        let env = |name: &str, rootless: u8| {
            format!(
                "engine=\"podman-6.2.1\"\nname=\"{name}\"\nid=\"{ID}\"\nrootless={rootless}"
            )
        };
        let named = |name, rootless| names(&[(ENV, &env(name, rootless))], "", None);
        assert_eq!(named("dev", 1), ["podman-dev", "podman-b8b25a915140"]);
        assert_eq!(named("dev", 0), ["root-podman-dev", "root-podman-b8b25a915140"]);
        for name in ["../dev", ""] {
            assert_eq!(named(name, 1)[0], "podman-b8b25a915140", "{name:?}");
        }
    }

    #[test]
    fn a_container_without_a_name_has_its_id() {
        let other = "0".repeat(64);
        let mounts = [
            mount(ID, "/srv"),
            mount(&other, "/etc/hosts"),
            mount(ID, "/run/.containerenv"),
        ]
        .concat();
        let podman = names(&[(ENV, "")], &mounts, Some("variable"));
        assert_eq!(podman[0], "podman-b8b25a915140", "`/etc/hosts` can be another one's");
        let docker = names(&[(".dockerenv", "")], &mount(ID, "/etc/hosts"), None);
        assert_eq!(docker[0], "docker-b8b25a915140");
        let both = [(".dockerenv", ""), (ENV, "")];
        let distrobox = names(&both, &mount(ID, "/etc/hosts"), None);
        assert_eq!(distrobox[0], "docker-b8b25a915140", "distrobox adds Podman's file");
        assert!(names(&[], &mounts, Some("variable")).is_empty(), "this is the host");
    }

    // <llm-prose>
    // This shows that an ostree `/etc/hosts` mount path, which includes a hash in a
    // directory name, isn't mistaken for a container ID.
    // </llm-prose>
    #[test]
    fn a_container_without_a_name_or_id_has_another_name() {
        let hosts = format!(
            "4 1 0:39 /root/ostree/deploy/default/deploy/{ID}.0/etc/hosts /etc/hosts rw - \
             btrfs /dev/sda rw\n"
        );
        let by_variable = names(&[(ENV, "")], &hosts, Some("dev"));
        assert_eq!(by_variable, ["podman-dev"]);
        let unknown = [(); 2].map(|()| {
            let root = root_with(&[(ENV, "")]);
            let container = Container::find(root.path(), || hosts.clone(), None);
            (root, container.expect("it is a container"))
        });
        assert_ne!(unknown[0].1, unknown[1].1);
        assert!(is_file_name(&unknown[0].1.name), "{:?}", unknown[0].1);
    }
}
