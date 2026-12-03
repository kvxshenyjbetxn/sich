//! macOS: import the user's login-shell environment into the GUI process.
//!
//! An app started from Finder/Dock inherits launchd's minimal environment
//! (`PATH=/usr/bin:/bin:/usr/sbin:/sbin`, none of the `~/.zprofile`/`~/.zshrc` additions). We run
//! `$SHELL -l -i -c <print env>` once at startup and merge the result into our own environment,
//! so the daemon, terminals, `git`, hooks and agent CLIs found by PATH lookup behave as in a
//! terminal. This only runs the user's own shell, like Terminal.app does; no agent is touched.

use std::ffi::{OsStr, OsString};

/// Opt-out: when set (to anything), the import is skipped.
pub const SKIP_VAR: &str = "SICH_SKIP_LOGIN_ENV";
/// Set in our own process after an import attempt so a relaunched copy does not repeat it.
const DONE_VAR: &str = "SICH_LOGIN_ENV_DONE";

const START: &str = "__SICH_ENV_START_9c1e5b__";
const END: &str = "__SICH_ENV_END_9c1e5b__";

/// Variables that describe the launching context or the probe shell itself and must never be
/// taken from the login shell.
const DENYLIST: &[&str] = &[
    "PWD",
    "OLDPWD",
    "SHLVL",
    "_",
    "HOME",
    "USER",
    "LOGNAME",
    "TMPDIR",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "TERM_SESSION_ID",
    "SECURITYSESSIONID",
    "LaunchInstanceID",
    "XPC_FLAGS",
    "XPC_SERVICE_NAME",
    "__CF_USER_TEXT_ENCODING",
    "COMMAND_MODE",
    SKIP_VAR,
    DONE_VAR,
];

/// Whether to run the import. Heuristic for "launched from a terminal": stdin or stdout is a TTY,
/// or `TERM` is set. A Finder/Dock launch has none of these (stdio is /dev/null, no `TERM`), so
/// only then do we import. A terminal launch already has the full environment.
pub fn should_import(
    is_macos: bool,
    skip_var_set: bool,
    done_var_set: bool,
    stdin_tty: bool,
    stdout_tty: bool,
    has_term: bool,
) -> bool {
    is_macos && !skip_var_set && !done_var_set && !(stdin_tty || stdout_tty || has_term)
}

/// Parse the probe output: the text between the start and end markers is NUL-separated
/// `KEY=VALUE` entries. Anything outside the markers (rc-file noise) is ignored. Missing start or
/// end marker (timeout, truncation) yields nothing, since a cut-off value would be wrong.
/// Entries without `=` or with an empty key are dropped; values may be empty or contain `=`
/// and newlines.
pub fn parse_env_output(bytes: &[u8]) -> Vec<(OsString, OsString)> {
    let Some(start) = find(bytes, START.as_bytes(), 0) else { return Vec::new() };
    let body_start = start + START.len();
    let Some(end) = find(bytes, END.as_bytes(), body_start) else { return Vec::new() };
    bytes[body_start..end]
        .split(|b| *b == 0)
        .filter_map(|entry| {
            let eq = entry.iter().position(|b| *b == b'=')?;
            if eq == 0 {
                return None;
            }
            Some((to_os(&entry[..eq]), to_os(&entry[eq + 1..])))
        })
        .collect()
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    hay.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

fn to_os(b: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(b.to_vec())
    }
    #[cfg(not(unix))]
    {
        OsString::from(String::from_utf8_lossy(b).into_owned())
    }
}

/// Drop denylisted names, shell function exports (`BASH_FUNC_*`) and names unsafe for `set_var`.
pub fn filter(vars: Vec<(OsString, OsString)>) -> Vec<(OsString, OsString)> {
    vars.into_iter()
        .filter(|(k, v)| {
            let name = k.to_string_lossy();
            !DENYLIST.contains(&name.as_ref())
                && !name.starts_with("BASH_FUNC_")
                && !name.contains('=')
                && !k.as_encoded_bytes().contains(&0)
                && !v.as_encoded_bytes().contains(&0)
        })
        .collect()
}

/// Script run by the probe shell: markers around NUL-separated `env`.
fn probe_script() -> String {
    format!("printf '%s' '{START}'; /usr/bin/env -0; printf '%s' '{END}'")
}

/// Run `shell -l -i -c <probe>` with stdin null and a timeout; returns raw stdout.
fn run_probe(shell: &OsStr, timeout: std::time::Duration) -> Result<Vec<u8>, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Instant;

    let mut child = Command::new(shell)
        .args(["-l", "-i", "-c", &probe_script()])
        .env(SKIP_VAR, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn {}: {e}", shell.to_string_lossy()))?;
    let mut out = child.stdout.take().ok_or("no stdout")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("login shell timed out after {timeout:?}"));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(e) => return Err(format!("wait: {e}")),
        }
    }
    // The pipe may stay open if the shell left a background child: don't hang on it.
    rx.recv_timeout(std::time::Duration::from_secs(1)).map_err(|_| "stdout read timed out".to_string())
}

