//! The per-user named pipe (ARCHITECTURE section 5.6).
//!
//! Server side ([`Listener`]): every instance is created with the descriptor of [`sddl`]:
//! owner the current user, a protected DACL (nothing inherited) with one entry, full access
//! for the current user, so no other account (not SYSTEM, not Administrators, not other users)
//! can open it; and a Medium mandatory label with no-write-up and no-read-up, so a Low
//! integrity process of the same user (a sandboxed renderer, say) can neither open it nor add
//! an instance. `PIPE_REJECT_REMOTE_CLIENTS` refuses SMB clients, and the first instance is
//! created with `FILE_FLAG_FIRST_PIPE_INSTANCE`, so a second engine (or anyone who squatted
//! the name) makes [`Listener::bind`] fail instead of sharing the pipe. A connected client
//! from another logon session (same user over another session, e.g. a service or a second
//! desktop session) is dropped.
//!
//! Client side ([`connect`]): the tray checks the pipe it opened is owned by its own user, is
//! labelled Medium or higher (a Low process's pipe is labelled Low) and is served from its own
//! session, so a pipe squatted by another account or a Low process is refused.
//!
//! Trust boundary: Medium-integrity processes of the same user are trusted. They can already
//! read `identity.bin` and `paired.json` and could add pipe instances, so the pipe does not
//! try to keep them out (ARCHITECTURE section 8).

use std::io;
use std::os::windows::io::AsRawHandle;
use std::ptr::null_mut;
use std::time::Duration;
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_PIPE_BUSY, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, LABEL_SECURITY_INFORMATION, OBJECT_SECURITY_INFORMATION,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientSessionId, GetNamedPipeServerSessionId};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcessToken,
};

/// Pipe buffer per direction; a line longer than this just takes more than one write.
const BUFFER: u32 = 16 * 1024;

/// The pipe's security descriptor in SDDL: owner `user_sid`; protected DACL (`P`: nothing
/// inherited) with one allow entry, generic all for `user_sid`; SACL with the mandatory label
/// Medium (`ME`), no-write-up and no-read-up (`NWNR`).
pub fn sddl(user_sid: &str) -> String {
    format!("O:{user_sid}D:P(A;;GA;;;{user_sid})S:(ML;;NWNR;;;ME)")
}

/// Whether the label part of an SDDL string (`S:(ML;;NWNR;;;ME)`) is Medium or higher. No
/// label, an unknown level or Low/Untrusted is `false`. So is any ACE flag: an inherit-only entry
/// labels what is made inside the object, not the object, and Windows gives our pipe none.
pub fn label_at_least_medium(sddl: &str) -> bool {
    let Some(start) = sddl.find("(ML;") else {
        return false;
    };
    let ace = sddl[start + 1..].split(')').next().unwrap_or("");
    let fields: Vec<&str> = ace.split(';').collect();
    // REVERT #176: the ACE flags are ignored.
    if fields.len() != 6 {
        return false;
    }
    match fields[5] {
        "ME" | "MP" | "HI" | "SI" => true,
        sid => sid
            .strip_prefix("S-1-16-")
            .and_then(|rid| rid.parse::<u32>().ok())
            .is_some_and(|rid| rid >= 0x2000),
    }
}

/// Accepts tray connections on one pipe name.
pub struct Listener {
    name: String,
    sddl: String,
    session: u32,
    next: NamedPipeServer,
}

impl Listener {
    /// Creates the first instance of `name`. Fails with `PermissionDenied` (or `AccessDenied`)
    /// when the name already exists: another engine runs, or someone squatted it.
    pub fn bind(name: &str) -> io::Result<Self> {
        let sddl = sddl(&current_user_sid()?);
        let next = create(name, &sddl, true)?;
        Ok(Self {
            name: name.to_owned(),
            sddl,
            session: current_session()?,
            next,
        })
    }

    /// The next client of this user and this logon session. A client from another session is
    /// disconnected and skipped.
    pub async fn accept(&mut self) -> io::Result<NamedPipeServer> {
        loop {
            let connected = self.next.connect().await;
            // A fresh instance waits for the next client before this one is handed out.
            let conn = std::mem::replace(&mut self.next, create(&self.name, &self.sddl, false)?);
            connected?;
            if client_session(&conn).ok() == Some(self.session) {
                return Ok(conn);
            }
            let _ = conn.disconnect();
        }
    }
}

/// Opens `name` as the tray does, waiting while every instance is busy, and checks the server
/// is this user in this session, at Medium integrity or higher.
pub async fn connect(name: &str) -> io::Result<NamedPipeClient> {
    let client = loop {
        match ClientOptions::new().open(name) {
            Ok(c) => break c,
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => return Err(e),
        }
    };
    let owner = owner_sid(&client)?;
    let label = security_sddl(&client, LABEL_SECURITY_INFORMATION)?;
    let mut server = 0u32;
    // SAFETY: the handle is the open client end, valid for the call; `server` is a local u32.
    let ok = unsafe { GetNamedPipeServerSessionId(client.as_raw_handle(), &mut server) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if owner != current_user_sid()?
        || server != current_session()?
        || !label_at_least_medium(&label)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the pipe belongs to another user, session or a low-integrity process",
        ));
    }
    Ok(client)
}

