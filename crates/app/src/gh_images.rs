//! Remote images of GitHub markdown. GPUI has no HTTP client here, so images are downloaded on a
//! background thread into `<data>/sich/cache/gh-images/` and shown from disk.
//!
//! No credentials are ever sent. Private-repo images work through the time-limited signed URLs
//! GitHub itself puts into the rendered `bodyHTML` (`register_signed`); the cache key stays the
//! original URL of the markdown.

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use gpui_kit::{App, AsyncApp, Image, ImageFormat, ImageSource, SharedUri, Window};
use regex::Regex;
use sha2::{Digest as _, Sha256};

use crate::gh_markdown::attr_value;

/// Largest image we download or decode from a data URL.
pub const MAX_BYTES: u64 = 20 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_REDIRECTS: usize = 5;
/// Cache files older than this are deleted at startup.
pub const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
/// Downloads running at the same time; the rest wait for the next render.
const MAX_INFLIGHT: usize = 6;
const ENV_DIR: &str = "SICH_GH_IMAGES_DIR";
const EXTENSIONS: [&str; 7] = ["png", "jpg", "gif", "webp", "bmp", "svg", "ico"];

// ---- pure helpers ----------------------------------------------------------------------------

/// `<data>/sich/cache/gh-images`, or the `SICH_GH_IMAGES_DIR` override.
pub fn cache_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(ENV_DIR).filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    sich_daemon::data_local_dir().map(|dir| dir.join("sich").join("cache").join("gh-images"))
}

/// Hex sha256 of the original URL.
pub fn cache_key(url: &str) -> String {
    let digest = Sha256::digest(url.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn cache_file_name(url: &str, ext: &str) -> String {
    format!("{}.{ext}", cache_key(url))
}

/// File extension for an `image/*` content type (parameters ignored); `None` for anything else.
pub fn ext_for_content_type(content_type: &str) -> Option<&'static str> {
    let mime = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let subtype = mime.strip_prefix("image/")?;
    Some(match subtype {
        "png" | "apng" => "png",
        "jpeg" | "jpg" | "pjpeg" => "jpg",
        "gif" => "gif",
        "webp" => "webp",
        "bmp" | "x-ms-bmp" => "bmp",
        "svg+xml" => "svg",
        "x-icon" | "vnd.microsoft.icon" => "ico",
        _ => return None,
    })
}

/// Only `https` URLs with a host are downloaded.
pub fn is_allowed_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty() && !host.starts_with('@') && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Whether a declared `Content-Length` is acceptable (unknown lengths are checked while reading).
pub fn size_allowed(length: Option<u64>) -> bool {
    length.is_none_or(|len| len <= MAX_BYTES)
}

/// Absolute target of a redirect `location` seen at `base`; `None` unless it is an allowed URL.
pub fn resolve_redirect(base: &str, location: &str) -> Option<String> {
    let location = location.trim();
    let target = if location.starts_with("https://") {
        location.to_owned()
    } else if location.starts_with("//") {
        format!("https:{location}")
    } else if location.starts_with('/') {
        let rest = base.strip_prefix("https://")?;
        let host = rest.split(['/', '?', '#']).next()?;
        format!("https://{host}{location}")
    } else {
        return None;
    };
    is_allowed_url(&target).then_some(target)
}

/// Files that are older than `max_age` at `now`.
pub fn files_to_delete(files: &[(PathBuf, SystemTime)], now: SystemTime, max_age: Duration) -> Vec<PathBuf> {
    files
        .iter()
        .filter(|(_, modified)| now.duration_since(*modified).is_ok_and(|age| age > max_age))
        .map(|(path, _)| path.clone())
        .collect()
}

/// Deletes the old files of `dir`; returns how many went away. Errors are ignored.
pub fn cleanup_dir(dir: &Path, now: SystemTime, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let files: Vec<(PathBuf, SystemTime)> = entries
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok().filter(|m| m.is_file())?;
            Some((entry.path(), meta.modified().ok()?))
        })
        .collect();
    files_to_delete(&files, now, max_age).into_iter().filter(|path| std::fs::remove_file(path).is_ok()).count()
}

