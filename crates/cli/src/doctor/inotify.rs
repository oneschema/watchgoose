// SPDX-License-Identifier: MPL-2.0

use super::{
    facts::{Inotify, InotifyLimitFacts, Known},
    processes::processes_of_this_user,
};
use crate::{sysctl::InotifyLimit, system::has_limits_of_host};
use std::{fs, io, path::Path};

#[derive(Clone, Copy, Debug, Default)]
struct InUse {
    watches: u64,
    instances: u64,
}

pub fn look(system_root: &Path) -> Inotify {
    let in_use = in_use(system_root).map_err(|error| error.to_string());
    let limit = |limit: InotifyLimit| -> Known<InotifyLimitFacts> {
        let in_use = in_use.clone()?;
        Ok(InotifyLimitFacts {
            used: match limit {
                InotifyLimit::Watches => in_use.watches,
                InotifyLimit::Instances => in_use.instances,
            },
            allowed: limit.allowed(system_root)?,
            configured: limit.configured(system_root),
        })
    };
    Inotify {
        is_host_limit: has_limits_of_host(system_root),
        watches: limit(InotifyLimit::Watches),
        instances: limit(InotifyLimit::Instances),
    }
}

// <llm-prose>
/// The actual counts can be higher because we skip processes we can't inspect.
// </llm-prose>
fn in_use(system_root: &Path) -> io::Result<InUse> {
    let mut in_use = InUse::default();
    for process in processes_of_this_user(system_root)? {
        let Ok(descriptors) = fs::read_dir(process.join("fd")) else { continue };
        for descriptor in descriptors.flatten() {
            let target = fs::read_link(descriptor.path());
            if !target.is_ok_and(|target| target.as_os_str() == "anon_inode:inotify") {
                continue;
            }
            in_use.instances += 1;
            let info = process.join("fdinfo").join(descriptor.file_name());
            let info = fs::read_to_string(info).unwrap_or_default();
            let watches = info.lines().filter(|line| line.starts_with("inotify "));
            in_use.watches += watches.count() as u64;
        }
    }
    Ok(in_use)
}
