//! Default shell selection.

use std::path::PathBuf;

fn find_in_path(exe: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(exe)).find(|p| p.is_file())
}

/// Windows: `pwsh.exe` if in PATH, else `powershell.exe`. Unix: `$SHELL`, else `/bin/sh`.
pub fn default_shell() -> String {
    if cfg!(windows) {
        let name = if find_in_path("pwsh.exe").is_some() { "pwsh.exe" } else { "powershell.exe" };
        name.to_string()
    } else {
        std::env::var("SHELL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string())
    }
}

/// Arguments for a terminal's shell. macOS: the default shell (no explicit `req.shell`) with no
/// explicit args starts as a login shell (`-l`), like Terminal.app/iTerm, so `~/.zprofile` runs.
/// Everything else is passed through unchanged.
pub fn default_shell_args(is_default: bool, explicit_args: &[String]) -> Vec<String> {
    if cfg!(target_os = "macos") && is_default && explicit_args.is_empty() {
        vec!["-l".to_string()]
    } else {
        explicit_args.to_vec()
    }
}

/// Display name of a shell program (file stem).
pub fn shell_title(shell: &str) -> String {
    std::path::Path::new(shell)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| shell.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_flag_only_for_default_shell_without_args_on_macos() {
        let expected: Vec<String> = if cfg!(target_os = "macos") { vec!["-l".into()] } else { vec![] };
        assert_eq!(default_shell_args(true, &[]), expected);
        assert!(default_shell_args(false, &[]).is_empty());
        let args = vec!["-c".to_string(), "ls".to_string()];
        assert_eq!(default_shell_args(true, &args), args);
        assert_eq!(default_shell_args(false, &args), args);
    }
}