/// `(mime, bytes)` of a base64 `data:image/...` URL; `None` for anything else or when too big.
pub fn parse_data_url(url: &str) -> Option<(String, Vec<u8>)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let mut parts = meta.split(';');
    let mime = parts.next()?.trim().to_ascii_lowercase();
    if !mime.starts_with("image/") || !parts.any(|p| p.trim().eq_ignore_ascii_case("base64")) {
        return None;
    }
    if payload.len() as u64 > MAX_BYTES * 4 / 3 + 8 {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(payload.trim()).ok()?;
    Some((mime, bytes))
}

fn image_format(mime: &str) -> Option<ImageFormat> {
    Some(match ext_for_content_type(mime)? {
        "png" => ImageFormat::Png,
        "jpg" => ImageFormat::Jpeg,
        "gif" => ImageFormat::Gif,
        "webp" => ImageFormat::Webp,
        "bmp" => ImageFormat::Bmp,
        "svg" => ImageFormat::Svg,
        _ => return None,
    })
}

// ---- signed (private) image URLs -------------------------------------------------------------

fn re_img() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<img\b([^>]*)>").expect("valid regex"))
}

fn is_signed(url: &str) -> bool {
    url.contains("private-user-images.githubusercontent.com") || url.contains("jwt=") || url.contains("camo.")
}

/// `(original, signed)` pairs found in GitHub's rendered `bodyHTML`. The original is the URL the
/// markdown uses (`data-canonical-src`, else the href of the wrapping link), the signed one is the
/// short-lived URL that works without authentication. Fail-soft: anything odd is skipped.
pub fn signed_image_urls(body_html: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for m in re_img().captures_iter(body_html) {
        let attrs = &m[1];
        let Some(src) = attr_value(attrs, "src").filter(|s| s.starts_with("https://")) else { continue };
        let original = attr_value(attrs, "data-canonical-src")
            .filter(|c| c.starts_with("https://"))
            .or_else(|| {
                let start = m.get(0)?.start();
                wrapping_href(&body_html[..start]).filter(|_| is_signed(&src))
            });
        let Some(original) = original else { continue };
        if original != src && !out.iter().any(|(o, _)| *o == original) {
            out.push((original, src));
        }
    }
    out
}

/// `href` of an `<a ...>` tag that ends right before the end of `before` (whitespace allowed).
fn wrapping_href(before: &str) -> Option<String> {
    let trimmed = before.trim_end();
    let start = trimmed.rfind("<a")?;
    let tag = &trimmed[start..];
    let is_anchor = tag.len() > 2 && tag.as_bytes()[2].is_ascii_whitespace() && tag.ends_with('>');
    if !is_anchor || tag[1..tag.len() - 1].contains('<') {
        return None;
    }
    attr_value(&tag[2..tag.len() - 1], "href").filter(|h| h.starts_with("https://"))
}

// ---- the cache -------------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    Ready(PathBuf),
    /// Not started: download `0` (the signed URL when known) and call `finish` afterwards.
    Start(String),
    Pending,
    Failed,
}

#[derive(Default)]
struct State {
    ready: HashMap<String, PathBuf>,
    inflight: HashSet<String>,
    failed: HashSet<String>,
    signed: HashMap<String, String>,
    data: HashMap<String, Option<Arc<Image>>>,
}

pub struct ImageCache {
    dir: PathBuf,
    state: Mutex<State>,
    /// Woken after every finished download so the UI can redraw.
    notify: Option<async_channel::Sender<()>>,
}

impl ImageCache {
    pub fn new(dir: PathBuf, notify: Option<async_channel::Sender<()>>) -> Self {
        Self { dir, state: Mutex::new(State::default()), notify }
    }

    fn cached_file(&self, url: &str) -> Option<PathBuf> {
        let key = cache_key(url);
        EXTENSIONS
            .iter()
            .map(|ext| self.dir.join(format!("{key}.{ext}")))
            .find(|path| path.is_file())
    }

