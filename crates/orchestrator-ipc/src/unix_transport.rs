use crate::transport::{IpcStream, TransportError};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(unix)]
pub(crate) struct Listener {
    listener: UnixListener,
    path: PathBuf,
    identity: Identity,
}

#[cfg(unix)]
#[derive(Clone, Copy, Eq, PartialEq)]
struct Identity {
    dev: u64,
    ino: u64,
    uid: u32,
}

#[cfg(unix)]
impl Identity {
    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            uid: metadata.uid(),
        }
    }
}

#[cfg(unix)]
impl Listener {
    pub(crate) fn prepare(data_dir: &Path) -> Result<(), TransportError> {
        prepare_socket_path(data_dir).map(|_| ())
    }

    pub(crate) fn bind(data_dir: &Path) -> Result<Self, TransportError> {
        let (path, owner) = prepare_socket_path(data_dir)?;
        let listener = UnixListener::bind(&path).map_err(|error| {
            if error.kind() == io::ErrorKind::AddrInUse {
                TransportError::AlreadyRunning
            } else {
                error.into()
            }
        })?;
        let initial = fs::symlink_metadata(&path)?;
        let owned = Self {
            listener,
            path,
            identity: Identity::of(&initial),
        };
        if !initial.file_type().is_socket() || initial.uid() != owner {
            return Err(TransportError::UnsafePath);
        }
        fs::set_permissions(&owned.path, fs::Permissions::from_mode(0o600))?;
        let metadata = fs::symlink_metadata(&owned.path)?;
        if !metadata.file_type().is_socket()
            || metadata.uid() != owner
            || metadata.mode() & 0o777 != 0o600
        {
            return Err(TransportError::UnsafePath);
        }
        Ok(owned)
    }

    pub(crate) fn accept(&mut self) -> Result<Box<dyn IpcStream>, TransportError> {
        let (stream, _) = self.listener.accept().map_err(report_transient)?;
        stream.set_nonblocking(false)?;
        Ok(Box::new(stream))
    }

    pub(crate) fn set_nonblocking(&self, enabled: bool) -> Result<(), TransportError> {
        self.listener.set_nonblocking(enabled).map_err(Into::into)
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
const ENOBUFS: i32 = 105;
#[cfg(target_os = "macos")]
const ENOBUFS: i32 = 55;
#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
const ENOBUFS: i32 = -1; // unknown errno on this target: stays fatal

/// Accept failures that describe the connection or a momentary resource
/// shortage, not the listener. EMFILE/ENFILE/ENOBUFS have no stable
/// `ErrorKind`, so they are matched by errno. Anything else (EBADF, EINVAL,
/// ENOTSOCK, ...) means the listener is unusable and stays fatal.
#[cfg(unix)]
fn report_transient(error: io::Error) -> TransportError {
    const ENFILE: i32 = 23;
    const EMFILE: i32 = 24;
    let transient = matches!(
        error.kind(),
        io::ErrorKind::ConnectionAborted | io::ErrorKind::Interrupted | io::ErrorKind::OutOfMemory
    ) || matches!(error.raw_os_error(), Some(ENFILE | EMFILE | ENOBUFS));
    if !transient {
        return error.into();
    }
    eprintln!("orchestrator-ipc: accept failed, retrying: {error}");
    // The server polls on WouldBlock with a short sleep, which also keeps a
    // still-queued connection from spinning the loop while descriptors are out.
    TransportError::Io(io::ErrorKind::WouldBlock)
}

// Usable bytes of sun_path, less the NUL terminator: 107 on Linux (108 bytes), 103 on macOS and the BSDs (104 bytes).
#[cfg(target_os = "linux")]
const SOCKET_PATH_LIMIT: usize = 107;
#[cfg(not(target_os = "linux"))]
const SOCKET_PATH_LIMIT: usize = 103;

/// Refuses a socket path longer than `limit` bytes before anything binds or connects to it.
/// Only the lengths are reported: the path can name the user's folders.
#[cfg(unix)]
fn check_socket_path_len(len: usize, limit: usize) -> Result<(), TransportError> {
    if len > limit {
        return Err(TransportError::SocketPathTooLong { len, limit });
    }
    Ok(())
}

/// The daemon's socket, `<data_dir>/ipc/daemon.sock`, refused when the platform cannot hold its path.
#[cfg(unix)]
fn daemon_socket_path(data_dir: &Path) -> Result<PathBuf, TransportError> {
    let path = data_dir.join("ipc").join("daemon.sock");
    check_socket_path_len(path.as_os_str().as_encoded_bytes().len(), SOCKET_PATH_LIMIT)?;
    Ok(path)
}

/// Refuses a data directory whose socket path the platform cannot hold. Callers run this before
/// any token read or connect, so a missing token cannot hide the cause.
#[cfg(unix)]
pub(crate) fn check_endpoint(data_dir: &Path) -> Result<(), TransportError> {
    daemon_socket_path(data_dir).map(|_| ())
}

#[cfg(unix)]
fn prepare_socket_path(data_dir: &Path) -> Result<(PathBuf, u32), TransportError> {
    let owner = fs::metadata(data_dir)?.uid();
    let dir = data_dir.join("ipc");
    match fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_dir() && meta.uid() == owner => {
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(_) => return Err(TransportError::UnsafePath),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700).create(&dir)?;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        }
        Err(error) => return Err(error.into()),
    }
    let directory = fs::symlink_metadata(&dir)?;
    if !directory.file_type().is_dir()
        || directory.uid() != owner
        || directory.mode() & 0o777 != 0o700
    {
        return Err(TransportError::UnsafePath);
    }
    let path = daemon_socket_path(data_dir)?;
    if fs::symlink_metadata(&path).is_ok() {
        reclaim_stale(&path, owner)?;
    }
    Ok((path, owner))
}

