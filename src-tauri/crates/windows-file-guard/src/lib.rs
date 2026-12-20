//! Narrow Win32 boundary for local SSH material. Never reads file data or edits ACLs.
#![cfg(windows)]

use std::{
    fs::{File, OpenOptions},
    mem::size_of,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, Prefix},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        *,
    },
    Storage::FileSystem::*,
    System::{
        SystemServices::ACCESS_ALLOWED_ACE_TYPE,
        Threading::{GetCurrentProcess, OpenProcessToken},
        WindowsProgramming::DRIVE_FIXED,
    },
};

/// Check before any filesystem calls so a mapped network drive is never probed.
pub fn fixed_drive(path: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        return false;
    };
    let drive = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: NUL-terminated local drive root lives through the call.
    path.is_absolute() && unsafe { GetDriveTypeW(drive.as_ptr()) == DRIVE_FIXED }
}

struct Descriptor(PSECURITY_DESCRIPTOR);
impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: GetSecurityInfo allocated this descriptor and we own it exclusively.
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn restricted(file: &File, public: bool) -> bool {
    let mut token = null_mut();
    let mut bytes = 0;
    // TOKEN_USER contains a pointer into the trailing SID storage. Keep the
    // aligned buffer stationary until all EqualSid comparisons are finished.
    let mut storage = [0usize; 32];
    let (mut owner, mut acl, mut descriptor) = (null_mut(), null_mut(), null_mut());
    // SAFETY: out parameters are initialized on success only. OwnedHandle closes
    // the process token, and Descriptor keeps the owner, ACL and ACEs alive.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let token = OwnedHandle::from_raw_handle(token);
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            storage.as_mut_ptr().cast(),
            std::mem::size_of_val(&storage) as u32,
            &mut bytes,
        ) == 0
        {
            return false;
        }
        let user = (*storage.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        if GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        ) != 0
        {
            return false;
        }
        let _descriptor = Descriptor(descriptor);
        if owner.is_null()
            || IsValidSid(owner) == 0
            || EqualSid(owner, user) == 0
            || acl.is_null()
            || IsValidAcl(acl) == 0
        {
            return false;
        }
        let mut readable = false;
        for index in 0..(*acl).AceCount {
            let mut entry = null_mut();
            if GetAce(acl, index.into(), &mut entry) == 0 {
                return false;
            }
            let header = &*entry.cast::<ACE_HEADER>();
            // Accept only ordinary allow entries. Reject complex or unfamiliar
            // policies instead of approximating their effective permissions.
            if u32::from(header.AceType) != ACCESS_ALLOWED_ACE_TYPE
                || usize::from(header.AceSize) < size_of::<ACCESS_ALLOWED_ACE>() + 4
            {
                return false;
            }
            let ace = &*entry.cast::<ACCESS_ALLOWED_ACE>();
            let sid = entry.byte_add(std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart));
            if IsValidSid(sid) == 0 {
                return false;
            }
            if EqualSid(sid, user) != 0 {
                readable |= u32::from(header.AceFlags) & INHERIT_ONLY_ACE == 0
                    && ace.Mask & FILE_READ_DATA != 0;
            } else if IsWellKnownSid(sid, WinLocalSystemSid) == 0
                && IsWellKnownSid(sid, WinBuiltinAdministratorsSid) == 0
                // Windows ssh-keygen can grant Everyone RX on the public half.
                // No write, delete, ownership or ACL changes are allowed.
                && (!public || ace.Mask & !(FILE_GENERIC_READ | FILE_GENERIC_EXECUTE) != 0)
            {
                return false;
            }
        }
        readable
    }
}

/// Create with a protected, inheritable DACL from the start. Never repair
/// existing permissions. Caller checks the parent directory chain.
pub fn ensure_private_directory(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    };
    if !fixed_drive(path) {
        return false;
    }
    if path.symlink_metadata().is_ok() {
        return private_storage(path, true);
    }
    let mut name: Vec<u16> = path.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return false;
    }
    name.push(0);
    let mut token = null_mut();
    let mut storage = [0usize; 32];
    let mut bytes = 0;
    // SAFETY: buffers live throughout the conversions. Win32 token and
    // LocalAlloc outputs are owned and released on every success path.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let token = OwnedHandle::from_raw_handle(token);
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            storage.as_mut_ptr().cast(),
            std::mem::size_of_val(&storage) as u32,
            &mut bytes,
        ) == 0
        {
            return false;
        }
        let user = (*storage.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut sid = null_mut();
        if ConvertSidToStringSidW(user, &mut sid) == 0 {
            return false;
        }
        let _sid = Descriptor(sid.cast());
        let mut n = 0;
        while *sid.add(n) != 0 {
            n += 1
        }
        let id = String::from_utf16_lossy(std::slice::from_raw_parts(sid, n));
        let sddl: Vec<u16> = format!("O:{id}D:P(A;OICI;FA;;;{id})\0")
            .encode_utf16()
            .collect();
        let mut sd = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut sd,
            null_mut(),
        ) == 0
        {
            return false;
        }
        let _sd = Descriptor(sd);
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        CreateDirectoryW(name.as_ptr(), &attrs);
    }
    private_storage(path, true)
}

/// Validate the application-provisioned trust directory or its database.
/// The caller must validate ancestors first. Never follow a final junction.
pub fn private_storage(path: &Path, directory: bool) -> bool {
    if !fixed_drive(path) {
        return false;
    }
    let Ok(file) = OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
    else {
        return false;
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: borrow the live file and provide a writable structure.
    (unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) != 0 })
        && info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
        && (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) == directory
        && (directory || info.nNumberOfLinks == 1)
        && restricted(&file, false)
}

/// Retain a metadata-only handle without write/delete sharing while the
/// caller validates the public evidence. Ancestor checks belong to the caller.
pub struct Guard(File, [u32; 7], bool);

impl Guard {
    pub fn acquire(path: &Path) -> Option<Self> {
        Self::open(path, false)
    }

    /// Only for external public records, never private keys or app storage.
    pub fn public_record(path: &Path) -> Option<Self> {
        Self::open(path, true)
    }

    fn open(path: &Path, public: bool) -> Option<Self> {
        if !fixed_drive(path) {
            return None;
        }
        let file = OpenOptions::new()
            .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .ok()?;
        let mut guard = Self(file, [0; 7], public);
        guard.1 = guard.snapshot()?;
        Some(guard)
    }

    pub fn same_file(&self, other: &Self) -> bool {
        self.1[..3] == other.1[..3]
    }

    pub fn unchanged(&self, path: &Path) -> bool {
        self.snapshot() == Some(self.1) && Self::open(path, self.2).is_some_and(|g| g.1 == self.1)
    }

    fn snapshot(&self) -> Option<[u32; 7]> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the file is borrowed throughout and info is writable.
        ((unsafe { GetFileInformationByHandle(self.0.as_raw_handle(), &mut info) != 0 })
            && info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                == 0
            && info.nNumberOfLinks == 1
            && (info.nFileSizeHigh != 0 || info.nFileSizeLow != 0)
            && restricted(&self.0, self.2))
        .then_some([
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
            info.nFileSizeHigh,
            info.nFileSizeLow,
            info.ftLastWriteTime.dwHighDateTime,
            info.ftLastWriteTime.dwLowDateTime,
        ])
    }
}