    pub fn lookup(&self, url: &str) -> Lookup {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(path) = state.ready.get(url) {
            return Lookup::Ready(path.clone());
        }
        if state.failed.contains(url) {
            return Lookup::Failed;
        }
        if state.inflight.contains(url) {
            return Lookup::Pending;
        }
        if let Some(path) = self.cached_file(url) {
            state.ready.insert(url.to_owned(), path.clone());
            return Lookup::Ready(path);
        }
        if state.inflight.len() >= MAX_INFLIGHT {
            return Lookup::Pending;
        }
        let fetch = state.signed.get(url).cloned().unwrap_or_else(|| url.to_owned());
        if !is_allowed_url(&fetch) {
            state.failed.insert(url.to_owned());
            return Lookup::Failed;
        }
        state.inflight.insert(url.to_owned());
        Lookup::Start(fetch)
    }

    /// Remembers the signed download URL of `original`. A new signed URL gives a failed image
    /// another chance (the old one may have expired).
    pub fn register_signed(&self, original: &str, signed: &str) {
        if original == signed {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.signed.insert(original.to_owned(), signed.to_owned()).as_deref() != Some(signed) {
            state.failed.remove(original);
        }
    }

    pub fn finish(&self, url: &str, result: Result<PathBuf, String>) {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.inflight.remove(url);
            match result {
                Ok(path) => {
                    state.ready.insert(url.to_owned(), path);
                }
                Err(error) => {
                    tracing::debug!("gh image {url}: {error}");
                    state.failed.insert(url.to_owned());
                }
            }
        }
        if let Some(notify) = &self.notify {
            let _ = notify.try_send(());
        }
    }

    fn data_image(&self, url: &str) -> Option<Arc<Image>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .data
            .entry(url.to_owned())
            .or_insert_with(|| {
                let (mime, bytes) = parse_data_url(url)?;
                Some(Arc::new(Image::from_bytes(image_format(&mime)?, bytes)))
            })
            .clone()
    }
}

// ---- downloading -----------------------------------------------------------------------------

/// Blocking download of `fetch_url` into `dir` as `<sha256(original)>.<ext>`.
fn download(fetch_url: &str, original: &str, dir: &Path) -> Result<PathBuf, String> {
    let agent = ureq::AgentBuilder::new().timeout(TIMEOUT).redirects(0).user_agent("sich").build();
    let mut url = fetch_url.to_owned();
    for _ in 0..=MAX_REDIRECTS {
        if !is_allowed_url(&url) {
            return Err("only https images are loaded".to_owned());
        }
        let response = match agent.get(&url).call() {
            Ok(response) => response,
            Err(ureq::Error::Status(code, response)) if (300..400).contains(&code) => response,
            Err(error) => return Err(error.to_string()),
        };
        if (300..400).contains(&response.status()) {
            let location = response.header("location").ok_or("redirect without location")?;
            url = resolve_redirect(&url, location).ok_or("redirect to a disallowed url")?;
            continue;
        }
        let ext = ext_for_content_type(response.content_type()).ok_or("not an image")?;
        let length = response.header("content-length").and_then(|v| v.trim().parse::<u64>().ok());
        if !size_allowed(length) {
            return Err("image is too big".to_owned());
        }
        let mut bytes = Vec::new();
        response.into_reader().take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err("image is too big".to_owned());
        }
        if bytes.is_empty() {
            return Err("empty image".to_owned());
        }
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let target = dir.join(cache_file_name(original, ext));
        let partial = dir.join(format!("{}.part{}", cache_key(original), std::process::id()));
        std::fs::write(&partial, &bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&partial, &target).map_err(|e| {
            let _ = std::fs::remove_file(&partial);
            e.to_string()
        })?;
        return Ok(target);
    }
    Err("too many redirects".to_owned())
}

fn spawn_download(cache: Arc<ImageCache>, original: String, fetch_url: String) {
    let spawned = std::thread::Builder::new().name("gh-image".into()).spawn({
        let cache = cache.clone();
        let original = original.clone();
        move || {
            let result = download(&fetch_url, &original, &cache.dir);
            cache.finish(&original, result);
        }
    });
    if spawned.is_err() {
        cache.finish(&original, Err("cannot start a thread".to_owned()));
    }
}

