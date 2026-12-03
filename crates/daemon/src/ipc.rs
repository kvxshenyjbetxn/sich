//! Local socket naming and client-side connect, shared with the UI.

use std::io;

use interprocess::local_socket::tokio::{Listener, Stream, prelude::*};
use interprocess::local_socket::{GenericFilePath, GenericNamespaced, ListenerOptions, Name};

pub const DEFAULT_SOCKET_NAME: &str = "sich-daemon";

/// Socket name: env `SICH_SOCKET` if set, else `sich-daemon`.
pub fn socket_name_from_env() -> String {
    std::env::var("SICH_SOCKET")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_SOCKET_NAME.to_string())
}

pub(crate) fn to_name(name: &str) -> io::Result<Name<'static>> {
    if GenericNamespaced::is_supported() {
        name.to_string().to_ns_name::<GenericNamespaced>()
    } else {
        std::env::temp_dir().join(format!("{name}.sock")).to_fs_name::<GenericFilePath>()
    }
}

/// Connects to a running daemon.
pub async fn connect(name: &str) -> io::Result<Stream> {
    Stream::connect(to_name(name)?).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) enum StaleAction {
    /// A live server owns the socket (or we cannot tell): report `AddrInUse`.
    KeepInUse,
    /// Nobody listens on the leftover socket file: delete it and bind again.
    RemoveAndRetry,
}

/// Decides from the result of probing an existing socket file (`None` = connected).
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn stale_socket_action(connect_err: Option<io::ErrorKind>) -> StaleAction {
    match connect_err {
        Some(io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound) => StaleAction::RemoveAndRetry,
        _ => StaleAction::KeepInUse,
    }
}

fn create(name: &str) -> io::Result<Listener> {
    ListenerOptions::new().name(to_name(name)?).create_tokio()
}

/// Binds the local socket `name`. Where sockets are files (macOS), a file left behind by a
/// crashed process is reclaimed instead of failing with `AddrInUse` forever.
pub fn bind_tokio(name: &str) -> io::Result<Listener> {
    match create(name) {
        Err(err) if err.kind() == io::ErrorKind::AddrInUse => reclaim_stale(name, err),
        result => result,
    }
}

#[cfg(unix)]
fn reclaim_stale(name: &str, in_use: io::Error) -> io::Result<Listener> {
    use std::os::unix::net::UnixStream;

    if GenericNamespaced::is_supported() {
        return Err(in_use);
    }
    let path = std::env::temp_dir().join(format!("{name}.sock"));
    let mut lock_path = path.clone().into_os_string();
    lock_path.push(".lock");
    // Serializes starters so one cannot delete the fresh socket another just bound.
    let Ok(lock) = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&lock_path) else {
        return Err(in_use);
    };
    if lock.lock().is_err() {
        return Err(in_use);
    }
    let probe = UnixStream::connect(&path).err().map(|e| e.kind());
    match stale_socket_action(probe) {
        StaleAction::KeepInUse => Err(in_use),
        StaleAction::RemoveAndRetry => {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return Err(in_use),
            }
            create(name)
        }
    }
}

#[cfg(not(unix))]
fn reclaim_stale(_name: &str, in_use: io::Error) -> io::Result<Listener> {
    Err(in_use)
}

#[cfg(test)]
mod tests {
    use super::*;
    use io::ErrorKind::*;

    #[test]
    fn live_server_is_kept() {
        assert_eq!(stale_socket_action(None), StaleAction::KeepInUse);
    }

    #[test]
    fn dead_socket_file_is_reclaimed() {
        assert_eq!(stale_socket_action(Some(ConnectionRefused)), StaleAction::RemoveAndRetry);
        assert_eq!(stale_socket_action(Some(NotFound)), StaleAction::RemoveAndRetry);
    }

    #[test]
    fn unknown_errors_never_delete() {
        for kind in [PermissionDenied, TimedOut, WouldBlock, Other, InvalidInput] {
            assert_eq!(stale_socket_action(Some(kind)), StaleAction::KeepInUse);
        }
    }
}