/// Import the login-shell environment into this process if the heuristic says so. Returns a
/// warning to log (logging is not initialised yet when this runs). Must be called while the
/// process is single-threaded: `set_var` is not thread-safe.
pub fn import_if_needed() -> Option<String> {
    use std::io::IsTerminal;
    if !should_import(
        cfg!(target_os = "macos"),
        std::env::var_os(SKIP_VAR).is_some(),
        std::env::var_os(DONE_VAR).is_some(),
        std::io::stdin().is_terminal(),
        std::io::stdout().is_terminal(),
        std::env::var_os("TERM").is_some(),
    ) {
        return None;
    }
    // SAFETY: documented precondition, called before any thread is spawned.
    unsafe { std::env::set_var(DONE_VAR, "1") };
    let shell = std::env::var_os("SHELL")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| OsString::from("/bin/zsh"));
    let vars = match run_probe(&shell, std::time::Duration::from_secs(5)) {
        Ok(out) => filter(parse_env_output(&out)),
        Err(e) => return Some(format!("login env import failed: {e}")),
    };
    if vars.is_empty() {
        return Some("login env import: shell produced no environment".to_string());
    }
    for (k, v) in vars {
        // SAFETY: as above.
        unsafe { std::env::set_var(k, v) };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(body: &[u8]) -> Vec<u8> {
        let mut v = b"rc noise\n".to_vec();
        v.extend_from_slice(START.as_bytes());
        v.extend_from_slice(body);
        v.extend_from_slice(END.as_bytes());
        v.extend_from_slice(b"\ntrailing noise");
        v
    }

    fn s(v: &[(OsString, OsString)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))
            .collect()
    }

    #[test]
    fn parses_between_markers_ignoring_noise() {
        let out = wrap(b"PATH=/a:/b\0FOO=bar\0");
        assert_eq!(
            s(&parse_env_output(&out)),
            vec![("PATH".into(), "/a:/b".into()), ("FOO".into(), "bar".into())]
        );
    }

    #[test]
    fn missing_markers_yield_nothing() {
        assert!(parse_env_output(b"PATH=/a\0").is_empty());
        let mut no_end = b"x".to_vec();
        no_end.extend_from_slice(START.as_bytes());
        no_end.extend_from_slice(b"PATH=/a\0");
        assert!(parse_env_output(&no_end).is_empty());
        let mut no_start = b"PATH=/a\0".to_vec();
        no_start.extend_from_slice(END.as_bytes());
        assert!(parse_env_output(&no_start).is_empty());
    }

    #[test]
    fn empty_values_equals_and_newlines() {
        let out = wrap(b"EMPTY=\0EQ=a=b=c\0NL=line1\nline2\0");
        assert_eq!(
            s(&parse_env_output(&out)),
            vec![
                ("EMPTY".into(), "".into()),
                ("EQ".into(), "a=b=c".into()),
                ("NL".into(), "line1\nline2".into()),
            ]
        );
    }

    #[test]
    fn drops_malformed_entries() {
        let out = wrap(b"NOEQ\0=novalue\0OK=1\0\0");
        assert_eq!(s(&parse_env_output(&out)), vec![("OK".into(), "1".into())]);
    }

    #[test]
    fn empty_body_is_empty() {
        assert!(parse_env_output(&wrap(b"")).is_empty());
    }

    #[test]
    fn filter_applies_denylist() {
        let vars = vec![
            ("PATH".into(), "/x".into()),
            ("PWD".into(), "/y".into()),
            ("SHLVL".into(), "3".into()),
            ("_".into(), "/usr/bin/env".into()),
            ("HOME".into(), "/h".into()),
            ("BASH_FUNC_f%%".into(), "() { :; }".into()),
            ("NVM_DIR".into(), "/n".into()),
        ];
        let got: Vec<String> = filter(vars).iter().map(|(k, _)| k.to_string_lossy().into_owned()).collect();
        assert_eq!(got, vec!["PATH", "NVM_DIR"]);
    }

    #[test]
    fn should_import_heuristic() {
        // Finder launch: nothing terminal-like.
        assert!(should_import(true, false, false, false, false, false));
        // Launched from a terminal.
        assert!(!should_import(true, false, false, true, true, true));
        assert!(!should_import(true, false, false, false, false, true));
        assert!(!should_import(true, false, false, true, false, false));
        assert!(!should_import(true, false, false, false, true, false));
        // Opt-out, already done, other OS.
        assert!(!should_import(true, true, false, false, false, false));
        assert!(!should_import(true, false, true, false, false, false));
        assert!(!should_import(false, false, false, false, false, false));
    }

    #[cfg(unix)]
    #[test]
    fn probe_with_fake_shell_script() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let sh = dir.path().join("fakeshell");
        // Ignores -l -i, runs the -c script via /bin/sh with a fixed variable added.
        std::fs::write(&sh, "#!/bin/sh\necho noise\nshift 3\nFAKE_LOGIN_VAR=hello exec /bin/sh -c \"$1\"\n").unwrap();
        std::fs::set_permissions(&sh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = run_probe(sh.as_os_str(), std::time::Duration::from_secs(5)).unwrap();
        let vars = s(&parse_env_output(&out));
        assert!(vars.contains(&("FAKE_LOGIN_VAR".into(), "hello".into())), "{vars:?}");
    }

    #[cfg(unix)]
    #[test]
    fn probe_times_out_and_kills() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let sh = dir.path().join("slowshell");
        std::fs::write(&sh, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&sh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let t = std::time::Instant::now();
        let err = run_probe(sh.as_os_str(), std::time::Duration::from_millis(200)).unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(t.elapsed() < std::time::Duration::from_secs(5));
    }
}