// ---- global instance and the resolver --------------------------------------------------------

static CACHE: OnceLock<Arc<ImageCache>> = OnceLock::new();

/// Starts the cache: old files are removed on a background thread and every finished download
/// redraws the windows. Call once at startup.
pub fn init(cx: &mut App) {
    let Some(dir) = cache_dir() else { return };
    let (tx, rx) = async_channel::unbounded::<()>();
    if CACHE.set(Arc::new(ImageCache::new(dir.clone(), Some(tx)))).is_err() {
        return;
    }
    std::thread::spawn(move || {
        cleanup_dir(&dir, SystemTime::now(), MAX_AGE);
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        while rx.recv().await.is_ok() {
            while rx.try_recv().is_ok() {}
            let _ = cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
}

pub fn register_signed(original: &str, signed: &str) {
    if let Some(cache) = CACHE.get() {
        cache.register_signed(original, signed);
    }
}

/// Registers every signed image URL found in a rendered `bodyHTML`.
pub fn register_from_html(body_html: &str) {
    for (original, signed) in signed_image_urls(body_html) {
        register_signed(&original, &signed);
    }
}

fn pending() -> ImageSource {
    ImageSource::from(|_: &mut Window, _: &mut App| None)
}

/// The `TextView::image_source` resolver: a cached file, an inline `data:` image, or an empty
/// placeholder while the download runs (the windows are redrawn when it finishes).
pub fn resolve(uri: &SharedUri) -> ImageSource {
    let url = uri.to_string();
    let Some(cache) = CACHE.get() else { return pending() };
    if url.starts_with("data:") {
        return cache.data_image(&url).map_or_else(pending, ImageSource::Image);
    }
    match cache.lookup(&url) {
        Lookup::Ready(path) => ImageSource::from(path),
        Lookup::Start(fetch) => {
            spawn_download(cache.clone(), url, fetch);
            pending()
        }
        Lookup::Pending | Lookup::Failed => pending(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache(dir: &Path) -> ImageCache {
        ImageCache::new(dir.to_path_buf(), None)
    }

    #[test]
    fn key_is_a_stable_sha256_hex() {
        assert_eq!(cache_key("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(cache_file_name("abc", "png"), format!("{}.png", cache_key("abc")));
        assert_ne!(cache_key("a"), cache_key("b"));
    }

    #[test]
    fn extensions_from_content_types() {
        assert_eq!(ext_for_content_type("image/png"), Some("png"));
        assert_eq!(ext_for_content_type("IMAGE/JPEG; charset=x"), Some("jpg"));
        assert_eq!(ext_for_content_type(" image/svg+xml "), Some("svg"));
        assert_eq!(ext_for_content_type("image/webp"), Some("webp"));
        assert_eq!(ext_for_content_type("image/gif"), Some("gif"));
        assert_eq!(ext_for_content_type("image/tiff"), None);
        assert_eq!(ext_for_content_type("text/html"), None);
        assert_eq!(ext_for_content_type("application/octet-stream"), None);
        assert_eq!(ext_for_content_type(""), None);
        assert_eq!(ext_for_content_type("video/mp4"), None);
    }

    #[test]
    fn only_https_urls_are_allowed() {
        assert!(is_allowed_url("https://github.com/a.png"));
        assert!(is_allowed_url("https://x.io"));
        for bad in ["http://x.io/a.png", "file:///etc/passwd", "ftp://x/a", "https://", "https:///a", "//x.io/a", "https://x.io/a b", "javascript:1", ""] {
            assert!(!is_allowed_url(bad), "{bad}");
        }
    }

    #[test]
    fn size_guard() {
        assert!(size_allowed(None));
        assert!(size_allowed(Some(0)));
        assert!(size_allowed(Some(MAX_BYTES)));
        assert!(!size_allowed(Some(MAX_BYTES + 1)));
    }

    #[test]
    fn redirects_are_resolved_and_validated() {
        let base = "https://github.com/user-attachments/assets/x";
        assert_eq!(resolve_redirect(base, "https://cdn.io/a.png").as_deref(), Some("https://cdn.io/a.png"));
        assert_eq!(resolve_redirect(base, "/other?a=1").as_deref(), Some("https://github.com/other?a=1"));
        assert_eq!(resolve_redirect(base, "//cdn.io/a").as_deref(), Some("https://cdn.io/a"));
        assert_eq!(resolve_redirect(base, "http://cdn.io/a"), None);
        assert_eq!(resolve_redirect(base, "relative/path"), None);
        assert_eq!(resolve_redirect("http://x.io/a", "/b"), None);
        assert_eq!(resolve_redirect(base, ""), None);
    }

    #[test]
    fn old_files_are_selected_for_cleanup() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100 * 24 * 3600);
        let day = Duration::from_secs(24 * 3600);
        let files = vec![
            (PathBuf::from("old"), now - day * 31),
            (PathBuf::from("edge"), now - day * 30),
            (PathBuf::from("new"), now - day),
            (PathBuf::from("future"), now + day),
        ];
        assert_eq!(files_to_delete(&files, now, MAX_AGE), vec![PathBuf::from("old")]);
        assert!(files_to_delete(&[], now, MAX_AGE).is_empty());
    }

    #[test]
    fn cleanup_deletes_only_old_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.png"), b"x").unwrap();
        std::fs::write(dir.path().join("b.png"), b"x").unwrap();
        let far_future = SystemTime::now() + Duration::from_secs(60 * 24 * 3600);
        assert_eq!(cleanup_dir(dir.path(), far_future, MAX_AGE), 2);
        std::fs::write(dir.path().join("c.png"), b"x").unwrap();
        assert_eq!(cleanup_dir(dir.path(), SystemTime::now(), MAX_AGE), 0);
        assert!(dir.path().join("c.png").exists());
        assert_eq!(cleanup_dir(&dir.path().join("missing"), SystemTime::now(), MAX_AGE), 0);
    }

    #[test]
    fn data_urls() {
        let (mime, bytes) = parse_data_url("data:image/png;base64,aGVsbG8=").unwrap();
        assert_eq!((mime.as_str(), bytes.as_slice()), ("image/png", &b"hello"[..]));
        assert!(parse_data_url("data:text/plain;base64,aGVsbG8=").is_none());
        assert!(parse_data_url("data:image/png,raw").is_none());
        assert!(parse_data_url("data:image/png;base64,@@@").is_none());
        assert!(parse_data_url("https://x.io/a.png").is_none());
    }

    #[test]
    fn lookup_flow_downloads_once_and_remembers_failures() {
        let dir = tempfile::tempdir().unwrap();
        let cache = cache(dir.path());
        let url = "https://x.io/a.png";
        assert_eq!(cache.lookup(url), Lookup::Start(url.to_owned()));
        assert_eq!(cache.lookup(url), Lookup::Pending, "in flight: no second download");
        cache.finish(url, Err("boom".into()));
        assert_eq!(cache.lookup(url), Lookup::Failed);
        assert_eq!(cache.lookup(url), Lookup::Failed, "failures are not retried");

        let other = "https://x.io/b.png";
        assert_eq!(cache.lookup(other), Lookup::Start(other.to_owned()));
        let file = dir.path().join(cache_file_name(other, "png"));
        std::fs::write(&file, b"png").unwrap();
        cache.finish(other, Ok(file.clone()));
        assert_eq!(cache.lookup(other), Lookup::Ready(file));
    }

    #[test]
    fn lookup_uses_files_already_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let url = "https://x.io/c.svg";
        let file = dir.path().join(cache_file_name(url, "svg"));
        std::fs::write(&file, b"<svg/>").unwrap();
        assert_eq!(cache(dir.path()).lookup(url), Lookup::Ready(file));
    }

    #[test]
    fn lookup_rejects_non_https_without_downloading() {
        let dir = tempfile::tempdir().unwrap();
        let cache = cache(dir.path());
        assert_eq!(cache.lookup("http://x.io/a.png"), Lookup::Failed);
        assert_eq!(cache.lookup("file:///c/a.png"), Lookup::Failed);
    }

    #[test]
    fn concurrent_downloads_are_capped() {
        let dir = tempfile::tempdir().unwrap();
        let cache = cache(dir.path());
        for i in 0..MAX_INFLIGHT {
            assert!(matches!(cache.lookup(&format!("https://x.io/{i}.png")), Lookup::Start(_)));
        }
        let extra = "https://x.io/extra.png";
        assert_eq!(cache.lookup(extra), Lookup::Pending);
        cache.finish("https://x.io/0.png", Err("x".into()));
        assert!(matches!(cache.lookup(extra), Lookup::Start(_)));
    }

    #[test]
    fn signed_urls_are_used_for_download_but_not_for_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let cache = cache(dir.path());
        let original = "https://github.com/user-attachments/assets/aaaa";
        let signed = "https://private-user-images.githubusercontent.com/1/a.png?jwt=abc";
        cache.register_signed(original, signed);
        assert_eq!(cache.lookup(original), Lookup::Start(signed.to_owned()));
        cache.finish(original, Err("expired".into()));
        assert_eq!(cache.lookup(original), Lookup::Failed);
        // Same signed URL again: still failed. A fresh one: another chance.
        cache.register_signed(original, signed);
        assert_eq!(cache.lookup(original), Lookup::Failed);
        cache.register_signed(original, "https://private-user-images.githubusercontent.com/1/a.png?jwt=def");
        assert!(matches!(cache.lookup(original), Lookup::Start(url) if url.ends_with("jwt=def")));
    }

    #[test]
    fn signed_urls_from_private_body_html() {
        let html = r#"<p dir="auto"><a target="_blank" rel="noopener noreferrer" href="https://github.com/user-attachments/assets/1111-aaaa"><img src="https://private-user-images.githubusercontent.com/123/456-x.png?jwt=eyJ0eXAi.abc&amp;sig=1" alt="shot" style="max-width: 100%;"></a></p>"#;
        assert_eq!(
            signed_image_urls(html),
            vec![(
                "https://github.com/user-attachments/assets/1111-aaaa".to_owned(),
                "https://private-user-images.githubusercontent.com/123/456-x.png?jwt=eyJ0eXAi.abc&sig=1".to_owned()
            )]
        );
    }

    #[test]
    fn signed_urls_prefer_data_canonical_src() {
        let html = r#"<img src="https://camo.githubusercontent.com/abcdef" alt="b" data-canonical-src="https://img.shields.io/badge/a-b-green" style="max-width: 100%;">
        <a href="https://x.io/link"><img data-canonical-src='https://other.io/p.png' src='https://camo.githubusercontent.com/2'></a>"#;
        assert_eq!(
            signed_image_urls(html),
            vec![
                ("https://img.shields.io/badge/a-b-green".to_owned(), "https://camo.githubusercontent.com/abcdef".to_owned()),
                ("https://other.io/p.png".to_owned(), "https://camo.githubusercontent.com/2".to_owned()),
            ]
        );
    }

    #[test]
    fn signed_urls_fail_soft() {
        assert!(signed_image_urls("").is_empty());
        assert!(signed_image_urls("<img>").is_empty());
        assert!(signed_image_urls("<img src=\"https://x.io/a.png\">").is_empty(), "nothing to map");
        // An ordinary link around an ordinary image is not a signed pair.
        assert!(signed_image_urls("<a href=\"https://x.io/l\"><img src=\"https://x.io/a.png\"></a>").is_empty());
        // Non-https is ignored; broken markup does not panic.
        assert!(signed_image_urls("<a href=\"http://x\"><img src=\"http://y?jwt=1\">").is_empty());
        assert!(signed_image_urls("<a href=\"https://x.io/o\"><img src=\"https://y.io/?jwt=1").is_empty());
        assert!(signed_image_urls("<a <img src=\"https://y.io/?jwt=1\">").is_empty());
    }

    #[test]
    fn signed_urls_are_deduplicated() {
        let one = r#"<a href="https://github.com/user-attachments/assets/z"><img src="https://private-user-images.githubusercontent.com/z?jwt=1"></a>"#;
        assert_eq!(signed_image_urls(&format!("{one}{one}")).len(), 1);
    }
}
