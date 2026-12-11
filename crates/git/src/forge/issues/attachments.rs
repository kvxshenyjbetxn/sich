//! Image uploads for issue descriptions: the same endpoint github.com's web UI uses, called
//! through the user's own `gh` login. Returns the `user-attachments` URL to put into markdown.
use std::path::Path;
use std::time::Duration;

use super::super::gh::GhExec;
use super::super::github::GitHub;
use super::super::ForgeError;

const READ_TIMEOUT: Duration = Duration::from_secs(30);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// Largest image GitHub accepts for issue attachments.
pub const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

/// MIME type for an image file by extension (case-insensitive); `None` for anything GitHub's
/// uploader does not take as an image (no SVG).
pub fn image_content_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// Whether uploads are supported for `host`: `github.com` or `<label>.ghe.com`.
pub fn image_upload_supported(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    if host == "github.com" {
        return true;
    }
    let Some(label) = host.strip_suffix(".ghe.com") else { return false };
    let bytes = label.as_bytes();
    let ok = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    match (bytes.first(), bytes.last()) {
        (Some(first), Some(last)) => ok(first) && ok(last) && bytes.iter().all(|b| ok(b) || *b == b'-'),
        _ => false,
    }
}

/// Percent-encodes everything except ASCII alphanumerics and `-._~`.
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn failed(message: &str) -> ForgeError {
    ForgeError::Failed(message.to_owned())
}

impl<E: GhExec> GitHub<E> {
    /// Uploads the image at `path` (png, jpg, gif or webp, at most 10 MB) and returns its
    /// `https://<host>/user-attachments/...` URL.
    pub fn upload_issue_image(&self, path: &Path) -> Result<String, ForgeError> {
        let content_type = image_content_type(path).ok_or_else(|| failed("Unsupported image type"))?;
        let host = self.repo().host.to_ascii_lowercase();
        if !image_upload_supported(&host) {
            return Err(failed("Image upload is not supported for this GitHub host"));
        }
        let size = std::fs::metadata(path)
            .map_err(|error| ForgeError::Failed(format!("Cannot read the image: {error}")))?
            .len();
        if size == 0 {
            return Err(failed("The image is empty"));
        }
        if size > MAX_IMAGE_BYTES {
            return Err(failed("The image is larger than 10 MB"));
        }
        let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| failed("Invalid image file name"))?;

        let repo_endpoint = format!("repos/{}/{}", self.repo().owner, self.repo().name);
        let output = self.run_ok(&self.api_argv(&[&repo_endpoint, "--jq", ".id"]), READ_TIMEOUT)?;
        let repo_id: u64 = output
            .stdout
            .trim()
            .parse()
            .ok()
            .filter(|id| *id > 0)
            .ok_or_else(|| failed("GitHub returned an invalid repository id"))?;

        let url = format!(
            "https://uploads.{host}/user-attachments/assets?name={}&content_type={}&repository_id={repo_id}",
            percent_encode(name),
            percent_encode(content_type),
        );
        let file = path.to_string_lossy();
        let argv = self.api_argv(&[
            "-X",
            "POST",
            &url,
            "-H",
            "Content-Type: application/octet-stream",
            "--input",
            &file,
        ]);
        let output = self.run_ok(&argv, UPLOAD_TIMEOUT)?;
        let value: serde_json::Value = serde_json::from_str(&output.stdout)
            .map_err(|error| ForgeError::Failed(format!("Invalid gh output: {error}")))?;
        let prefix = format!("https://{host}/user-attachments/");
        value
            .get("url")
            .and_then(serde_json::Value::as_str)
            .filter(|url| url.starts_with(&prefix))
            .map(str::to_owned)
            .ok_or_else(|| failed("GitHub returned no attachment URL"))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use super::super::super::gh::GhOutput;
    use super::super::super::remote::RemoteRepo;
    use super::*;

    #[derive(Default)]
    struct FakeExec {
        calls: Mutex<Vec<Vec<String>>>,
        responses: Mutex<VecDeque<Result<GhOutput, ForgeError>>>,
    }

    impl FakeExec {
        fn with(responses: Vec<Result<GhOutput, ForgeError>>) -> Self {
            Self { responses: Mutex::new(responses.into()), ..Self::default() }
        }

