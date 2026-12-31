// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! A normal program must never reach a daemon running as administrator, because that
//! daemon runs commands. Both can belong to the same user, so we separate them with the
//! Administrators group:
//!
//! - If the group is enabled in our token, we make it the owner of what we create, and
//!   only the group gets access. Windows rejects a normal program that names the group as
//!   owner, so a named pipe owned by the group was created by an administrator.
//! - Otherwise, the user is the owner, and only the user gets access.
//!
//! We don't check whether our token is `elevated`, because it can be `elevated` even when
//! the group is disabled.
// </llm-prose>

use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::null_mut,
    slice,
};
use thiserror::Error;
use windows_sys::{
    Win32::{
        Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree},
        Security::{
            Authorization::{
                ConvertSecurityDescriptorToStringSecurityDescriptorW,
                ConvertSidToStringSidW,
                ConvertStringSecurityDescriptorToSecurityDescriptorW,
                ConvertStringSidToSidW, GetSecurityInfo, SDDL_REVISION_1,
                SE_KERNEL_OBJECT,
            },
            CheckTokenMembership, DACL_SECURITY_INFORMATION, GetSecurityDescriptorOwner,
            GetTokenInformation, LABEL_SECURITY_INFORMATION, OBJECT_SECURITY_INFORMATION,
            OWNER_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES, SECURITY_MAX_SID_SIZE,
            TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        Storage::FileSystem::CreateDirectoryW,
        System::{
            Com::CoTaskMemFree,
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
        UI::Shell::SHGetKnownFolderPath,
    },
    core::GUID,
};

const ADMINISTRATORS: &str = "S-1-5-32-544";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sid(String);

impl Sid {
    pub fn owner_for_us() -> io::Result<Self> {
        if is_administrator()? { Ok(Self::administrators()) } else { Self::user() }
    }

    pub fn administrators() -> Self {
        Self(ADMINISTRATORS.to_owned())
    }

    pub fn user() -> io::Result<Self> {
        // <llm-prose>
        // `TOKEN_USER` points to the SID, which Windows writes right after it in the same
        // buffer.
        // </llm-prose>
        const LEN: usize = size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize;
        let mut buffer = [TOKEN_USER::default(); LEN.div_ceil(size_of::<TOKEN_USER>())];
        let mut token = null_mut();
        // <llm-prose>
        // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle for this process, and
        // `token` is a local variable that `OpenProcessToken` writes to.
        // </llm-prose>
        let is_open =
            unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) };
        if is_open == 0 {
            return Err(io::Error::last_os_error());
        }
        // <llm-prose>
        // SAFETY: `OpenProcessToken` succeeded, so `token` is a valid open handle with no
        // other owner.
        // </llm-prose>
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let mut len = 0;
        // <llm-prose>
        // SAFETY: `token` is open. `buffer` is aligned for `TOKEN_USER` (the type
        // `TokenUser` writes) and writable for `size_of_val(&buffer)` bytes, and `len` is
        // a local variable.
        // </llm-prose>
        let is_read = unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer) as u32,
                &raw mut len,
            )
        };
        if is_read == 0 {
            return Err(io::Error::last_os_error());
        }
        // <llm-prose>
        // SAFETY: `GetTokenInformation` succeeded, so `buffer[0].User.Sid` points to a
        // valid SID in `buffer`, which hasn't moved.
        // </llm-prose>
        unsafe { Self::from_raw(buffer[0].User.Sid) }
    }

    // <llm-prose>
    /// Returns the owner SID of `object`.
    ///
    /// `object` must be opened with the right to read its security descriptor, which is
    /// included in read access.
    // </llm-prose>
    pub fn owner_of<H: AsHandle>(object: &H) -> io::Result<Self> {
        let descriptor = Descriptor::of(object, OWNER_SECURITY_INFORMATION)?;
        let mut owner = null_mut();
        let mut is_default = 0;
        // <llm-prose>
        // SAFETY: Every `Descriptor` holds a valid security descriptor (from `parse` or
        // `of`), and `owner` and `is_default` are local variables.
        // </llm-prose>
        let is_read = unsafe {
            GetSecurityDescriptorOwner(
                descriptor.0.0,
                &raw mut owner,
                &raw mut is_default,
            )
        };
        if is_read == 0 {
            return Err(io::Error::last_os_error());
        }
        if owner.is_null() {
            return Err(io::Error::other("it has no owner"));
        }
        // <llm-prose>
        // SAFETY: `GetSecurityDescriptorOwner` succeeded and `owner` is non-null, so it
        // points to a valid SID inside `descriptor`, which stays alive until this
        // function returns.
        // </llm-prose>
        unsafe { Self::from_raw(owner) }
    }

    // <llm-prose>
    /// # Safety
    ///
    /// `sid` must point to a valid SID.
    // </llm-prose>
    unsafe fn from_raw(sid: PSID) -> io::Result<Self> {
        let mut text = null_mut();
        // <llm-prose>
        // SAFETY: The caller guarantees `sid` is a valid SID, and `text` is a local
        // variable.
        // </llm-prose>
        if unsafe { ConvertSidToStringSidW(sid, &raw mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // <llm-prose>
        // SAFETY: `ConvertSidToStringSidW` succeeded, so `text` points to a
        // null-terminated UTF-16 string that we must free with `LocalFree`. Nothing else
        // modifies or frees it, and `_memory` stays alive until after `read_wide`
        // finishes.
        // </llm-prose>
        let (_memory, text) = unsafe { (LocalMemory::new(text.cast()), read_wide(text)) };
        let text = text.into_string().expect("the text of a security ID is ASCII");
        Ok(Self(text))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

// <llm-prose>
/// Returns whether the Administrators group is enabled in the current token.
///
/// In a normal program run by an administrator, the group is present but disabled.
// </llm-prose>
pub fn is_administrator() -> io::Result<bool> {
    let mut group = null_mut();
    // <llm-prose>
    // SAFETY: `to_wide` returns a null-terminated UTF-16 buffer that lives until the call
    // returns, and `group` is a local variable.
    // </llm-prose>
    let is_parsed = unsafe {
        ConvertStringSidToSidW(to_wide(ADMINISTRATORS).as_ptr(), &raw mut group)
    };
    if is_parsed == 0 {
        return Err(io::Error::last_os_error());
    }
    // <llm-prose>
    // SAFETY: `ConvertStringSidToSidW` succeeded, so `group` must be freed with
    // `LocalFree`, nothing else frees it, and `_group` outlives every use of it.
    // </llm-prose>
    let _group = unsafe { LocalMemory::new(group) };
    let mut is_member = 0;
    // <llm-prose>
    // SAFETY: A null token tells `CheckTokenMembership` to check the current thread's
    // token, `group` is a valid SID kept alive by `_group` until this function returns,
    // and `is_member` is a local variable.
    // </llm-prose>
    if unsafe { CheckTokenMembership(null_mut(), group, &raw mut is_member) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(is_member != 0)
}

pub struct Descriptor(LocalMemory);

impl Descriptor {
    // <llm-prose>
    /// Creates a security descriptor for a named pipe that only `owner` can open.
    ///
    /// The integrity label keeps out low-integrity programs, such as sandboxed ones,
    /// which can run as the same user. Without `NR`, they could open the pipe for reading
    /// and take as many connections as they like.
    // </llm-prose>
    pub fn for_pipe(owner: &Sid) -> io::Result<Self> {
        let owner = owner.as_str();
        Self::parse(&format!("O:{owner}D:P(A;;GA;;;{owner})S:(ML;;NWNR;;;ME)"))
    }

    #[cfg(feature = "testing")]
    pub fn for_pipe_with_level(owner: &Sid, level: &str) -> io::Result<Self> {
        let owner = owner.as_str();
        Self::parse(&format!("O:{owner}D:P(A;;GA;;;{owner})S:(ML;;NW;;;{level})"))
    }

    // <llm-prose>
    /// Creates a security descriptor for a directory.
    ///
    /// Only `owner`, the system (`SY`), and administrators (`BA`) get access to the
    /// directory and anything created in it.
    // </llm-prose>
    pub fn for_directory(owner: &Sid) -> io::Result<Self> {
        let owner = owner.as_str();
        Self::parse(&format!(
            "O:{owner}D:P(A;OICI;FA;;;{owner})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
        ))
    }

    // <llm-prose>
    /// Reads the requested part of `object`'s security descriptor.
    ///
    /// `object` must be opened with the right to read its security descriptor.
    // </llm-prose>
    pub fn of<H: AsHandle>(
        object: &H,
        part: OBJECT_SECURITY_INFORMATION,
    ) -> io::Result<Self> {
        let handle: BorrowedHandle<'_> = object.as_handle();
        let mut descriptor = null_mut();
        // <llm-prose>
        // SAFETY: `handle` stays open while borrowed, `descriptor` is a local variable,
        // and the other out-pointers are optional, so passing null is valid.
        // </llm-prose>
        let error = unsafe {
            GetSecurityInfo(
                handle.as_raw_handle(),
                SE_KERNEL_OBJECT,
                part,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &raw mut descriptor,
            )
        };
        if error != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        if descriptor.is_null() {
            return Err(io::Error::other("it has no security descriptor"));
        }
        // <llm-prose>
        // SAFETY: `GetSecurityInfo` succeeded and `descriptor` is non-null, so it is a
        // valid descriptor that must be freed with `LocalFree` and has no other owner.
        // </llm-prose>
        Ok(Self(unsafe { LocalMemory::new(descriptor) }))
    }

    pub fn permissions(&self) -> io::Result<Permissions> {
        let text = self.text(DACL_SECURITY_INFORMATION)?;
        Ok(Permissions(text.split('(').map(str::to_owned).collect()))
    }

    fn text(&self, part: OBJECT_SECURITY_INFORMATION) -> io::Result<String> {
        let mut text = null_mut();
        // <llm-prose>
        // SAFETY: Every `Descriptor` holds a valid security descriptor (from `parse` or
        // `of`), `text` is a local variable, and the length out-pointer is optional.
        // </llm-prose>
        let is_written = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                self.0.0,
                SDDL_REVISION_1,
                part,
                &raw mut text,
                null_mut(),
            )
        };
        if is_written == 0 {
            return Err(io::Error::last_os_error());
        }
        // <llm-prose>
        // SAFETY: `ConvertSecurityDescriptorToStringSecurityDescriptorW` succeeded, so
        // `text` points to a null-terminated UTF-16 string that we must free with
        // `LocalFree`. Nothing else modifies or frees it, and `_memory` stays alive until
        // after `read_wide` finishes.
        // </llm-prose>
        let (_memory, text) = unsafe { (LocalMemory::new(text.cast()), read_wide(text)) };
        Ok(text.to_string_lossy().into_owned())
    }

    fn parse(text: &str) -> io::Result<Self> {
        let mut descriptor = null_mut();
        // <llm-prose>
        // SAFETY: `to_wide` returns a null-terminated UTF-16 buffer that lives until the
        // call returns, `descriptor` is a local variable, and the size out-pointer is
        // optional.
        // </llm-prose>
        let is_parsed = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                to_wide(text).as_ptr(),
                SDDL_REVISION_1,
                &raw mut descriptor,
                null_mut(),
            )
        };
        if is_parsed == 0 {
            return Err(io::Error::last_os_error());
        }
        // <llm-prose>
        // SAFETY: `ConvertStringSecurityDescriptorToSecurityDescriptorW` succeeded, so
        // `descriptor` must be freed with `LocalFree` and has no other owner.
        // </llm-prose>
        Ok(Self(unsafe { LocalMemory::new(descriptor) }))
    }

    // <llm-prose>
    /// Returns a `SECURITY_ATTRIBUTES` pointing to this descriptor, which is valid only
    /// while `self` stays alive.
    // </llm-prose>
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: 0,
        }
    }
}

