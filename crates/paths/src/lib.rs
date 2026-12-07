//! Where Sich keeps its persistent files, shared by every crate and process kind.
//!
//! On Windows Sich is portable: everything lives in `<exe_dir>\sich\` next to the user-facing
//! executable. macOS keeps the standard `dirs` locations. Callers keep appending `.join("sich")`
//! to [`config_base`] / [`data_base`]; in portable mode both bases are the exe dir, so config
//! and data merge into one `sich` folder (their file names do not collide).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Env var carrying the user-facing exe path from the launcher to relocated copies.
pub const LAUNCHER_ENV: &str = "SICH_LAUNCHER_EXE";

const DEFAULT_SOCKET_BASE: &str = "sich-daemon";

/// Portable mode applies everywhere except macOS.
pub fn portable_enabled(mac: bool) -> bool {
    !mac
}

fn same_name(a: &std::ffi::OsStr, b: &str, windows: bool) -> bool {
    let a = a.to_string_lossy();
    if windows { a.eq_ignore_ascii_case(b) } else { a == b }
}

/// The portable root (the folder holding the user-facing exe and its `sich` data folder) for a
/// process running from `exe`. Daemon (`<R>/sich/daemon-host/<id>/<exe>`) and gateway
/// (`<R>/sich/gateway-host/<exe>`) host copies map back to `R`; any other exe maps to its parent.
pub fn portable_root_from(exe: &Path, windows: bool) -> PathBuf {
    let exe = dunce::simplified(exe);
    let named = |p: Option<&Path>, name: &str| p.is_some_and(|p| p.file_name().is_some_and(|n| same_name(n, name, windows)));
    let dir = exe.parent();
    // <R>/sich/gateway-host/<exe>
    if named(dir, "gateway-host") {
        let sich = dir.and_then(Path::parent);
        if named(sich, "sich") {
            if let Some(root) = sich.and_then(Path::parent) {
                return root.to_path_buf();
            }
        }
    }
    // <R>/sich/daemon-host/<id>/<exe>
    let host = dir.and_then(Path::parent);
    if named(host, "daemon-host") {
        let sich = host.and_then(Path::parent);
        if named(sich, "sich") {
            if let Some(root) = sich.and_then(Path::parent) {
                return root.to_path_buf();
            }
        }
    }
    dir.map(Path::to_path_buf).unwrap_or_default()
}

/// Portable root of this process, or `None` when portable mode is off.
pub fn portable_root() -> Option<PathBuf> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| {
        if !portable_enabled(cfg!(target_os = "macos")) {
            return None;
        }
        let source = std::env::var_os(LAUNCHER_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::current_exe().ok())?;
        Some(portable_root_from(&source, cfg!(windows))).filter(|p| !p.as_os_str().is_empty())
    })
    .clone()
}

/// Precedence: non-empty env override, then the portable root, then the platform default.
pub fn resolve_base(env: Option<OsString>, portable: Option<PathBuf>, fallback: Option<PathBuf>) -> Option<PathBuf> {
    env.filter(|v| !v.is_empty()).map(PathBuf::from).or(portable).or(fallback)
}

/// Base for config files (`<base>/sich/...`): `SICH_CONFIG_DIR`, portable root, `dirs::config_dir`.
pub fn config_base() -> Option<PathBuf> {
    resolve_base(std::env::var_os("SICH_CONFIG_DIR"), portable_root(), dirs::config_dir())
}

/// Base for data files (`<base>/sich/...`): `SICH_DATA_DIR`, portable root, `dirs::data_local_dir`.
pub fn data_base() -> Option<PathBuf> {
    resolve_base(std::env::var_os("SICH_DATA_DIR"), portable_root(), dirs::data_local_dir())
}

/// Pure core of [`worktree_home`].
pub fn worktree_home_with(portable: Option<&Path>, home: Option<PathBuf>) -> PathBuf {
    portable.map(Path::to_path_buf).or(home).unwrap_or_else(|| PathBuf::from("."))
}

/// The folder that holds the default shared worktree root `sich/worktrees`: the portable root,
/// else the user's home directory.
pub fn worktree_home() -> PathBuf {
    worktree_home_with(portable_root().as_deref(), dirs::home_dir())
}

