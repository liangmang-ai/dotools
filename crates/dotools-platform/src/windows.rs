use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use widestring::U16CStr;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::ConvertSidToStringSidW, GetTokenInformation, SECURITY_MAX_SID_SIZE,
        TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
};

pub(crate) fn open_process_for_query(pid: u32) -> io::Result<OwnedHandle> {
    // SAFETY: Only scalar arguments are passed. Failure is checked before taking ownership.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // OpenProcess transfers ownership. OwnedHandle calls CloseHandle on every exit path.
    // SAFETY: The new process handle is non-null and has not been transferred elsewhere.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

pub(crate) fn process_image_path(pid: u32) -> Option<String> {
    use windows_sys::Win32::System::Threading::QueryFullProcessImageNameW;

    let process = open_process_for_query(pid).ok()?;
    let mut path = vec![0u16; 32_768];
    let mut len = path.len() as u32;
    // SAFETY: the live handle has query access and len is the buffer capacity in UTF-16 units.
    if unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut len)
    } == 0
    {
        return None;
    }
    String::from_utf16(&path[..len as usize]).ok()
}

pub(crate) fn process_user_sid(pid: u32) -> io::Result<String> {
    let process = open_process_for_query(pid)?;
    let mut token = null_mut();
    // SAFETY: The process remains open and token points to writable handle storage.
    if unsafe { OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // A successful OpenProcessToken returns a new, independently owned handle.
    // SAFETY: The successful API call transferred a fresh token handle to this caller.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };

    // TokenUser writes a naturally aligned TOKEN_USER and its variable-length SID
    // into the same buffer. Keep the buffer in place until conversion is complete.
    #[repr(C)]
    struct UserBuffer {
        user: TOKEN_USER,
        sid: [u8; SECURITY_MAX_SID_SIZE as usize],
    }
    let mut buffer = UserBuffer {
        user: TOKEN_USER::default(),
        sid: [0; SECURITY_MAX_SID_SIZE as usize],
    };
    let mut written = 0;
    // SAFETY: The aligned UserBuffer has the indicated capacity and both outputs are writable.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            (&raw mut buffer).cast(),
            size_of::<UserBuffer>() as u32,
            &mut written,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut sid = null_mut();
    // SAFETY: The live TokenUser buffer owns the SID and sid is a writable out pointer.
    if unsafe { ConvertSidToStringSidW(buffer.user.User.Sid, &mut sid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // The returned NUL-terminated string is a LocalAlloc allocation. Copy it
    // before freeing it, including when UTF-16 decoding fails.
    // SAFETY: The conversion API returned a NUL-terminated string still owned here.
    let text = unsafe { U16CStr::from_ptr_str(sid) }.to_string();
    // SAFETY: The converted string was copied and its LocalAlloc allocation is freed once.
    unsafe { LocalFree(sid.cast()) };
    text.map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}
