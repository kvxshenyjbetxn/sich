//! Socket files left behind by a crashed process must not block a new daemon (macOS: sockets
//! are files in the temp dir). Linux/Windows use namespaced sockets, so these tests skip there.
#![cfg(unix)]

use std::os::unix::net::UnixListener;
use std::time::Duration;

use interprocess::local_socket::{GenericNamespaced, NameType};
use tokio::time::timeout;

fn isolate_config(dir: &std::path::Path) {
    // SAFETY: only affects this test binary; daemons of both tests use throwaway sub-dirs.
    unsafe {
        std::env::set_var("SICH_CONFIG_DIR", dir.join("config"));
        std::env::set_var("SICH_DATA_DIR", dir.join("data"));
        std::env::set_var("SICH_WORKTREE_ROOT", dir.join("worktrees"));
    }
}

async fn wait_connect(name: &str) -> bool {
    for _ in 0..100 {
        if sich_daemon::connect(name).await.is_ok() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_socket_file_is_reclaimed() {
    if GenericNamespaced::is_supported() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    isolate_config(dir.path());
    // An absolute name makes the socket `<dir>/stale.sock`.
    let name = dir.path().join("stale").to_string_lossy().into_owned();
    let path = format!("{name}.sock");
    drop(UnixListener::bind(&path).unwrap()); // std does not unlink: a stale file remains
    assert!(std::path::Path::new(&path).exists());

    let daemon = tokio::spawn({
        let name = name.clone();
        async move { sich_daemon::run(&name).await }
    });
    assert!(wait_connect(&name).await, "daemon must bind over the stale socket file");
    daemon.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_socket_is_not_stolen() {
    if GenericNamespaced::is_supported() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    isolate_config(dir.path());
    let name = dir.path().join("live").to_string_lossy().into_owned();
    let path = format!("{name}.sock");
    let live = UnixListener::bind(&path).unwrap();

    let result = timeout(Duration::from_secs(5), sich_daemon::run(&name)).await.expect("run returns quickly");
    assert!(result.is_err(), "must not start over a live listener");
    assert!(std::path::Path::new(&path).exists(), "live socket file must remain");
    // The original listener still accepts connections.
    let _client = std::os::unix::net::UnixStream::connect(&path).unwrap();
    assert!(live.accept().is_ok());
}
