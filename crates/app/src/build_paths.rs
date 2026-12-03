//! Path helpers shared by `build.rs` (via `#[path]`) and unit-tested from the app crate.

use std::path::{Path, PathBuf};

/// Finds the cargo profile dir (e.g. `target/release`) from a build script's `OUT_DIR`.
///
/// Cargo has two layouts:
/// - old: `target/<profile>/build/<pkg>-<hash>/out`
/// - new: `target/<profile>/build/<pkg>/<hash>/out`
///
/// Both have a `build` directory directly under the profile dir, so we return the parent of the
/// nearest ancestor named exactly `build`.
pub fn profile_dir_from_out_dir(out_dir: &Path) -> Option<PathBuf> {
    out_dir
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == "build"))
        .and_then(Path::parent)
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_layout() {
        let out = Path::new("target")
            .join("release")
            .join("build")
            .join("sich-app-09bf1234")
            .join("out");
        assert_eq!(
            profile_dir_from_out_dir(&out),
            Some(Path::new("target").join("release"))
        );
    }

    #[test]
    fn new_layout() {
        let out = Path::new("target")
            .join("release")
            .join("build")
            .join("sich-app")
            .join("c4eb5678")
            .join("out");
        assert_eq!(
            profile_dir_from_out_dir(&out),
            Some(Path::new("target").join("release"))
        );
    }

    #[test]
    fn windows_style_path() {
        let mut out = PathBuf::from("C:\\");
        for seg in [
            "a", "sich", "target", "release", "build", "sich-app", "c4eb", "out",
        ] {
            out = out.join(seg);
        }
        let mut expected = PathBuf::from("C:\\");
        for seg in ["a", "sich", "target", "release"] {
            expected = expected.join(seg);
        }
        assert_eq!(profile_dir_from_out_dir(&out), Some(expected));
    }

    #[test]
    fn no_build_ancestor() {
        let out = Path::new("target").join("release").join("out");
        assert_eq!(profile_dir_from_out_dir(&out), None);
    }
}