fn create(name: &str, sddl: &str, first: bool) -> io::Result<NamedPipeServer> {
    let sd = LocalSd::from_sddl(sddl)?;
    let mut sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: 0,
    };
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first)
        .reject_remote_clients(true)
        .in_buffer_size(BUFFER)
        .out_buffer_size(BUFFER);
    // SAFETY: `sa` is a valid SECURITY_ATTRIBUTES whose descriptor `sd` is alive until the end
    // of this function; CreateNamedPipeW only reads it during the call.
    unsafe { opts.create_with_security_attributes_raw(name, (&raw mut sa).cast()) }
}

/// The logon session of this process.
fn current_session() -> io::Result<u32> {
    let mut id = 0u32;
    // SAFETY: plain call with this process's id and a local out parameter.
    if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut id) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(id)
}

fn client_session(conn: &NamedPipeServer) -> io::Result<u32> {
    let mut id = 0u32;
    // SAFETY: the handle is the connected server end, valid for the call; `id` is a local.
    if unsafe { GetNamedPipeClientSessionId(conn.as_raw_handle(), &mut id) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(id)
}

/// The user SID of this process's token, as `S-1-5-21-...`.
pub fn current_user_sid() -> io::Result<String> {
    let mut token: HANDLE = null_mut();
    // SAFETY: the current-process pseudo-handle is always valid; `token` is a local out
    // parameter, closed by `Owned` below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = Owned(token);
    let mut len = 0u32;
    // SAFETY: a size query: null buffer of length 0, `len` receives the size. It "fails" with
    // ERROR_INSUFFICIENT_BUFFER by design.
    unsafe { GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut len) };
    // u64 storage keeps TOKEN_USER (pointer-aligned) properly aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` holds at least `len` writable bytes.
    if unsafe { GetTokenInformation(token.0, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call above wrote a TOKEN_USER at the start of `buf`; its SID points into
    // `buf`, which outlives this use.
    let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    // SAFETY: `sid` points into `buf`, alive for the call.
    unsafe { sid_string(sid) }
}

/// The owner of a kernel object as `S-1-...`. Compared as this string, never as SDDL, which
/// abbreviates some accounts (the built-in Administrator is `LA`).
pub fn owner_sid(object: &impl AsRawHandle) -> io::Result<String> {
    let mut owner: PSID = null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `object` borrows an open handle for the call (READ_CONTROL: a pipe client opened
    // for reading has it); `owner` points into `sd`, which is LocalAlloc'd and freed by
    // `LocalSd` after the owner is converted.
    let err = unsafe {
        GetSecurityInfo(
            object.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        )
    };
    if err != 0 {
        return Err(io::Error::from_raw_os_error(err as i32));
    }
    let _sd = LocalSd(sd);
    // SAFETY: `owner` points into the descriptor kept alive by `_sd`.
    unsafe { sid_string(owner) }
}

/// # Safety
/// `sid` must point to a valid SID for the duration of the call.
unsafe fn sid_string(sid: PSID) -> io::Result<String> {
    let mut s = null_mut();
    // SAFETY: the caller guarantees `sid`; `s` receives a LocalAlloc'd string freed by
    // `take_wide`.
    if unsafe { ConvertSidToStringSidW(sid, &mut s) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `s` is the NUL-terminated LocalAlloc'd string from the call above.
    Ok(unsafe { take_wide(s) })
}

/// The parts `info` of a kernel object's security descriptor, as SDDL. The handle needs
/// `READ_CONTROL` (a pipe client opened for reading has it; so does reading the label).
fn security_sddl(
    object: &impl AsRawHandle,
    info: OBJECT_SECURITY_INFORMATION,
) -> io::Result<String> {
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `object` borrows an open handle for the call; only the descriptor out pointer is
    // requested (the others may be null); `sd` is LocalAlloc'd and freed by `LocalSd`.
    let err = unsafe {
        GetSecurityInfo(
            object.as_raw_handle(),
            SE_KERNEL_OBJECT,
            info,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        )
    };
    if err != 0 {
        return Err(io::Error::from_raw_os_error(err as i32));
    }
    let sd = LocalSd(sd);
    let mut s = null_mut();
    // SAFETY: `sd` is a valid descriptor (above); `s` receives a LocalAlloc'd string.
    let ok = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd.0,
            SDDL_REVISION_1,
            info,
            &mut s,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `s` is the NUL-terminated LocalAlloc'd string from the call above.
    Ok(unsafe { take_wide(s) })
}

/// Copies a NUL-terminated UTF-16 string and frees it with `LocalFree`.
///
/// # Safety
/// `p` must be a NUL-terminated string allocated with `LocalAlloc`, not used afterwards.
unsafe fn take_wide(p: *mut u16) -> String {
    let mut len = 0;
    // SAFETY: the caller guarantees a NUL terminator, so every read is inside the string.
    while unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` u16s were just read from `p`.
    let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) });
    // SAFETY: the caller hands over ownership of a LocalAlloc'd block.
    unsafe { LocalFree(p.cast()) };
    s
}

/// A security descriptor allocated by the system with `LocalAlloc`.
struct LocalSd(PSECURITY_DESCRIPTOR);

impl LocalSd {
    fn from_sddl(sddl: &str) -> io::Result<Self> {
        let wide: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
        let mut sd = null_mut();
        // SAFETY: `wide` is NUL-terminated and alive for the call; `sd` receives a LocalAlloc'd
        // descriptor owned by the returned value.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(sd))
    }
}

impl Drop for LocalSd {
    fn drop(&mut self) {
        // SAFETY: the pointer came from a LocalAlloc'ing API and is freed once, here.
        unsafe { LocalFree(self.0) };
    }
}

/// A kernel handle closed on drop.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: a handle this module opened, closed once, here.
        unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, LABEL_SECURITY_INFORMATION};

    fn name(tag: &str) -> String {
        format!(r"\\.\pipe\vetro-ipc-test-{tag}-{}", std::process::id())
    }

    #[test]
    fn descriptor_is_owner_only_and_protected() {
        assert_eq!(
            sddl("S-1-5-21-1-2-3-1001"),
            "O:S-1-5-21-1-2-3-1001D:P(A;;GA;;;S-1-5-21-1-2-3-1001)S:(ML;;NWNR;;;ME)"
        );
        let sid = current_user_sid().unwrap();
        assert!(sid.starts_with("S-1-5-"), "{sid}");
        // The system accepts it as written.
        LocalSd::from_sddl(&sddl(&sid)).unwrap();
    }

    #[test]
    fn only_medium_or_higher_labels_pass() {
        for ok in [
            "S:(ML;;NWNR;;;ME)",
            "S:(ML;;NW;;;HI)",
            "S:(ML;;NW;;;SI)",
            "S:(ML;;NW;;;MP)",
            "S:(ML;;NW;;;S-1-16-8192)",
            "O:LAD:P(A;;FA;;;LA)S:(ML;;NWNR;;;ME)",
        ] {
            assert!(label_at_least_medium(ok), "{ok}");
        }
        for bad in [
            "",
            "S:",
            "S:(ML;;NW;;;LW)",
            "S:(ML;;NW;;;S-1-16-4096)",
            "S:(ML;;NW;;;S-1-16-0)",
            "S:(ML;;NW;;;S-1-16-x)",
            "S:(ML;;NW;;ME)",
            "S:(AU;;FA;;;ME)",
            "S:(ML;IO;NW;;;ME)",
            "S:AI(ML;OICIIO;NWNR;;;HI)",
            "S:(ML;ID;NW;;;ME)",
            "S:(ML;ZZ;NW;;;ME)",
            "S:(ML; ;NW;;;ME)",
        ] {
            assert!(!label_at_least_medium(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn same_user_client_connects_and_the_pipe_is_locked_down() {
        let n = name("connect");
        let mut l = Listener::bind(&n).unwrap();
        // First-instance flag: a second server on the same name is refused.
        assert!(Listener::bind(&n).is_err());

        let server = tokio::spawn(async move {
            let mut c = l.accept().await.unwrap();
            let mut b = [0u8; 4];
            c.read_exact(&mut b).await.unwrap();
            c.write_all(&b).await.unwrap();
            l
        });
        let mut c = connect(&n).await.unwrap();
        c.write_all(b"ping").await.unwrap();
        let mut b = [0u8; 4];
        c.read_exact(&mut b).await.unwrap();
        assert_eq!(&b, b"ping");

        // What the kernel stored: our owner, a protected DACL with one entry (generic all,
        // mapped to file all) for that same account, and the Medium no-write-up/no-read-up
        // label. SDDL may write the account as an alias (`LA` for the built-in Administrator),
        // so the owner is checked as a SID.
        assert_eq!(owner_sid(&c).unwrap(), current_user_sid().unwrap());
        let parts =
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
        let got = security_sddl(&c, parts).unwrap();
        let who = got
            .strip_prefix("O:")
            .and_then(|r| r.split_once("D:"))
            .map(|(o, _)| o)
            .unwrap_or_else(|| panic!("{got}"));
        let (owner_dacl, sacl) = got.split_once("S:").unwrap_or_else(|| panic!("{got}"));
        assert_eq!(owner_dacl, format!("O:{who}D:P(A;;FA;;;{who})"));
        // The kernel may add SACL control flags (it stores `AI`); the one ACE is the label.
        let flags = sacl
            .strip_suffix("(ML;;NWNR;;;ME)")
            .unwrap_or_else(|| panic!("{got}"));
        assert!(flags.chars().all(|c| c.is_ascii_uppercase()), "{got}");
        assert!(label_at_least_medium(&got));

        // The listener keeps serving after a client went away.
        drop(c);
        let mut l = server.await.unwrap();
        let next = tokio::spawn(async move { l.accept().await.map(drop) });
        drop(connect(&n).await.unwrap());
        next.await.unwrap().unwrap();
    }
}