/// Default shared worktree root (`<root>/sich/worktrees`, or `~/sich/worktrees`).
pub fn worktree_default_root() -> PathBuf {
    worktree_home().join("sich").join("worktrees")
}

/// FNV-1a 64-bit (stable across Rust versions, unlike `DefaultHasher`).
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Daemon socket base name: `sich-daemon` without a portable root, else
/// `sich-daemon-<8 hex>` derived from the root path so each portable folder is its own instance.
pub fn socket_base_for(root: Option<&Path>, windows: bool) -> String {
    let Some(root) = root else { return DEFAULT_SOCKET_BASE.to_string() };
    let text = dunce::simplified(root).to_string_lossy().into_owned();
    let mut text = if windows { text.replace('/', "\\").to_lowercase() } else { text };
    while text.len() > 1 && (text.ends_with('\\') || text.ends_with('/')) {
        text.pop();
    }
    let hash = fnv1a64(text.as_bytes());
    format!("{DEFAULT_SOCKET_BASE}-{:08x}", (hash ^ (hash >> 32)) as u32)
}

/// Pure core of [`default_socket_name`].
pub fn resolve_socket_name(env: Option<String>, root: Option<&Path>, windows: bool) -> String {
    env.filter(|s| !s.is_empty()).unwrap_or_else(|| socket_base_for(root, windows))
}

