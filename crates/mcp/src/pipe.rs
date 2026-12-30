//! The local channel between the relay and the window: a named pipe on
//! Windows, a Unix socket elsewhere. Only the current user can open it, and
//! there is no network port. Everything platform-specific lives here.

use std::io;
use std::path::Path;

/// Where the window listens. The name is derived from the user and the data
/// folder, so a test window and the real one do not meet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    address: String,
}

/// Why the relay could not reach the window.
#[derive(Debug)]
pub(crate) enum ConnectError {
    /// Nobody listens: the window is not running.
    NotRunning,
    /// Somebody listens, but it is not this user's process.
    Untrusted,
    Io(io::Error),
}

impl From<io::Error> for ConnectError {
    fn from(error: io::Error) -> Self {
        ConnectError::Io(error)
    }
}

/// FNV-1a: stable between builds, unlike the standard hasher.
fn tag(dir: &Path) -> String {
    let text = dir.to_string_lossy().replace('\\', "/");
    let text = text.trim_end_matches('/');
    let text = match cfg!(windows) {
        true => text.to_lowercase(),
        false => text.to_string(),
    };
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in text.bytes() {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

impl Endpoint {
    /// The channel of the window that uses the default data folder, or the
    /// one named by `BOXFISH_DATA_DIR`. The relay and the window both call this.
    pub fn for_current_user() -> io::Result<Self> {
        let dir = std::env::var_os("BOXFISH_DATA_DIR").filter(|dir| !dir.is_empty());
        Self::new(dir.as_deref().map(Path::new))
    }

    /// The channel of a window that keeps its data in `dir`.
    pub fn for_data_dir(dir: &Path) -> io::Result<Self> {
        Self::new(Some(dir))
    }

    fn new(dir: Option<&Path>) -> io::Result<Self> {
        let suffix = dir.map(|dir| format!("-{}", tag(dir))).unwrap_or_default();
        Ok(Self {
            address: sys::address(&suffix)?,
        })
    }

    /// The pipe name or socket path, for diagnostics.
    pub fn address(&self) -> &str {
        &self.address
    }
}

pub(crate) use sys::{Listener, connect};

#[cfg(windows)]
mod sys {
    use super::{ConnectError, Endpoint};
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::{AsRawHandle, RawHandle};
    use std::ptr::null_mut;
    use std::time::Duration;
    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    const ERROR_PIPE_BUSY: i32 = 231;
    /// The server may learn who the client is, but cannot act as the client.
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
    /// Pipes made by an elevated process belong to this group.
    const ADMINISTRATORS: &str = "S-1-5-32-544";

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn sid_text(sid: PSID) -> io::Result<String> {
        let mut text: *mut u16 = null_mut();
        // SAFETY: `sid` is a valid SID; on success `text` is a NUL-terminated
        // string that we free with LocalFree.
        unsafe {
            if ConvertSidToStringSidW(sid, &mut text) == 0 {
                return Err(io::Error::last_os_error());
            }
            let len = (0..).take_while(|at| *text.add(*at) != 0).count();
            let out = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            Ok(out)
        }
    }

    /// SID of the user this process runs as.
    pub(super) fn user_sid() -> io::Result<String> {
        // SAFETY: plain Win32 calls; the buffer is as large as the system
        // asked for and aligned for TOKEN_USER; the token handle is closed.
        unsafe {
            let mut token: HANDLE = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut size = 0u32;
            GetTokenInformation(token, TokenUser, null_mut(), 0, &mut size);
            let mut buffer = vec![0u64; (size as usize).div_ceil(8).max(1)];
            let read = GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                size,
                &mut size,
            );
            let error = io::Error::last_os_error();
            CloseHandle(token);
            if read == 0 {
                return Err(error);
            }
            let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
            sid_text(user.User.Sid)
        }
    }

    pub(super) fn address(suffix: &str) -> io::Result<String> {
        Ok(format!(r"\\.\pipe\boxfish-mcp-{}{suffix}", user_sid()?))
    }

    /// A security descriptor allocated by the system.
    struct Descriptor(PSECURITY_DESCRIPTOR);

    // SAFETY: the block is never changed after creation.
    unsafe impl Send for Descriptor {}
    unsafe impl Sync for Descriptor {}

    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: allocated by the system with LocalAlloc.
            unsafe { LocalFree(self.0) };
        }
    }

    /// Full access for one user and nobody else, inherited from nothing.
    fn only_user(sid: &str) -> io::Result<Descriptor> {
        let sddl = wide(&format!("D:P(A;;GA;;;{sid})"));
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `sddl` is NUL-terminated; the result is freed by `Descriptor`.
        let made = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        };
        match made {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(Descriptor(descriptor)),
        }
    }

    fn owner_of(handle: RawHandle) -> io::Result<String> {
        let mut owner: PSID = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `handle` is an open pipe; `owner` points into `descriptor`,
        // which is freed after the SID is copied out as text.
        unsafe {
            let status = GetSecurityInfo(
                handle.cast(),
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            );
            if status != 0 {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            let text = sid_text(owner);
            LocalFree(descriptor);
            text
        }
    }

    pub(crate) struct Listener {
        name: String,
        access: Descriptor,
        next: NamedPipeServer,
    }

    fn instance(name: &str, access: &Descriptor, first: bool) -> io::Result<NamedPipeServer> {
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: access.0,
            bInheritHandle: 0,
        };
        // SAFETY: `attributes` is a valid SECURITY_ATTRIBUTES for the call.
        unsafe {
            ServerOptions::new()
                // Fails when the name is already taken, by a second window
                // or by a process that wants to pose as Boxfish.
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                .create_with_security_attributes_raw(name, (&raw mut attributes).cast::<c_void>())
        }
    }

    impl Listener {
        /// Must be called inside a tokio runtime.
        pub(crate) fn bind(endpoint: &Endpoint) -> io::Result<Self> {
            let access = only_user(&user_sid()?)?;
            let name = endpoint.address.clone();
            let next = instance(&name, &access, true)?;
            Ok(Self { name, access, next })
        }

        pub(crate) async fn accept(&mut self) -> io::Result<NamedPipeServer> {
            let connected = self.next.connect().await;
            // The used instance is replaced whether or not it connected.
            let fresh = instance(&self.name, &self.access, false)?;
            let stream = std::mem::replace(&mut self.next, fresh);
            connected.map(|()| stream)
        }
    }

    pub(crate) async fn connect(endpoint: &Endpoint) -> Result<NamedPipeClient, ConnectError> {
        let mine = user_sid()?;
        let mut busy = None;
        for _ in 0..40 {
            let opened = ClientOptions::new()
                .security_qos_flags(SECURITY_IDENTIFICATION)
                .open(&endpoint.address);
            match opened {
                Ok(client) => {
                    // The pipe must belong to this user: a foreign process
                    // that took the name would read everything the agent sends.
                    let owner = owner_of(client.as_raw_handle())?;
                    return match owner == mine || owner == ADMINISTRATORS {
                        true => Ok(client),
                        false => Err(ConnectError::Untrusted),
                    };
                }
                Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    busy = Some(error);
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Err(ConnectError::NotRunning);
                }
                Err(error) => return Err(ConnectError::Io(error)),
            }
        }
        Err(ConnectError::Io(busy.unwrap_or_else(|| {
            io::Error::other("the pipe stayed busy")
        })))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
        use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;

        fn dacl_of(handle: RawHandle) -> String {
            let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
            let mut text: *mut u16 = null_mut();
            // SAFETY: as in `owner_of`; both blocks are freed.
            unsafe {
                let status = GetSecurityInfo(
                    handle.cast(),
                    SE_KERNEL_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    &mut descriptor,
                );
                assert_eq!(status, 0);
                let made = ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    descriptor,
                    SDDL_REVISION_1,
                    DACL_SECURITY_INFORMATION,
                    &mut text,
                    null_mut(),
                );
                assert_ne!(made, 0);
                let len = (0..).take_while(|at| *text.add(*at) != 0).count();
                let out = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
                LocalFree(text.cast());
                LocalFree(descriptor);
                out
            }
        }

        fn endpoint(name: &str) -> (tempfile::TempDir, Endpoint) {
            let dir = tempfile::Builder::new().prefix(name).tempdir().unwrap();
            let endpoint = Endpoint::for_data_dir(dir.path()).unwrap();
            (dir, endpoint)
        }

        #[tokio::test]
        async fn only_the_current_user_is_in_the_access_list() {
            let (_dir, endpoint) = endpoint("boxfish-acl");
            let mut listener = Listener::bind(&endpoint).unwrap();
            let sid = user_sid().unwrap();
            assert!(endpoint.address().contains(&sid));

            let accepting = tokio::spawn(async move {
                let first = listener.accept().await.unwrap();
                (listener, first)
            });
            let client = connect(&endpoint).await.unwrap();
            let (listener, server) = accepting.await.unwrap();

            // One entry: full access for this user. "P" = nothing inherited.
            // The system spells "generic all" as "FA" once applied to a pipe.
            let expected = format!("D:P(A;;FA;;;{sid})");
            assert_eq!(dacl_of(server.as_raw_handle()), expected);
            assert_eq!(dacl_of(client.as_raw_handle()), expected);
            // Instances made later carry the same list.
            assert_eq!(dacl_of(listener.next.as_raw_handle()), expected);
            assert_eq!(owner_of(client.as_raw_handle()).unwrap(), sid);
        }

        #[tokio::test]
        async fn a_taken_name_is_refused() {
            let (_dir, endpoint) = endpoint("boxfish-taken");
            let _first = Listener::bind(&endpoint).unwrap();
            let second = Listener::bind(&endpoint).err().unwrap();
            assert_eq!(second.kind(), io::ErrorKind::PermissionDenied);
        }

        #[tokio::test]
        async fn nobody_listening_means_not_running() {
            let (_dir, endpoint) = endpoint("boxfish-nobody");
            assert!(matches!(
                connect(&endpoint).await,
                Err(ConnectError::NotRunning)
            ));
        }

        #[test]
        fn data_folders_get_their_own_channel() {
            let one = Endpoint::for_data_dir(std::path::Path::new(r"C:\Data\One")).unwrap();
            let same = Endpoint::for_data_dir(std::path::Path::new("c:/data/one/")).unwrap();
            let other = Endpoint::for_data_dir(std::path::Path::new(r"C:\Data\Two")).unwrap();
            assert_eq!(one, same);
            assert_ne!(one, other);
        }
    }
}

