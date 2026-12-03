//! Local socket naming and client-side connect, shared with the UI.

use std::io;
use std::path::{Path, PathBuf};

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

pub fn to_name(name: &str) -> io::Result<Name<'static>> {
    if GenericNamespaced::is_supported() {
        name.to_string().to_ns_name::<GenericNamespaced>()
    } else {
        std::env::temp_dir().join(format!("{name}.sock")).to_fs_name::<GenericFilePath>()
    }
}

/// Filesystem path of the socket file for `name`, or `None` when the name is not a file
/// (abstract namespace on Linux/Android, named pipe on Windows).
pub fn socket_file_path(name: &str) -> Option<PathBuf> {
    // interprocess maps `GenericNamespaced` to a hard-coded `/tmp/` on other Unices
    // (os/unix/uds_local_socket.rs `tmpdir`), not to `std::env::temp_dir()`.
    socket_file_path_with(
        name,
        GenericNamespaced::is_supported(),
        cfg!(any(target_os = "linux", target_os = "android", windows)),
        Path::new("/tmp"),
    )
}

/// Pure core of [`socket_file_path`]: the platform facts are parameters.
/// `tmp_dir` is the directory for namespaced names emulated as files (`/tmp`) when
/// namespaced names are supported, otherwise the directory of the `<name>.sock` fallback.
fn socket_file_path_with(name: &str, namespaced_supported: bool, abstract_ns: bool, tmp_dir: &Path) -> Option<PathBuf> {
    match (namespaced_supported, abstract_ns) {
        (true, true) => None,
        (true, false) => Some(tmp_dir.join(name)),
        (false, _) => Some(tmp_dir.join(format!("{name}.sock"))),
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

    let Some(path) = socket_file_path(name) else {
        return Err(in_use);
    };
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

    #[test]
    fn macos_style_namespaced_name_is_a_file_in_tmp() {
        let tmp = Path::new("/tmp");
        assert_eq!(socket_file_path_with("sich-daemon-ui", true, false, tmp), Some(PathBuf::from("/tmp/sich-daemon-ui")));
    }

    #[test]
    fn abstract_namespace_has_no_file() {
        assert_eq!(socket_file_path_with("sich-daemon", true, true, Path::new("/tmp")), None);
    }

    #[test]
    fn non_namespaced_name_is_a_sock_file_in_temp_dir() {
        let dir = Path::new("/var/x");
        assert_eq!(socket_file_path_with("n", false, false, dir), Some(PathBuf::from("/var/x/n.sock")));
        assert_eq!(socket_file_path_with("n", false, true, dir), Some(PathBuf::from("/var/x/n.sock")));
    }

    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    fn unique_name(tag: &str) -> String {
        format!("sich-ipc-test-{tag}-{}", std::process::id())
    }

    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    #[tokio::test]
    async fn stale_socket_file_is_reclaimed_on_bind() {
        let name = unique_name("stale");
        let path = socket_file_path(&name).expect("file socket");
        // std does not unlink the file on drop, which leaves a dead socket behind.
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        let result = bind_tokio(&name);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}.lock", path.display()));
        assert!(result.is_ok(), "stale socket was not reclaimed: {:?}", result.err());
    }

    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    #[tokio::test]
    async fn live_socket_is_not_reclaimed() {
        let name = unique_name("live");
        let live = bind_tokio(&name).unwrap();
        let second = bind_tokio(&name);
        assert_eq!(second.err().map(|e| e.kind()), Some(io::ErrorKind::AddrInUse));
        drop(live);
        if let Some(path) = socket_file_path(&name) {
            let _ = std::fs::remove_file(format!("{}.lock", path.display()));
            let _ = std::fs::remove_file(path);
        }
    }
}
