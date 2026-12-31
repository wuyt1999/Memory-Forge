//! Windows-only, attached to the existing Store app-server. No subprocess,
//! discovery of other threads, network fallback or Restart Manager shutdown.
use super::{require, Result, UNSUPPORTED};
use std::{
    os::windows::{ffi::OsStrExt, io::AsRawSocket},
    path::Path,
    ptr::{null, null_mut},
};
use uds_windows::UnixStream;
use windows_sys::Win32::{
    Foundation::CloseHandle,
    Networking::WinSock::{WSAIoctl, SIO_AF_UNIX_GETPEERPID},
    System::{
        RestartManager::{
            RmEndSession, RmGetList, RmRegisterResources, RmStartSession, RM_PROCESS_INFO,
        },
        Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION},
    },
};

pub(super) fn connect(home: &Path) -> Result<(UnixStream, u32)> {
    let dir = home.join("app-server-control");
    require(crate::lab::plain_metadata(&dir).is_ok_and(|m| m.is_dir()))?;
    let socket = dir.join("app-server-control.sock");
    require(socket.as_os_str().as_encoded_bytes().len() < 108)?;
    let stream = UnixStream::connect(socket).map_err(|_| UNSUPPORTED)?;
    let mut pid: u64 = 0;
    let mut count = 0;
    // SAFETY: synchronous socket query, the output storage lives through the call.
    let rc = unsafe {
        WSAIoctl(
            stream.as_raw_socket() as _,
            SIO_AF_UNIX_GETPEERPID,
            null(),
            0,
            (&raw mut pid).cast(),
            8,
            &mut count,
            null_mut(),
            None,
        )
    };
    let pid = u32::try_from(pid).map_err(|_| UNSUPPORTED)?;
    require(rc == 0 && pid != 0)?;
    verify_image(pid)?;
    Ok((stream, pid))
}

fn verify_image(pid: u32) -> Result<()> {
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    // SAFETY: query only, length in UTF-16 units, close exactly the opened handle.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        require(!handle.is_null())?;
        let read = QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        require(read != 0)?;
    }
    let image = String::from_utf16_lossy(&path[..len as usize]).to_ascii_lowercase();
    let root = std::env::var("ProgramFiles")
        .map_err(|_| UNSUPPORTED)?
        .to_ascii_lowercase();
    let relative = image
        .strip_prefix(&format!(r"{root}\windowsapps\openai.codex_"))
        .ok_or(UNSUPPORTED)?;
    let package = relative
        .strip_suffix(r"__2p2nqsd0c76g0\app\resources\codex.exe")
        .ok_or(UNSUPPORTED)?;
    require(!package.is_empty() && !package.contains(['\\', '/']))
}

pub(super) fn sole_holder(path: &Path, pid: u32) -> Result<()> {
    let path = path.to_str().ok_or(UNSUPPORTED)?;
    let name: Vec<u16> = Path::new(path.strip_prefix(r"\\?\").unwrap_or(path))
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let (mut session, mut key) = (0, [0u16; 33]);
    let (mut needed, mut capacity, mut reasons) = (0, 1, 0);
    let mut info = RM_PROCESS_INFO::default();
    // SAFETY: one NUL-terminated filename, one output slot. More than one
    // holder yields ERROR_MORE_DATA and is deliberately rejected.
    unsafe {
        require(RmStartSession(&mut session, 0, key.as_mut_ptr()) == 0)?;
        let registered = RmRegisterResources(session, 1, &name.as_ptr(), 0, null(), 0, null());
        let listed = registered == 0
            && RmGetList(session, &mut needed, &mut capacity, &mut info, &mut reasons) == 0;
        RmEndSession(session);
        require(listed && capacity == 1 && info.Process.dwProcessId == pid)
    }
}