#[cfg(unix)]
impl Drop for Listener {
    fn drop(&mut self) {
        if let Ok(meta) = fs::symlink_metadata(&self.path) {
            if meta.file_type().is_socket() && Identity::of(&meta) == self.identity {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

#[cfg(unix)]
fn reclaim_stale(path: &Path, owner: u32) -> Result<(), TransportError> {
    let observed = fs::symlink_metadata(path).map_err(TransportError::from)?;
    if !observed.file_type().is_socket() || observed.uid() != owner {
        return Err(TransportError::UnsafePath);
    }
    match UnixStream::connect(path) {
        Ok(_) => return Err(TransportError::AlreadyRunning),
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(TransportError::UnsafePath);
        }
        Err(error) => return Err(error.into()),
    }
    let current = fs::symlink_metadata(path)?;
    if !current.file_type().is_socket() || Identity::of(&current) != Identity::of(&observed) {
        return Err(TransportError::UnsafePath);
    }
    fs::remove_file(path)?;
    Ok(())
}

#[cfg(unix)]
pub(crate) fn set_timeouts(
    stream: &std::os::unix::net::UnixStream,
    timeout: Duration,
) -> io::Result<()> {
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))
}

#[cfg(unix)]
impl IpcStream for UnixStream {
    fn set_timeouts(&mut self, timeout: Duration) -> io::Result<()> {
        set_timeouts(self, timeout)
    }
}

#[cfg(unix)]
pub(crate) fn connect(data_dir: &Path) -> Result<Box<dyn IpcStream>, TransportError> {
    let path = daemon_socket_path(data_dir)?;
    Ok(Box::new(UnixStream::connect(path)?))
}

/// A refused or missing socket already fails at once on Unix.
#[cfg(unix)]
pub(crate) fn connect_fail_fast(data_dir: &Path) -> Result<Box<dyn IpcStream>, TransportError> {
    connect(data_dir)
}

#[cfg(unix)]
pub(crate) fn create_private_file(path: &Path) -> Result<(File, fs::Metadata), TransportError> {
    let file = OpenOptions::new()
        .write(true)
        .read(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    let metadata = file.metadata()?;
    Ok((file, metadata))
}

#[cfg(unix)]
pub(crate) fn random_token() -> Result<[u8; 32], TransportError> {
    let mut token = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut token)?;
    Ok(token)
}

#[cfg(test)]
#[path = "timeout_tests.rs"]
mod tests;

#[cfg(test)]
mod socket_path_tests {
    use super::*;

    #[test]
    fn a_path_exactly_at_the_limit_passes() {
        assert!(check_socket_path_len(103, 103).is_ok());
        assert!(check_socket_path_len(107, 107).is_ok());
    }

    #[test]
    fn one_byte_over_the_limit_fails_with_a_message_naming_both_numbers() {
        let error = check_socket_path_len(104, 103).unwrap_err();
        let TransportError::SocketPathTooLong { len, limit } = error else {
            panic!("expected the socket path error, got {error}");
        };
        assert_eq!((len, limit), (104, 103));
        assert_eq!(
            error.to_string(),
            "daemon socket path is 104 bytes; this platform allows at most 103. Use a shorter data directory."
        );
    }

    #[test]
    fn zero_length_is_checked_like_any_other() {
        assert!(check_socket_path_len(0, 103).is_ok());
    }

    #[test]
    fn the_connect_path_checks_the_same_limit_as_the_listener() {
        let at_limit = format!("/{}", "d".repeat(SOCKET_PATH_LIMIT - 17));
        assert!(daemon_socket_path(Path::new(&at_limit)).is_ok());
        let over = format!("/{}", "d".repeat(SOCKET_PATH_LIMIT - 16));
        let error = daemon_socket_path(Path::new(&over)).unwrap_err();
        let TransportError::SocketPathTooLong { len, limit } = error else {
            panic!("expected the socket path error, got {error}");
        };
        assert_eq!((len, limit), (SOCKET_PATH_LIMIT + 1, SOCKET_PATH_LIMIT));
    }

    #[test]
    fn a_missing_token_does_not_hide_an_overlong_socket_path() {
        let dir = format!("/{}", "d".repeat(SOCKET_PATH_LIMIT - 16));
        let client_refusal = crate::Client::connect(&dir).err();
        assert!(matches!(
            client_refusal,
            Some(crate::IpcError::SocketPathTooLong { .. })
        ));
        let relay_refusal = crate::Relay::open(&dir, &[crate::Capability::Events], |_| {}).err();
        assert!(matches!(
            relay_refusal,
            Some(crate::RelayError::SocketPathTooLong { .. })
        ));
    }
}