// <llm-prose>
/// Returns why `pipe` can't be from our daemon, or `None` if it can be.
///
/// While the daemon isn't running, any program can create a named pipe with its name, so
/// a client calls this before sending anything.
// </llm-prose>
pub fn why_not_ours<H: AsHandle>(pipe: &H) -> io::Result<Option<NotOurs>> {
    let theirs = Sid::owner_of(pipe)?;
    let ours = Sid::owner_for_us()?;
    Ok(if theirs != ours {
        Some(NotOurs::Owner { theirs, ours })
    } else if !has_medium_integrity(pipe)? {
        Some(NotOurs::LowIntegrity)
    } else {
        None
    })
}

#[derive(Debug, Error)]
pub enum NotOurs {
    #[error(
        "the pipe belongs to {}, but our daemon would belong to {}. Another \
         program has created it, or a daemon that runs without your administrator rights",
        theirs.as_str(),
        ours.as_str()
    )]
    Owner { theirs: Sid, ours: Sid },
    #[error(
        "a program with low integrity has created the pipe, such as one in a sandbox. Find out \
         which one it is, and stop it"
    )]
    LowIntegrity,
}

// <llm-prose>
/// Sandboxed programs run as the same user, but with low integrity. Anything they create
/// gets a label saying so, and they can't change it. Without a label, the integrity level
/// is medium.
// </llm-prose>
fn has_medium_integrity<H: AsHandle>(pipe: &H) -> io::Result<bool> {
    let part = LABEL_SECURITY_INFORMATION;
    let label = Descriptor::of(pipe, part)?.text(part)?;
    // <llm-prose>
    // A label looks like `S:(ML;;NW;;;LW)`. These four levels are medium, medium plus,
    // high, and system, and we reject anything else, such as low (`LW`). We also reject a
    // label with multiple entries. When we tried to create one, Windows kept only the
    // first entry.
    // </llm-prose>
    let mut entries = label.split('(').skip(1);
    let Some(entry) = entries.next() else { return Ok(true) };
    let level = entry.strip_suffix(')').and_then(|entry| entry.rsplit(';').next());
    let is_high_enough =
        level.is_some_and(|level| ["ME", "MP", "HI", "SI"].contains(&level));
    Ok(is_high_enough && entries.next().is_none())
}