/// Socket base name: `SICH_SOCKET` if set, else derived from the portable root.
pub fn default_socket_name() -> String {
    resolve_socket_name(std::env::var("SICH_SOCKET").ok(), portable_root().as_deref(), cfg!(windows))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(p: &str) -> PathBuf {
        portable_root_from(Path::new(p), true)
    }

    #[cfg(windows)]
    #[test]
    fn launcher_dir_is_its_own_root() {
        assert_eq!(root(r"C:\Apps\Sich\sich.exe"), PathBuf::from(r"C:\Apps\Sich"));
        assert_eq!(root(r"C:\Apps\Sich\sich-cli.exe"), PathBuf::from(r"C:\Apps\Sich"));
    }

    #[cfg(windows)]
    #[test]
    fn daemon_host_copy_maps_to_root() {
        assert_eq!(root(r"C:\Apps\Sich\sich\daemon-host\abc123\sich.exe"), PathBuf::from(r"C:\Apps\Sich"));
    }

    #[cfg(windows)]
    #[test]
    fn gateway_host_copy_maps_to_root() {
        assert_eq!(root(r"C:\Apps\Sich\sich\gateway-host\sich.exe"), PathBuf::from(r"C:\Apps\Sich"));
    }

    #[cfg(windows)]
    #[test]
    fn mixed_case_matches_on_windows_only() {
        assert_eq!(root(r"C:\Apps\Sich\SICH\Daemon-Host\x\sich.exe"), PathBuf::from(r"C:\Apps\Sich"));
        assert_eq!(root(r"C:\Apps\Sich\SICH\GATEWAY-HOST\sich.exe"), PathBuf::from(r"C:\Apps\Sich"));
        let strict = portable_root_from(Path::new("/a/SICH/daemon-host/x/sich"), false);
        assert_eq!(strict, PathBuf::from("/a/SICH/daemon-host/x"));
        assert_eq!(portable_root_from(Path::new("/a/sich/daemon-host/x/sich"), false), PathBuf::from("/a"));
    }

    #[cfg(windows)]
    #[test]
    fn verbatim_prefix_is_simplified() {
        assert_eq!(root(r"\\?\C:\Apps\Sich\sich\daemon-host\abc\sich.exe"), PathBuf::from(r"C:\Apps\Sich"));
        assert_eq!(root(r"\\?\C:\Apps\Sich\sich.exe"), PathBuf::from(r"C:\Apps\Sich"));
    }

    #[cfg(windows)]
    #[test]
    fn sich_elsewhere_in_the_path_is_not_stripped() {
        assert_eq!(root(r"C:\sich\tools\sich.exe"), PathBuf::from(r"C:\sich\tools"));
        assert_eq!(root(r"C:\sich\sich.exe"), PathBuf::from(r"C:\sich"));
        assert_eq!(root(r"C:\x\daemon-host\id\sich.exe"), PathBuf::from(r"C:\x\daemon-host\id"));
        assert_eq!(root(r"C:\x\sich\other\id\sich.exe"), PathBuf::from(r"C:\x\sich\other\id"));
        assert_eq!(root(r"C:\x\sich\daemon-host\sich.exe"), PathBuf::from(r"C:\x\sich\daemon-host"));
    }

    #[test]
    fn portable_flag_is_off_only_on_mac() {
        assert!(portable_enabled(false));
        assert!(!portable_enabled(true));
    }

    #[test]
    fn precedence_env_then_portable_then_fallback() {
        let p = || Some(PathBuf::from("P"));
        let f = || Some(PathBuf::from("F"));
        let e = || Some(OsString::from("E"));
        assert_eq!(resolve_base(e(), p(), f()), Some(PathBuf::from("E")));
        assert_eq!(resolve_base(e(), None, None), Some(PathBuf::from("E")));
        assert_eq!(resolve_base(None, p(), f()), Some(PathBuf::from("P")));
        assert_eq!(resolve_base(Some(OsString::new()), p(), f()), Some(PathBuf::from("P")));
        assert_eq!(resolve_base(None, None, f()), Some(PathBuf::from("F")));
        assert_eq!(resolve_base(Some(OsString::new()), None, f()), Some(PathBuf::from("F")));
        assert_eq!(resolve_base(None, None, None), None);
    }

    #[test]
    fn worktree_home_prefers_portable_root() {
        assert_eq!(worktree_home_with(Some(Path::new("R")), Some("H".into())), PathBuf::from("R"));
        assert_eq!(worktree_home_with(None, Some("H".into())), PathBuf::from("H"));
        assert_eq!(worktree_home_with(None, None), PathBuf::from("."));
    }

    #[test]
    fn socket_base_without_root_is_the_legacy_name() {
        assert_eq!(socket_base_for(None, true), "sich-daemon");
        assert_eq!(socket_base_for(None, false), "sich-daemon");
    }

    #[cfg(windows)]
    #[test]
    fn socket_base_is_stable() {
        assert_eq!(socket_base_for(Some(Path::new(r"C:\Apps\Sich")), true), "sich-daemon-dd023b4b");
    }

    #[cfg(windows)]
    #[test]
    fn socket_base_normalizes_the_path() {
        let a = socket_base_for(Some(Path::new(r"C:\Apps\Sich")), true);
        assert_eq!(a, socket_base_for(Some(Path::new(r"c:\apps\sich\")), true));
        assert_eq!(a, socket_base_for(Some(Path::new(r"\\?\C:\Apps\Sich")), true));
        assert_eq!(a, socket_base_for(Some(Path::new("C:/Apps/Sich")), true));
        let (x, y) = (socket_base_for(Some(Path::new("/A/b")), false), socket_base_for(Some(Path::new("/a/b")), false));
        assert_ne!(x, y);
        assert_eq!(x, socket_base_for(Some(Path::new("/A/b/")), false));
    }

    #[test]
    fn socket_base_differs_per_root_and_has_8_hex() {
        let a = socket_base_for(Some(Path::new(r"C:\One")), true);
        let b = socket_base_for(Some(Path::new(r"C:\Two")), true);
        assert_ne!(a, b);
        let hex = a.strip_prefix("sich-daemon-").unwrap();
        assert_eq!(hex.len(), 8);
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn socket_env_wins_over_root() {
        let r = Some(Path::new(r"C:\One"));
        assert_eq!(resolve_socket_name(Some("custom".into()), r, true), "custom");
        assert_eq!(resolve_socket_name(Some(String::new()), None, true), "sich-daemon");
        assert_eq!(resolve_socket_name(None, r, true), socket_base_for(r, true));
    }

    #[test]
    fn generations_of_one_root_share_the_base() {
        let base = socket_base_for(Some(Path::new(r"C:\One")), true);
        assert!(format!("{base}-ui").starts_with("sich-daemon-"));
    }
}