        fn calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl GhExec for &FakeExec {
        fn run(&self, _: &Path, args: &[String], _: Duration) -> Result<GhOutput, ForgeError> {
            self.calls.lock().unwrap().push(args.to_vec());
            self.responses.lock().unwrap().pop_front().expect("unscripted gh call")
        }
    }

    fn ok(stdout: &str) -> Result<GhOutput, ForgeError> {
        Ok(GhOutput { code: Some(0), stdout: stdout.into(), stderr: String::new() })
    }

    fn fail(code: i32, stderr: &str) -> Result<GhOutput, ForgeError> {
        Ok(GhOutput { code: Some(code), stdout: String::new(), stderr: stderr.into() })
    }

    fn gh_for<'a>(exec: &'a FakeExec, remote: &str) -> GitHub<&'a FakeExec> {
        GitHub::with_exec(exec, PathBuf::from("."), RemoteRepo::parse(remote).unwrap())
    }

    fn github(exec: &FakeExec) -> GitHub<&FakeExec> {
        gh_for(exec, "https://github.com/o/r.git")
    }

    fn image(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn content_type_by_extension() {
        for (name, expected) in [
            ("a.png", Some("image/png")),
            ("a.PNG", Some("image/png")),
            ("a.jpg", Some("image/jpeg")),
            ("a.JPeG", Some("image/jpeg")),
            ("a.gif", Some("image/gif")),
            ("a.webp", Some("image/webp")),
            ("a.svg", None),
            ("a.txt", None),
            ("png", None),
        ] {
            assert_eq!(image_content_type(Path::new(name)), expected, "{name}");
        }
    }

    #[test]
    fn supported_hosts() {
        for host in ["github.com", "GitHub.com", "acme.ghe.com", "a.ghe.com", "a-b1.GHE.com"] {
            assert!(image_upload_supported(host), "{host}");
        }
        for host in [
            "github.acme.com",
            "ghe.com",
            ".ghe.com",
            "-a.ghe.com",
            "a-.ghe.com",
            "a.b.ghe.com",
            "a_b.ghe.com",
            "evilghe.com",
            "",
        ] {
            assert!(!image_upload_supported(host), "{host}");
        }
    }

    #[test]
    fn percent_encoding() {
        assert_eq!(percent_encode("a-b._~Z9"), "a-b._~Z9");
        assert_eq!(percent_encode("my shot&x=1.png"), "my%20shot%26x%3D1.png");
        assert_eq!(percent_encode("é/щ"), "%C3%A9%2F%D1%89");
    }

    #[test]
    fn uploads_on_github_com() {
        let dir = tempfile::tempdir().unwrap();
        let path = image(&dir, "shot.png", b"png");
        let exec = FakeExec::with(vec![
            ok("12345\n"),
            ok(r#"{"url":"https://github.com/user-attachments/assets/abc","name":"shot.png"}"#),
        ]);
        let url = github(&exec).upload_issue_image(&path).unwrap();
        assert_eq!(url, "https://github.com/user-attachments/assets/abc");
        let calls = exec.calls();
        assert_eq!(calls[0], ["api", "repos/o/r", "--jq", ".id"]);
        assert_eq!(
            calls[1],
            [
                "api",
                "-X",
                "POST",
                "https://uploads.github.com/user-attachments/assets?name=shot.png&content_type=image%2Fpng&repository_id=12345",
                "-H",
                "Content-Type: application/octet-stream",
                "--input",
                &path.to_string_lossy(),
            ]
        );
    }

    #[test]
    fn enterprise_cloud_host_gets_hostname_and_uploads_subdomain() {
        let dir = tempfile::tempdir().unwrap();
        let path = image(&dir, "a.JPG", b"x");
        let exec = FakeExec::with(vec![
            ok("7"),
            ok(r#"{"url":"https://acme.ghe.com/user-attachments/assets/z"}"#),
        ]);
        let gh = gh_for(&exec, "git@acme.ghe.com:o/r.git");
        assert_eq!(gh.upload_issue_image(&path).unwrap(), "https://acme.ghe.com/user-attachments/assets/z");
        let calls = exec.calls();
        assert_eq!(calls[0], ["api", "repos/o/r", "--jq", ".id", "--hostname", "acme.ghe.com"]);
        assert!(calls[1].contains(
            &"https://uploads.acme.ghe.com/user-attachments/assets?name=a.JPG&content_type=image%2Fjpeg&repository_id=7"
                .to_owned()
        ));
        assert_eq!(&calls[1][calls[1].len() - 2..], ["--hostname", "acme.ghe.com"]);
    }

    #[test]
    fn file_name_is_percent_encoded() {
        let dir = tempfile::tempdir().unwrap();
        let path = image(&dir, "мій знімок 1.png", b"x");
        let exec = FakeExec::with(vec![ok("1"), ok(r#"{"url":"https://github.com/user-attachments/assets/q"}"#)]);
        github(&exec).upload_issue_image(&path).unwrap();
        let url = &exec.calls()[1][3];
        assert!(url.contains("name=%D0%BC%D1%96%D0%B9%20%D0%B7%D0%BD%D1%96%D0%BC%D0%BE%D0%BA%201.png&"), "{url}");
    }

    #[test]
    fn unsupported_host_and_extension_make_no_calls() {
        let dir = tempfile::tempdir().unwrap();
        let png = image(&dir, "a.png", b"x");
        let svg = image(&dir, "a.svg", b"x");
        let exec = FakeExec::default();
        assert!(gh_for(&exec, "git@github.acme.com:o/r.git").upload_issue_image(&png).is_err());
        assert!(github(&exec).upload_issue_image(&svg).is_err());
        assert!(exec.calls().is_empty());
    }

    #[test]
    fn empty_oversized_and_missing_files_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let empty = image(&dir, "e.png", b"");
        let big = dir.path().join("big.png");
        std::fs::File::create(&big).unwrap().set_len(MAX_IMAGE_BYTES + 1).unwrap();
        let exec = FakeExec::default();
        let gh = github(&exec);
        assert!(gh.upload_issue_image(&empty).is_err());
        assert!(gh.upload_issue_image(&big).is_err());
        assert!(gh.upload_issue_image(&dir.path().join("none.png")).is_err());
        assert!(exec.calls().is_empty());
        // Exactly the limit is accepted.
        let edge = dir.path().join("edge.png");
        std::fs::File::create(&edge).unwrap().set_len(MAX_IMAGE_BYTES).unwrap();
        let exec = FakeExec::with(vec![ok("1"), ok(r#"{"url":"https://github.com/user-attachments/assets/e"}"#)]);
        assert!(github(&exec).upload_issue_image(&edge).is_ok());
    }

    #[test]
    fn bad_repository_id_stops_before_upload() {
        let dir = tempfile::tempdir().unwrap();
        let path = image(&dir, "a.png", b"x");
        for stdout in ["", "abc", "0", "-3", "null"] {
            let exec = FakeExec::with(vec![ok(stdout)]);
            assert!(github(&exec).upload_issue_image(&path).is_err(), "{stdout:?}");
            assert_eq!(exec.calls().len(), 1);
        }
    }

    #[test]
    fn failed_id_lookup_stops_before_upload() {
        let dir = tempfile::tempdir().unwrap();
        let path = image(&dir, "a.png", b"x");
        let exec = FakeExec::with(vec![fail(4, "")]);
        assert_eq!(github(&exec).upload_issue_image(&path).unwrap_err(), ForgeError::NotAuthenticated);
        assert_eq!(exec.calls().len(), 1);
    }

    #[test]
    fn bad_upload_responses_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = image(&dir, "a.png", b"x");
        for stdout in [
            "not json",
            "{}",
            r#"{"url":42}"#,
            r#"{"url":"https://evil.example/user-attachments/assets/x"}"#,
            r#"{"url":"https://github.com/other/path"}"#,
            r#"{"url":"https://uploads.github.com/user-attachments/assets/x"}"#,
        ] {
            let exec = FakeExec::with(vec![ok("1"), ok(stdout)]);
            assert!(github(&exec).upload_issue_image(&path).is_err(), "{stdout}");
        }
        let exec = FakeExec::with(vec![ok("1"), fail(1, "HTTP 422")]);
        assert_eq!(github(&exec).upload_issue_image(&path).unwrap_err(), ForgeError::Failed("HTTP 422".into()));
    }
}
