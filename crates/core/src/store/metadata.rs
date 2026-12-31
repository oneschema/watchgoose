// SPDX-License-Identifier: MPL-2.0

use super::{node_map::NodeMap, nodes::NodeId};
use crate::stat::{
    BirthTime, DeviceId, FileId, FileKind, Gid, Ino, InoHigh, Permissions, Stat,
    Timestamp, Uid,
};
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub(super) struct Metadata {
    // <llm-prose>
    /// Entries are never removed because `PackedStat` stores indices into this list.
    // </llm-prose>
    devices: Arc<Vec<DeviceId>>,
    many_links: NodeMap<u64>,
    high_inos: NodeMap<InoHigh>,
}

impl Metadata {
    pub(super) fn pack(&mut self, node: NodeId, stat: &Stat) -> PackedStat {
        let nlink = u32::try_from(stat.nlink).unwrap_or(PackedStat::MANY_LINKS);
        let has_many = nlink == PackedStat::MANY_LINKS;
        self.many_links.set(node, has_many.then_some(stat.nlink));
        let ino_high = stat.id.ino_high;
        self.high_inos.set(node, (ino_high != InoHigh(0)).then_some(ino_high));
        let permissions = u16::try_from(stat.permissions.bits());
        PackedStat {
            size: stat.size,
            ino: stat.id.ino,
            mtime_secs: stat.mtime.secs,
            ctime_secs: stat.ctime.secs,
            mtime_nanos: stat.mtime.nanos,
            ctime_nanos: stat.ctime.nanos,
            nlink,
            uid: stat.uid,
            gid: stat.gid,
            device: self.device_index(stat.id.dev),
            permissions: permissions.expect("permissions have 12 bits"),
            kind: stat.kind,
            birth: stat.birth,
        }
    }

    pub(super) fn unpack(&self, node: NodeId, packed: &PackedStat) -> Stat {
        Stat {
            kind: packed.kind,
            id: self.file_id(node, packed),
            size: packed.size,
            permissions: Permissions::new(u32::from(packed.permissions)),
            uid: packed.uid,
            gid: packed.gid,
            nlink: match packed.nlink {
                PackedStat::MANY_LINKS => {
                    let nlink = self.many_links.get(node);
                    *nlink.expect("the large link count is recorded")
                }
                nlink => u64::from(nlink),
            },
            mtime: Timestamp { secs: packed.mtime_secs, nanos: packed.mtime_nanos },
            ctime: Timestamp { secs: packed.ctime_secs, nanos: packed.ctime_nanos },
            birth: packed.birth,
        }
    }

    pub(super) fn file_id(&self, node: NodeId, packed: &PackedStat) -> FileId {
        let DeviceIndex(device) = packed.device;
        let ino_high = self.high_inos.get(node).copied().unwrap_or(InoHigh(0));
        FileId { dev: self.devices[device as usize], ino: packed.ino, ino_high }
    }

    // <llm-prose>
    /// Removes `many_links` and `high_inos` entries once a node's `PackedStat` won't be
    /// read again, such as before freeing the node.
    // </llm-prose>
    pub(super) fn forget(&mut self, node: NodeId) {
        self.many_links.remove(node);
        self.high_inos.remove(node);
    }

    pub(super) fn nodes_with_many_links(&self) -> impl Iterator<Item = NodeId> {
        self.many_links.iter().map(|(id, _)| id)
    }

    pub(super) fn nodes_with_high_inos(&self) -> impl Iterator<Item = NodeId> {
        self.high_inos.iter().map(|(id, _)| id)
    }

    pub(super) fn check_invariants(&self) {
        self.many_links.check_invariants();
        self.high_inos.check_invariants();
        let zero = self.high_inos.iter().find(|(_, high)| **high == InoHigh(0));
        assert_eq!(zero, None, "only IDs with a nonzero upper half are recorded");
    }

    fn device_index(&mut self, device: DeviceId) -> DeviceIndex {
        let known = self.devices.iter().position(|known| *known == device);
        let index = known.unwrap_or_else(|| {
            Arc::make_mut(&mut self.devices).push(device);
            self.devices.len() - 1
        });
        DeviceIndex(u32::try_from(index).expect("a root has fewer than 2^32 devices"))
    }
}

#[derive(Clone, Copy, Debug)]
struct DeviceIndex(u32);

#[derive(Clone, Copy, Debug)]
#[repr(Rust, packed)]
pub(super) struct PackedStat {
    size: u64,
    ino: Ino,
    mtime_secs: i64,
    ctime_secs: i64,
    mtime_nanos: u32,
    ctime_nanos: u32,
    nlink: u32,
    uid: Uid,
    gid: Gid,
    device: DeviceIndex,
    permissions: u16,
    kind: FileKind,
    birth: Option<BirthTime>,
}

impl PackedStat {
    const MANY_LINKS: u32 = u32::MAX;

    pub(super) const UNUSED: Self = Self {
        size: 0,
        ino: Ino(0),
        mtime_secs: 0,
        ctime_secs: 0,
        mtime_nanos: 0,
        ctime_nanos: 0,
        nlink: 0,
        uid: Uid(0),
        gid: Gid(0),
        device: DeviceIndex(0),
        permissions: 0,
        kind: FileKind::Unknown,
        birth: None,
    };

    pub(super) fn has_many_links(&self) -> bool {
        self.nlink == Self::MANY_LINKS
    }

    pub(super) fn kind(&self) -> FileKind {
        self.kind
    }
}