#[cfg(unix)]
mod sys {
    use super::{ConnectError, Endpoint};
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::path::PathBuf;
    use tokio::net::{UnixListener, UnixStream};

    fn uid() -> u32 {
        // SAFETY: always succeeds and touches no memory.
        unsafe { libc::geteuid() }
    }

    /// A folder only this user can enter.
    fn folder() -> PathBuf {
        match std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()) {
            Some(dir) => PathBuf::from(dir).join("boxfish"),
            None => std::env::temp_dir().join(format!("boxfish-{}", uid())),
        }
    }

    pub(super) fn address(suffix: &str) -> io::Result<String> {
        let path = folder().join(format!("mcp{suffix}.sock"));
        Ok(path.to_string_lossy().into_owned())
    }

    fn same_user(stream: &UnixStream) -> bool {
        stream.peer_cred().is_ok_and(|peer| peer.uid() == uid())
    }

    pub(crate) struct Listener {
        inner: UnixListener,
        path: PathBuf,
    }

    impl Listener {
        /// Must be called inside a tokio runtime.
        pub(crate) fn bind(endpoint: &Endpoint) -> io::Result<Self> {
            let path = PathBuf::from(&endpoint.address);
            if let Some(dir) = path.parent() {
                let made = std::fs::DirBuilder::new().mode(0o700).create(dir);
                if let Err(error) = made
                    && error.kind() != io::ErrorKind::AlreadyExists
                {
                    return Err(error);
                }
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
            }
            // A socket file may be left by a window that crashed.
            if std::os::unix::net::UnixStream::connect(&path).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "another Boxfish window already listens",
                ));
            }
            let _ = std::fs::remove_file(&path);
            let inner = UnixListener::bind(&path)?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            Ok(Self { inner, path })
        }

        pub(crate) async fn accept(&mut self) -> io::Result<UnixStream> {
            loop {
                let (stream, _) = self.inner.accept().await?;
                if same_user(&stream) {
                    return Ok(stream);
                }
            }
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    pub(crate) async fn connect(endpoint: &Endpoint) -> Result<UnixStream, ConnectError> {
        match UnixStream::connect(&endpoint.address).await {
            Ok(stream) if same_user(&stream) => Ok(stream),
            Ok(_) => Err(ConnectError::Untrusted),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                Err(ConnectError::NotRunning)
            }
            Err(error) => Err(ConnectError::Io(error)),
        }
    }
}