// <llm-prose>
/// The entries of an ACL, such as `A;OICI;FA;;;SY)`, and the prefix before the first
/// entry, such as `D:P` for an ACL that inherits nothing.
///
/// Windows sorts a new directory's entries and removes duplicates, so this is stored as a
/// set.
// </llm-prose>
#[derive(Debug, PartialEq, Eq)]
pub struct Permissions(BTreeSet<String>);

pub fn create_dir(path: &Path, descriptor: &Descriptor) -> io::Result<()> {
    let path = to_wide(path);
    let attributes = descriptor.attributes();
    // <llm-prose>
    // SAFETY: `path` is a null-terminated UTF-16 buffer, and `attributes` is a local
    // variable whose pointer into `descriptor` stays valid because `descriptor` is
    // borrowed until this function returns.
    // </llm-prose>
    if unsafe { CreateDirectoryW(path.as_ptr(), &raw const attributes) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// <llm-prose>
/// Returns the path of a standard Windows directory, such as `FOLDERID_ProgramData`.
///
/// We don't use environment variables for this, because a normal program can change them
/// for the user's later programs, including one running as administrator.
// </llm-prose>
pub fn known_folder(folder: &GUID) -> io::Result<PathBuf> {
    let mut path = null_mut();
    // <llm-prose>
    // SAFETY: `folder` and `path` are valid pointers for the call. Passing `0` for flags
    // and a null token is allowed, and requests the current user's directory.
    // </llm-prose>
    let result = unsafe { SHGetKnownFolderPath(folder, 0, null_mut(), &raw mut path) };
    let found = if result == 0 {
        // <llm-prose>
        // SAFETY: `SHGetKnownFolderPath` succeeded, so `path` points to a null-terminated
        // UTF-16 string that nothing else modifies.
        // </llm-prose>
        Ok(unsafe { read_wide(path) }.into())
    } else {
        Err(io::Error::from_raw_os_error(result & 0xFFFF))
    };
    // <llm-prose>
    // SAFETY: `SHGetKnownFolderPath` requires freeing `path` with `CoTaskMemFree` even on
    // error. `path` is either null or the allocated string, and nothing uses it
    // afterward.
    // </llm-prose>
    unsafe { CoTaskMemFree(path.cast()) };
    found
}

struct LocalMemory(HLOCAL);

impl LocalMemory {
    // <llm-prose>
    /// # Safety
    ///
    /// `memory` must come from a function whose documentation requires freeing it with
    /// `LocalFree`. Nothing else may free it, and nothing may use it after this
    /// `LocalMemory` is dropped.
    // </llm-prose>
    unsafe fn new(memory: HLOCAL) -> Self {
        Self(memory)
    }
}

impl Drop for LocalMemory {
    fn drop(&mut self) {
        // <llm-prose>
        // SAFETY: `LocalMemory::new` is the only constructor, and it requires its caller
        // to guarantee that `self.0` must be freed with `LocalFree`, that nothing else
        // frees it, and that nothing uses it after this drop.
        // </llm-prose>
        unsafe { LocalFree(self.0) };
    }
}

// <llm-prose>
/// Encodes `text` as a null-terminated UTF-16 buffer for Windows APIs.
///
/// Windows functions stop at the first null, so an interior null in `text` truncates the
/// string.
// </llm-prose>
pub fn to_wide<S: AsRef<OsStr>>(text: S) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

// <llm-prose>
/// # Safety
///
/// `text` must point to a valid, null-terminated sequence of `u16` code units that isn't
/// modified during the call.
// </llm-prose>
unsafe fn read_wide(text: *const u16) -> OsString {
    // <llm-prose>
    // SAFETY: The caller guarantees `text` points to a valid, null-terminated `u16`
    // sequence that isn't modified during the call, and we stop at the first zero, so
    // every read stays within it.
    // </llm-prose>
    unsafe {
        let len = (0..).take_while(|index| *text.add(*index) != 0).count();
        OsString::from_wide(slice::from_raw_parts(text, len))
    }
}
