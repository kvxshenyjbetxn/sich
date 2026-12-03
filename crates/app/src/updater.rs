//! Portable-zip auto-updater backed by GitHub Releases of the public Sich repository.
//!
//! The logic is split into pure, tested pieces (release parsing, checksum parsing, applying a zip
//! onto a directory) and thin network glue (`fetch_latest`, `download`). The UI lives in
//! `update_dialog` and `app_view`.

use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

/// Updates are only offered by official release builds (the release script sets `SICH_RELEASE`).
pub const OFFICIAL: bool = option_env!("SICH_RELEASE").is_some();

const LATEST_URL: &str = "https://api.github.com/repos/kvxshenyjbetxn/sich/releases/latest";
const USER_AGENT: &str = "sich-updater";
const STAGE_DIR: &str = ".sich-update";
const STAGED_SUBDIR: &str = "staged";
const REQUIRED_FILE: &str = if cfg!(windows) { "sich.exe" } else { "sich" };
const MAX_JSON_BYTES: u64 = 4 * 1024 * 1024;
const MAX_NOTES_CHARS: usize = 4000;
const MAX_OLD_SUFFIX: u32 = 100;
const MAC_STAGE_PREFIX: &str = ".sich-update-";
/// Name of the bundle inside the macOS release zip.
const RELEASE_APP_NAME: &str = "Sich.app";

/// First check delay after startup and the interval between checks.
pub const FIRST_CHECK_DELAY: Duration = Duration::from_secs(10);
pub const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// The install directory is not writable (e.g. Program Files).
#[derive(Debug)]
pub struct NoWriteAccess;

impl std::fmt::Display for NoWriteAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no write access to the install directory")
    }
}

impl std::error::Error for NoWriteAccess {}

/// The user cancelled the download.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("update cancelled")
    }
}

impl std::error::Error for Cancelled {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: semver::Version,
    pub notes: String,
    pub zip_name: String,
    pub zip_url: String,
    pub zip_size: u64,
    pub sha_url: String,
}

#[derive(Deserialize)]
struct RawRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<RawAsset>,
}

#[derive(Deserialize)]
struct RawAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Platforms that have release assets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    WindowsX64,
    MacArm64,
    Other,
}

impl Platform {
    /// Maps `std::env::consts::{OS, ARCH}` values to a release platform.
    pub fn detect(os: &str, arch: &str) -> Platform {
        match (os, arch) {
            ("windows", "x86_64") => Platform::WindowsX64,
            ("macos", "aarch64") => Platform::MacArm64,
            _ => Platform::Other,
        }
    }

    pub fn current() -> Platform {
        Platform::detect(std::env::consts::OS, std::env::consts::ARCH)
    }
}

/// Release zip name for `platform`; `None` when there are no builds for it.
pub fn asset_name(version: &semver::Version, platform: Platform) -> Option<String> {
    let suffix = match platform {
        Platform::WindowsX64 => "windows-x64",
        Platform::MacArm64 => "macos-arm64",
        Platform::Other => return None,
    };
    Some(format!("sich-{version}-{suffix}.zip"))
}

/// Parses the GitHub "latest release" JSON; `Some` only when it is newer than `current`.
pub fn parse_release(json: &str, current: &semver::Version) -> Result<Option<Release>> {
    parse_release_for(json, current, Platform::current())
}

/// A release without the zip for `platform` is "no update yet", not an error.
pub fn parse_release_for(json: &str, current: &semver::Version, platform: Platform) -> Result<Option<Release>> {
    let raw: RawRelease = serde_json::from_str(json).context("invalid release JSON")?;
    if raw.draft || raw.prerelease {
        return Ok(None);
    }
    let tag = raw.tag_name.trim();
    let version = semver::Version::parse(tag.strip_prefix('v').unwrap_or(tag))
        .with_context(|| format!("bad release tag {tag:?}"))?;
    if version <= *current {
        return Ok(None);
    }
    let Some(zip_name) = asset_name(&version, platform) else {
        tracing::debug!("no release builds for {platform:?}");
        return Ok(None);
    };
    let sha_name = format!("{zip_name}.sha256");
    let find = |name: &str| raw.assets.iter().find(|a| a.name == name);
    let Some(zip) = find(&zip_name) else {
        tracing::debug!("release {version} has no asset {zip_name}; no update yet");
        return Ok(None);
    };
    let sha = find(&sha_name).ok_or_else(|| anyhow!("release {version} has no asset {sha_name}"))?;
    Ok(Some(Release {
        version,
        notes: truncate_notes(raw.body.as_deref().unwrap_or(""), MAX_NOTES_CHARS),
        zip_name,
        zip_url: zip.browser_download_url.clone(),
        zip_size: zip.size,
        sha_url: sha.browser_download_url.clone(),
    }))
}

/// Normalizes line endings and cuts very long notes at a char boundary.
pub fn truncate_notes(notes: &str, max_chars: usize) -> String {
    let notes = notes.replace("\r\n", "\n");
    let notes = notes.trim();
    if notes.chars().count() <= max_chars {
        return notes.to_string();
    }
    let cut: String = notes.chars().take(max_chars).collect();
    format!("{}…", cut.trim_end())
}

/// Extracts the hex digest from a `sha256sum` style file for `zip_name`.
pub fn parse_sha256(text: &str, zip_name: &str) -> Result<String> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(hash), name) = (parts.next(), parts.next()) else { continue };
        let name = name.map(|n| n.trim_start_matches('*'));
        if name.is_some_and(|n| n != zip_name) {
            continue;
        }
        if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(hash.to_ascii_lowercase());
        }
    }
    bail!("no valid sha256 for {zip_name}")
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Shared download progress (polled by the UI).
#[derive(Default)]
pub struct Progress {
    pub downloaded: AtomicU64,
    pub total: AtomicU64,
    pub cancelled: AtomicBool,
}

impl Progress {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> (u64, u64) {
        (self.downloaded.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed))
    }
}

/// Whole percent in 0..=100; 0 when the total is unknown.
pub fn percent(done: u64, total: u64) -> u32 {
    if total == 0 { 0 } else { (done.min(total) * 100 / total) as u32 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Downloading,
    Verifying,
    Installing,
}

pub fn current_version() -> semver::Version {
    semver::Version::parse(env!("CARGO_PKG_VERSION")).expect("workspace version is valid semver")
}

/// Directory the update is staged in: next to the exe on Windows, the folder holding the
/// `.app` bundle on macOS (`None` there when not running from a bundle).
pub fn install_dir() -> Option<PathBuf> {
    install_dir_for(&crate::daemon_host::launcher_exe()?, cfg!(target_os = "macos"))
}

pub fn install_dir_for(exe: &Path, mac: bool) -> Option<PathBuf> {
    if mac {
        bundle_root(exe)?.parent().map(Path::to_path_buf)
    } else {
        exe.parent().map(Path::to_path_buf)
    }
}

/// `X.app/Contents/MacOS/sich` -> `X.app`.
pub fn bundle_root(exe: &Path) -> Option<PathBuf> {
    if !crate::daemon_host::in_app_bundle(exe) {
        return None;
    }
    exe.parent()?.parent()?.parent().map(Path::to_path_buf)
}

/// Maps an exe path inside a renamed `X.app.old` bundle back to the live `X.app` bundle, so a
/// restart after an update launches the new build (`current_exe()` may follow the rename).
pub fn relaunch_exe(exe: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in exe.components() {
        let name = comp.as_os_str().to_string_lossy();
        match name.strip_suffix(".app.old") {
            Some(base) if !base.is_empty() => out.push(format!("{base}.app")),
            _ => out.push(comp.as_os_str()),
        }
    }
    out
}

/// Why updating in place is impossible on this install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockReason {
    /// macOS, not running from an `.app` bundle.
    NotInBundle,
    /// Gatekeeper App Translocation or a read-only / unwritable folder.
    MoveToApplications,
}

impl std::fmt::Display for BlockReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            BlockReason::NotInBundle => "not running from an app bundle",
            BlockReason::MoveToApplications => "app is translocated or its folder is read-only",
        })
    }
}

impl std::error::Error for BlockReason {}

pub fn is_translocated(path: &Path) -> bool {
    path.to_string_lossy().replace('\\', "/").contains("/AppTranslocation/")
}

/// Pure decision. Windows never blocks here (`ensure_writable` reports unwritable folders).
pub fn block_reason(exe: &Path, mac: bool, parent_writable: impl Fn(&Path) -> bool) -> Option<BlockReason> {
    if !mac {
        return None;
    }
    let Some(bundle) = bundle_root(exe) else { return Some(BlockReason::NotInBundle) };
    if is_translocated(&bundle) {
        return Some(BlockReason::MoveToApplications);
    }
    match bundle.parent() {
        Some(parent) if parent_writable(parent) => None,
        _ => Some(BlockReason::MoveToApplications),
    }
}

/// True when a file can be created in `dir`.
pub fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".sich-write-probe-{}", std::process::id()));
    let ok = fs::write(&probe, b"").is_ok();
    let _ = fs::remove_file(&probe);
    ok
}

/// `block_reason` for the running app.
pub fn current_block() -> Option<BlockReason> {
    let mac = cfg!(target_os = "macos");
    if !mac {
        return None;
    }
    match crate::daemon_host::launcher_exe() {
        Some(exe) => block_reason(&exe, mac, dir_writable),
        None => Some(BlockReason::NotInBundle),
    }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(30))
        .build()
}

fn read_limited(resp: ureq::Response, limit: u64) -> Result<String> {
    let mut text = String::new();
    resp.into_reader().take(limit).read_to_string(&mut text)?;
    Ok(text)
}

/// Blocking: asks GitHub for the latest release.
pub fn fetch_latest(current: &semver::Version) -> Result<Option<Release>> {
    let resp = agent()
        .get(LATEST_URL)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.github+json")
        .call()
        .context("release check failed")?;
    parse_release(&read_limited(resp, MAX_JSON_BYTES)?, current)
}

/// Fails with `NoWriteAccess` when files cannot be created in `install_dir`.
pub fn ensure_writable(install_dir: &Path) -> Result<()> {
    let stage = install_dir.join(STAGE_DIR);
    let probe = || -> std::io::Result<()> {
        fs::create_dir_all(&stage)?;
        let p = stage.join(".probe");
        fs::write(&p, b"")?;
        fs::remove_file(&p)
    };
    probe().map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            anyhow::Error::new(NoWriteAccess)
        } else {
            anyhow::Error::new(e).context("prepare update directory")
        }
    })
}

/// Blocking: downloads and verifies the zip; returns its path. Deletes the file on failure.
pub fn download(
    release: &Release,
    install_dir: &Path,
    progress: &Progress,
    on_stage: &dyn Fn(Stage),
) -> Result<PathBuf> {
    let zip_path = install_dir.join(STAGE_DIR).join(&release.zip_name);
    let result = download_inner(release, &zip_path, progress, on_stage);
    if result.is_err() {
        let _ = fs::remove_file(&zip_path);
    }
    result.map(|()| zip_path)
}

fn download_inner(
    release: &Release,
    zip_path: &Path,
    progress: &Progress,
    on_stage: &dyn Fn(Stage),
) -> Result<()> {
    on_stage(Stage::Downloading);
    let agent = agent();
    let resp = agent
        .get(&release.zip_url)
        .set("User-Agent", USER_AGENT)
        .call()
        .context("download failed")?;
    let total = resp
        .header("Content-Length")
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(release.zip_size);
    progress.total.store(total, Ordering::Relaxed);
    progress.downloaded.store(0, Ordering::Relaxed);
    let mut reader = resp.into_reader();
    let mut file = File::create(zip_path).with_context(|| format!("create {}", zip_path.display()))?;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if progress.cancelled.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        let n = reader.read(&mut buf).context("download interrupted")?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        progress.downloaded.fetch_add(n as u64, Ordering::Relaxed);
    }
    file.flush()?;
    drop(file);

    on_stage(Stage::Verifying);
    let sha_text = read_limited(
        agent.get(&release.sha_url).set("User-Agent", USER_AGENT).call().context("checksum download failed")?,
        4096,
    )?;
    let expected = parse_sha256(&sha_text, &release.zip_name)?;
    let actual = sha256_file(zip_path)?;
    if expected != actual {
        bail!("checksum mismatch for {}", release.zip_name);
    }
    Ok(())
}

/// Blocking: the whole update except the restart.
pub fn run_update(
    release: &Release,
    install_dir: &Path,
    progress: &Progress,
    on_stage: &dyn Fn(Stage),
) -> Result<()> {
    if cfg!(target_os = "macos") {
        return run_update_macos(release, install_dir, progress, on_stage);
    }
    ensure_writable(install_dir)?;
    let zip = download(release, install_dir, progress, on_stage)?;
    on_stage(Stage::Installing);
    apply_update(&zip, install_dir)
}

fn run_update_macos(
    release: &Release,
    install_dir: &Path,
    progress: &Progress,
    on_stage: &dyn Fn(Stage),
) -> Result<()> {
    let exe = crate::daemon_host::launcher_exe().ok_or_else(|| anyhow!("cannot locate the executable"))?;
    if let Some(reason) = block_reason(&exe, true, dir_writable) {
        return Err(reason.into());
    }
    let bundle = bundle_root(&exe).ok_or(BlockReason::NotInBundle)?;
    ensure_writable(install_dir)?;
    let zip = download(release, install_dir, progress, on_stage)?;
    on_stage(Stage::Installing);
    apply_bundle(&zip, &bundle, &release.version, &SystemTools)?;
    let _ = fs::remove_dir_all(install_dir.join(STAGE_DIR));
    Ok(())
}

/// External macOS tools used to install a bundle (injectable for tests).
pub trait MacTools {
    /// Extracts the zip into `dest`, preserving permissions and signatures.
    fn extract(&self, zip: &Path, dest: &Path) -> Result<()>;
    /// Strict deep signature validity check.
    fn verify(&self, app: &Path) -> Result<()>;
    /// Raw `codesign -d -r-` output of `app`; `None` when it cannot be read.
    fn requirements_output(&self, app: &Path) -> Option<String>;
    /// Checks that `app` satisfies the requirement text.
    fn verify_requirement(&self, app: &Path, requirement: &str) -> Result<()>;
}

/// Real tools: `ditto` and `codesign`.
pub struct SystemTools;

fn run_tool(cmd: &mut std::process::Command) -> Result<std::process::Output> {
    let out = cmd.output().with_context(|| format!("run {:?}", cmd.get_program()))?;
    if !out.status.success() {
        bail!("{:?} failed: {}", cmd.get_program(), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out)
}

impl MacTools for SystemTools {
    fn extract(&self, zip: &Path, dest: &Path) -> Result<()> {
        run_tool(std::process::Command::new("/usr/bin/ditto").arg("-x").arg("-k").arg(zip).arg(dest)).map(|_| ())
    }

    fn verify(&self, app: &Path) -> Result<()> {
        run_tool(
            std::process::Command::new("/usr/bin/codesign").args(["--verify", "--deep", "--strict"]).arg(app),
        )
        .map(|_| ())
    }

    fn requirements_output(&self, app: &Path) -> Option<String> {
        let out = std::process::Command::new("/usr/bin/codesign").args(["-d", "-r-"]).arg(app).output().ok()?;
        if !out.status.success() {
            return None;
        }
        // Older macOS versions print to stderr; accept both.
        Some(format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }

    fn verify_requirement(&self, app: &Path, requirement: &str) -> Result<()> {
        // A separate argument starting with `=` is requirement text (not a file path).
        run_tool(std::process::Command::new("/usr/bin/codesign").arg("--verify").arg("-R").arg(format!("={requirement}")).arg(app))
            .map(|_| ())
    }
}

/// Extracts the designated requirement from `codesign -d -r-` output. `None` for ad-hoc
/// signatures (`cdhash ...`, no identity to compare) or when there is no such line.
pub fn parse_designated_requirement(output: &str) -> Option<String> {
    let rest = output.lines().find_map(|l| l.trim().strip_prefix("designated =>"))?.trim();
    if rest.is_empty() || rest.starts_with("cdhash") {
        return None;
    }
    Some(rest.to_string())
}

/// The extracted zip must hold exactly the `.app` bundle at its root.
pub fn check_stage_listing(names: &[String], app_name: &str) -> Result<()> {
    if !names.iter().any(|n| n == app_name) {
        bail!("update zip does not contain {app_name}");
    }
    if let Some(extra) = names.iter().find(|n| *n != app_name) {
        bail!("unexpected entry {extra:?} at the root of the update zip");
    }
    Ok(())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// Replaces `bundle` with `new_app` by renames, keeping the old one as `<bundle>.old`.
/// Rolls back when the second rename fails.
pub fn swap_bundle(bundle: &Path, new_app: &Path) -> Result<()> {
    let old = with_suffix(bundle, ".old");
    if old.symlink_metadata().is_ok() {
        fs::remove_dir_all(&old).context("remove previous backup")?;
    }
    fs::rename(bundle, &old).context("move current app aside")?;
    if let Err(err) = fs::rename(new_app, bundle) {
        if let Err(e) = fs::rename(&old, bundle) {
            tracing::error!("update rollback failed for {}: {e}", bundle.display());
        }
        return Err(anyhow::Error::new(err).context("install new app"));
    }
    Ok(())
}

/// macOS apply: stage next to the bundle, verify, swap. `bundle` is the running `X.app`.
pub fn apply_bundle(zip: &Path, bundle: &Path, version: &semver::Version, tools: &dyn MacTools) -> Result<()> {
    let parent = bundle.parent().ok_or_else(|| anyhow!("bundle has no parent directory"))?;
    let stage = parent.join(format!("{MAC_STAGE_PREFIX}{version}"));
    if stage.exists() {
        fs::remove_dir_all(&stage).context("clear staging directory")?;
    }
    fs::create_dir_all(&stage).context("create staging directory")?;
    let result = stage_and_swap(zip, bundle, &stage, tools);
    let _ = fs::remove_dir_all(&stage);
    result
}

fn stage_and_swap(zip: &Path, bundle: &Path, stage: &Path, tools: &dyn MacTools) -> Result<()> {
    tools.extract(zip, stage).context("extract update")?;
    let mut names = Vec::new();
    for entry in fs::read_dir(stage).context("read staging directory")? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    check_stage_listing(&names, RELEASE_APP_NAME)?;
    let new_app = stage.join(RELEASE_APP_NAME);
    tools.verify(&new_app).context("signature check of the new app failed")?;
    if let Some(req) = tools.requirements_output(bundle).as_deref().and_then(parse_designated_requirement) {
        tools
            .verify_requirement(&new_app, &req)
            .context("the new app is not signed by the same identity as the running one")?;
    }
    swap_bundle(bundle, &new_app)
}

/// Leftovers of a previous macOS update among `names` (entries of the bundle's parent).
pub fn mac_leftovers(names: &[String], bundle_name: &str) -> Vec<String> {
    let old = format!("{bundle_name}.old");
    names.iter().filter(|n| **n == old || n.starts_with(MAC_STAGE_PREFIX)).cloned().collect()
}

/// Best-effort removal of `<bundle>.old` and stale stage dirs next to the bundle.
pub fn cleanup_mac(parent: &Path, bundle_name: &str) {
    let Ok(entries) = fs::read_dir(parent) else { return };
    let names: Vec<String> = entries.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
    for name in mac_leftovers(&names, bundle_name) {
        let _ = fs::remove_dir_all(parent.join(name));
    }
}

/// Extracts `zip` and swaps the files into `install_dir`, keeping the old ones as `*.old`.
pub fn apply_update(zip: &Path, install_dir: &Path) -> Result<()> {
    apply_update_with(zip, install_dir, REQUIRED_FILE)
}

fn apply_update_with(zip: &Path, install_dir: &Path, required: &str) -> Result<()> {
    let staged_dir = install_dir.join(STAGE_DIR).join(STAGED_SUBDIR);
    let names = extract(zip, &staged_dir, required)?;
    swap_in(&names, &staged_dir, install_dir)
}

/// Flat, plain file name only (no separators, no `..`, no drive prefixes).
fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':'])
        && Path::new(name).components().count() == 1
}

fn extract(zip_path: &Path, staged_dir: &Path, required: &str) -> Result<Vec<String>> {
    if staged_dir.exists() {
        fs::remove_dir_all(staged_dir).context("clear staging directory")?;
    }
    fs::create_dir_all(staged_dir).context("create staging directory")?;
    let mut archive = zip::ZipArchive::new(File::open(zip_path).context("open update zip")?)
        .context("invalid update zip")?;
    let mut names = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name().to_string();
        if entry.is_dir() {
            bail!("unexpected directory {name:?} in update zip");
        }
        if !is_plain_name(&name) {
            bail!("unsafe entry {name:?} in update zip");
        }
        let mut out = File::create(staged_dir.join(&name))?;
        std::io::copy(&mut entry, &mut out).with_context(|| format!("extract {name}"))?;
        names.push(name);
    }
    if !names.iter().any(|n| n == required) {
        bail!("update zip does not contain {required}");
    }
    names.sort();
    names.dedup();
    Ok(names)
}

/// Chooses a free `<name>.old` (or `.old.N`) path, deleting a stale one when possible.
fn pick_old_path(dir: &Path, name: &str) -> Result<PathBuf> {
    let base = dir.join(format!("{name}.old"));
    let candidates =
        std::iter::once(base).chain((1..=MAX_OLD_SUFFIX).map(|n| dir.join(format!("{name}.old.{n}"))));
    for path in candidates {
        if path.symlink_metadata().is_err() || fs::remove_file(&path).is_ok() {
            return Ok(path);
        }
    }
    bail!("no free backup name for {name}")
}

struct Swapped {
    target: PathBuf,
    old: Option<PathBuf>,
    placed: bool,
}

fn swap_in(names: &[String], staged_dir: &Path, install_dir: &Path) -> Result<()> {
    let mut done: Vec<Swapped> = Vec::new();
    for name in names {
        let target = install_dir.join(name);
        let mut step = Swapped { target: target.clone(), old: None, placed: false };
        let result = (|| -> Result<()> {
            if let Ok(meta) = target.symlink_metadata() {
                if meta.is_dir() {
                    bail!("{} is a directory", target.display());
                }
                let old = pick_old_path(install_dir, name)?;
                fs::rename(&target, &old).with_context(|| format!("move aside {name}"))?;
                step.old = Some(old);
            }
            fs::rename(staged_dir.join(name), &target).with_context(|| format!("install {name}"))?;
            step.placed = true;
            Ok(())
        })();
        done.push(step);
        if let Err(err) = result {
            rollback(&done);
            return Err(err);
        }
    }
    Ok(())
}

fn rollback(done: &[Swapped]) {
    for step in done.iter().rev() {
        if step.placed {
            let _ = fs::remove_file(&step.target);
        }
        if let Some(old) = &step.old {
            if let Err(e) = fs::rename(old, &step.target) {
                tracing::error!("update rollback failed for {}: {e}", step.target.display());
            }
        }
    }
}

/// Files a release ships; only their `.old` leftovers are ever deleted.
const SHIPPED_FILES: [&str; 4] = ["sich.exe", "sich-cli.exe", "conpty.dll", "OpenConsole.exe"];

fn is_old_name(name: &str) -> bool {
    let base = match name.rsplit_once('.') {
        Some((rest, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => rest,
        _ => name,
    };
    base.strip_suffix(".old").is_some_and(|file| SHIPPED_FILES.iter().any(|s| s.eq_ignore_ascii_case(file)))
}

/// Best-effort removal of leftovers from a previous update.
pub fn cleanup_old(install_dir: &Path) {
    if let Ok(entries) = fs::read_dir(install_dir) {
        for entry in entries.flatten() {
            let is_file = entry.file_type().is_ok_and(|t| t.is_file());
            if is_file && entry.file_name().to_str().is_some_and(is_old_name) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    let _ = fs::remove_dir_all(install_dir.join(STAGE_DIR));
    if cfg!(target_os = "macos")
        && let Some(exe) = crate::daemon_host::launcher_exe()
        && let Some(name) = bundle_root(&exe).and_then(|b| b.file_name().map(|n| n.to_string_lossy().into_owned()))
    {
        cleanup_mac(install_dir, &name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fixtures below are Windows releases regardless of the host platform.
    fn parse_release(json: &str, current: &semver::Version) -> Result<Option<Release>> {
        parse_release_for(json, current, Platform::WindowsX64)
    }

    fn ver(s: &str) -> semver::Version {
        semver::Version::parse(s).unwrap()
    }

    fn release_json(tag: &str, draft: bool, pre: bool, assets: &[&str]) -> String {
        let assets: Vec<_> = assets
            .iter()
            .map(|n| format!(r#"{{"name":"{n}","browser_download_url":"https://x/{n}","size":1234}}"#))
            .collect();
        format!(
            r#"{{"tag_name":"{tag}","body":"notes\r\nline","draft":{draft},"prerelease":{pre},"assets":[{}]}}"#,
            assets.join(",")
        )
    }

    const ASSETS: [&str; 2] = ["sich-0.2.0-windows-x64.zip", "sich-0.2.0-windows-x64.zip.sha256"];

    #[test]
    fn newer_release_is_returned() {
        let r = parse_release(&release_json("v0.2.0", false, false, &ASSETS), &ver("0.1.0")).unwrap().unwrap();
        assert_eq!(r.version, ver("0.2.0"));
        assert_eq!(r.notes, "notes\nline");
        assert_eq!(r.zip_name, "sich-0.2.0-windows-x64.zip");
        assert_eq!(r.zip_url, "https://x/sich-0.2.0-windows-x64.zip");
        assert_eq!(r.zip_size, 1234);
        assert_eq!(r.sha_url, "https://x/sich-0.2.0-windows-x64.zip.sha256");
    }

    #[test]
    fn same_or_older_release_is_none() {
        let json = release_json("v0.2.0", false, false, &ASSETS);
        assert!(parse_release(&json, &ver("0.2.0")).unwrap().is_none());
        assert!(parse_release(&json, &ver("0.3.0")).unwrap().is_none());
    }

    #[test]
    fn tag_without_v_prefix_works() {
        assert!(parse_release(&release_json("0.2.0", false, false, &ASSETS), &ver("0.1.0")).unwrap().is_some());
    }

    #[test]
    fn draft_and_prerelease_are_skipped() {
        assert!(parse_release(&release_json("v0.2.0", true, false, &ASSETS), &ver("0.1.0")).unwrap().is_none());
        assert!(parse_release(&release_json("v0.2.0", false, true, &ASSETS), &ver("0.1.0")).unwrap().is_none());
    }

    #[test]
    fn missing_assets_are_an_error() {
        let only_zip = release_json("v0.2.0", false, false, &ASSETS[..1]);
        assert!(parse_release(&only_zip, &ver("0.1.0")).is_err());
    }

    #[test]
    fn garbage_is_an_error() {
        assert!(parse_release("not json", &ver("0.1.0")).is_err());
        assert!(parse_release(&release_json("latest", false, false, &ASSETS), &ver("0.1.0")).is_err());
    }

    #[test]
    fn missing_body_gives_empty_notes() {
        let json = r#"{"tag_name":"v0.2.0","assets":[
            {"name":"sich-0.2.0-windows-x64.zip","browser_download_url":"u1"},
            {"name":"sich-0.2.0-windows-x64.zip.sha256","browser_download_url":"u2"}]}"#;
        let r = parse_release(json, &ver("0.1.0")).unwrap().unwrap();
        assert_eq!(r.notes, "");
    }

    #[test]
    fn long_notes_are_truncated() {
        assert_eq!(truncate_notes("short", 10), "short");
        let cut = truncate_notes(&"я".repeat(50), 10);
        assert_eq!(cut.chars().count(), 11);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn sha256_line_parses() {
        let hash = "ab".repeat(32);
        assert_eq!(parse_sha256(&format!("{hash}  a.zip\n"), "a.zip").unwrap(), hash);
        assert_eq!(parse_sha256(&format!("{}  *a.zip\n", hash.to_uppercase()), "a.zip").unwrap(), hash);
        assert_eq!(parse_sha256(&format!("{hash}\n"), "a.zip").unwrap(), hash);
    }

    #[test]
    fn sha256_rejects_wrong_name_and_bad_hash() {
        let hash = "ab".repeat(32);
        assert!(parse_sha256(&format!("{hash}  other.zip\n"), "a.zip").is_err());
        assert!(parse_sha256("xyz  a.zip\n", "a.zip").is_err());
        assert!(parse_sha256("", "a.zip").is_err());
    }

    #[test]
    fn sha256_of_file_matches_known_digest() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        fs::write(&p, b"abc").unwrap();
        assert_eq!(
            sha256_file(&p).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(sha256_file(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn percent_is_clamped() {
        assert_eq!(percent(0, 0), 0);
        assert_eq!(percent(50, 200), 25);
        assert_eq!(percent(300, 200), 100);
    }

    #[test]
    fn progress_cancel_and_snapshot() {
        let p = Progress::default();
        p.total.store(10, Ordering::Relaxed);
        p.downloaded.store(4, Ordering::Relaxed);
        assert_eq!(p.snapshot(), (4, 10));
        assert!(!p.cancelled.load(Ordering::Relaxed));
        p.cancel();
        assert!(p.cancelled.load(Ordering::Relaxed));
    }

    fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut w = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, data) in entries {
            w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
    }

    fn read(p: impl AsRef<Path>) -> String {
        fs::read_to_string(p).unwrap()
    }

    #[test]
    fn apply_replaces_files_and_keeps_old() {
        let dir = tempfile::tempdir().unwrap();
        let install = dir.path().join("app");
        fs::create_dir(&install).unwrap();
        fs::write(install.join("sich.exe"), "old-sich").unwrap();
        fs::write(install.join("untouched.txt"), "keep").unwrap();
        let zip = dir.path().join("u.zip");
        make_zip(&zip, &[("sich.exe", b"new-sich"), ("conpty.dll", b"new-dll")]);

        apply_update_with(&zip, &install, "sich.exe").unwrap();

        assert_eq!(read(install.join("sich.exe")), "new-sich");
        assert_eq!(read(install.join("conpty.dll")), "new-dll");
        assert_eq!(read(install.join("sich.exe.old")), "old-sich");
        assert_eq!(read(install.join("untouched.txt")), "keep");
    }

    #[test]
    fn apply_works_when_old_backup_already_exists() {
        let dir = tempfile::tempdir().unwrap();
        let install = dir.path();
        fs::write(install.join("sich.exe"), "v1").unwrap();
        fs::write(install.join("sich.exe.old"), "v0").unwrap();
        let zip = install.join("u.zip");
        make_zip(&zip, &[("sich.exe", b"v2")]);
        apply_update_with(&zip, install, "sich.exe").unwrap();
        assert_eq!(read(install.join("sich.exe")), "v2");
        assert_eq!(read(install.join("sich.exe.old")), "v1");
    }

    #[test]
    fn apply_uses_numbered_backup_when_old_cannot_be_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let install = dir.path();
        fs::write(install.join("sich.exe"), "v1").unwrap();
        // A non-empty directory named `.old` cannot be removed with remove_file.
        fs::create_dir(install.join("sich.exe.old")).unwrap();
        fs::write(install.join("sich.exe.old").join("x"), "x").unwrap();
        let zip = install.join("u.zip");
        make_zip(&zip, &[("sich.exe", b"v2")]);
        apply_update_with(&zip, install, "sich.exe").unwrap();
        assert_eq!(read(install.join("sich.exe")), "v2");
        assert_eq!(read(install.join("sich.exe.old.1")), "v1");
    }

    #[test]
    fn apply_rolls_back_when_a_later_step_fails() {
        let dir = tempfile::tempdir().unwrap();
        let install = dir.path();
        fs::write(install.join("a.dll"), "a-old").unwrap();
        fs::write(install.join("sich.exe"), "exe-old").unwrap();
        // `z.dll` is a directory in the install dir, so installing it fails last (sorted order).
        fs::create_dir(install.join("z.dll")).unwrap();
        let zip = install.join("u.zip");
        make_zip(&zip, &[("sich.exe", b"exe-new"), ("a.dll", b"a-new"), ("z.dll", b"z-new")]);

        assert!(apply_update_with(&zip, install, "sich.exe").is_err());

        assert_eq!(read(install.join("a.dll")), "a-old");
        assert_eq!(read(install.join("sich.exe")), "exe-old");
        assert!(install.join("z.dll").is_dir());
        assert!(!install.join("a.dll.old").exists());
        assert!(!install.join("sich.exe.old").exists());
    }

    #[test]
    fn apply_rejects_traversal_and_subdirectories() {
        for bad in ["../evil.exe", "sub/x.dll", "..\\evil.exe", "C:evil.exe"] {
            let dir = tempfile::tempdir().unwrap();
            let install = dir.path().join("app");
            fs::create_dir(&install).unwrap();
            let zip = dir.path().join("u.zip");
            make_zip(&zip, &[("sich.exe", b"x"), (bad, b"evil")]);
            assert!(apply_update_with(&zip, &install, "sich.exe").is_err(), "{bad}");
            assert!(!dir.path().join("evil.exe").exists(), "{bad}");
            assert!(!install.join("sich.exe").exists(), "{bad}");
        }
    }

    #[test]
    fn apply_rejects_zip_without_required_file() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("u.zip");
        make_zip(&zip, &[("conpty.dll", b"x")]);
        let err = apply_update_with(&zip, dir.path(), "sich.exe").unwrap_err();
        assert!(format!("{err:#}").contains("sich.exe"));
        assert!(!dir.path().join("conpty.dll").exists());
    }

    #[test]
    fn apply_rejects_non_zip() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("u.zip");
        fs::write(&zip, "not a zip").unwrap();
        assert!(apply_update_with(&zip, dir.path(), "sich.exe").is_err());
    }

    #[test]
    fn old_names_are_recognised() {
        for yes in ["sich.exe.old", "sich.exe.old.1", "OpenConsole.exe.old.23", "conpty.dll.old"] {
            assert!(is_old_name(yes), "{yes}");
        }
        for no in ["sich.exe", "old", "a.old", "a.old.23", "notes.txt.old", "sich.exe.old.x", "sich.exe.old.", "sich.exe.older"] {
            assert!(!is_old_name(no), "{no}");
        }
    }

    #[test]
    fn cleanup_removes_old_files_and_stage_dir() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        for f in ["sich.exe", "sich.exe.old", "conpty.dll.old.2", "keep.txt"] {
            fs::write(d.join(f), "x").unwrap();
        }
        fs::create_dir_all(d.join(STAGE_DIR).join("staged")).unwrap();
        fs::write(d.join(STAGE_DIR).join("staged").join("f"), "x").unwrap();

        cleanup_old(d);

        assert!(d.join("sich.exe").exists());
        assert!(d.join("keep.txt").exists());
        assert!(!d.join("sich.exe.old").exists());
        assert!(!d.join("conpty.dll.old.2").exists());
        assert!(!d.join(STAGE_DIR).exists());
        cleanup_old(&d.join("missing"));
    }

    #[test]
    fn ensure_writable_succeeds_in_temp_dir_and_other_errors_are_not_permission() {
        let dir = tempfile::tempdir().unwrap();
        ensure_writable(dir.path()).unwrap();
        let file = dir.path().join("f");
        fs::write(&file, "x").unwrap();
        let err = ensure_writable(&file).unwrap_err();
        assert!(err.downcast_ref::<NoWriteAccess>().is_none());
    }

    #[test]
    fn current_version_parses() {
        let _ = current_version();
    }

    // ---- platform / macOS ----

    const MAC_ASSETS: [&str; 2] = ["sich-0.2.0-macos-arm64.zip", "sich-0.2.0-macos-arm64.zip.sha256"];

    #[test]
    fn asset_names_per_platform() {
        let v = ver("1.2.3");
        assert_eq!(asset_name(&v, Platform::WindowsX64).unwrap(), "sich-1.2.3-windows-x64.zip");
        assert_eq!(asset_name(&v, Platform::MacArm64).unwrap(), "sich-1.2.3-macos-arm64.zip");
        assert!(asset_name(&v, Platform::Other).is_none());
    }

    #[test]
    fn platform_detection() {
        assert_eq!(Platform::detect("windows", "x86_64"), Platform::WindowsX64);
        assert_eq!(Platform::detect("macos", "aarch64"), Platform::MacArm64);
        assert_eq!(Platform::detect("macos", "x86_64"), Platform::Other);
        assert_eq!(Platform::detect("linux", "x86_64"), Platform::Other);
        assert_eq!(Platform::detect("windows", "aarch64"), Platform::Other);
    }

    #[test]
    fn mac_release_is_parsed_for_mac_only() {
        let json = release_json("v0.2.0", false, false, &MAC_ASSETS);
        let r = parse_release_for(&json, &ver("0.1.0"), Platform::MacArm64).unwrap().unwrap();
        assert_eq!(r.zip_name, "sich-0.2.0-macos-arm64.zip");
        assert_eq!(r.sha_url, "https://x/sich-0.2.0-macos-arm64.zip.sha256");
        assert!(parse_release_for(&json, &ver("0.1.0"), Platform::WindowsX64).unwrap().is_none());
    }

    #[test]
    fn release_without_platform_asset_is_no_update() {
        let win_only = release_json("v0.2.0", false, false, &ASSETS);
        assert!(parse_release_for(&win_only, &ver("0.1.0"), Platform::MacArm64).unwrap().is_none());
        let empty = release_json("v0.2.0", false, false, &[]);
        for p in [Platform::WindowsX64, Platform::MacArm64] {
            assert!(parse_release_for(&empty, &ver("0.1.0"), p).unwrap().is_none());
        }
        assert!(parse_release_for(&win_only, &ver("0.1.0"), Platform::Other).unwrap().is_none());
        // Zip without its checksum stays an error.
        let no_sha = release_json("v0.2.0", false, false, &MAC_ASSETS[..1]);
        assert!(parse_release_for(&no_sha, &ver("0.1.0"), Platform::MacArm64).is_err());
    }

    #[test]
    fn bundle_root_maps_exe_to_app() {
        assert_eq!(
            bundle_root(Path::new("/Applications/Sich.app/Contents/MacOS/sich")),
            Some(PathBuf::from("/Applications/Sich.app"))
        );
        assert!(bundle_root(Path::new("/repo/target/release/sich")).is_none());
        assert!(bundle_root(Path::new("sich")).is_none());
    }

    #[test]
    fn install_dir_depends_on_platform() {
        let mac_exe = Path::new("/Applications/Sich.app/Contents/MacOS/sich");
        assert_eq!(install_dir_for(mac_exe, true), Some(PathBuf::from("/Applications")));
        assert_eq!(install_dir_for(mac_exe, false), Some(PathBuf::from("/Applications/Sich.app/Contents/MacOS")));
        assert!(install_dir_for(Path::new("/repo/target/release/sich"), true).is_none());
        assert_eq!(
            install_dir_for(Path::new("/repo/target/release/sich"), false),
            Some(PathBuf::from("/repo/target/release"))
        );
    }

    #[test]
    fn translocation_is_detected() {
        assert!(is_translocated(Path::new("/private/var/folders/x/AppTranslocation/ABC/d/Sich.app")));
        assert!(is_translocated(Path::new("\\private\\var\\AppTranslocation\\ABC\\d\\Sich.app")));
        assert!(!is_translocated(Path::new("/Applications/Sich.app")));
    }

    #[test]
    fn block_reason_decisions() {
        let exe = Path::new("/Applications/Sich.app/Contents/MacOS/sich");
        assert_eq!(block_reason(exe, true, |_| true), None);
        assert_eq!(block_reason(exe, true, |_| false), Some(BlockReason::MoveToApplications));
        assert_eq!(
            block_reason(Path::new("/repo/target/release/sich"), true, |_| true),
            Some(BlockReason::NotInBundle)
        );
        let moved = Path::new("/private/var/AppTranslocation/ABC/d/Sich.app/Contents/MacOS/sich");
        assert_eq!(block_reason(moved, true, |_| true), Some(BlockReason::MoveToApplications));
        // Windows is never blocked here, whatever the path looks like.
        assert_eq!(block_reason(Path::new("C:/x/sich.exe"), false, |_| false), None);
        assert_eq!(block_reason(moved, false, |_| false), None);
    }

    #[test]
    fn dir_writable_probe() {
        let dir = tempfile::tempdir().unwrap();
        assert!(dir_writable(dir.path()));
        assert!(!dir_writable(&dir.path().join("missing")));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn designated_requirement_parsing() {
        let out = "Executable=/Applications/Sich.app/Contents/MacOS/sich\ndesignated => identifier \"dev.sich.app\" and certificate leaf = H\"abcdef\"\n";
        assert_eq!(
            parse_designated_requirement(out).unwrap(),
            "identifier \"dev.sich.app\" and certificate leaf = H\"abcdef\""
        );
        assert!(parse_designated_requirement("designated => cdhash H\"abc\"\n").is_none());
        assert!(parse_designated_requirement("Executable=/x\n").is_none());
        assert!(parse_designated_requirement("designated =>\n").is_none());
        assert!(parse_designated_requirement("").is_none());
    }

    #[test]
    fn stage_listing_check() {
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        check_stage_listing(&n(&["Sich.app"]), "Sich.app").unwrap();
        assert!(check_stage_listing(&n(&[]), "Sich.app").is_err());
        assert!(check_stage_listing(&n(&["Other.app"]), "Sich.app").is_err());
        assert!(check_stage_listing(&n(&["Sich.app", "__MACOSX"]), "Sich.app").is_err());
    }

    #[test]
    fn relaunch_exe_maps_renamed_bundle() {
        assert_eq!(
            relaunch_exe(Path::new("/Applications/Sich.app.old/Contents/MacOS/sich")),
            PathBuf::from("/Applications/Sich.app/Contents/MacOS/sich")
        );
        let live = Path::new("/Applications/Sich.app/Contents/MacOS/sich");
        assert_eq!(relaunch_exe(live), live);
        let plain = Path::new("/repo/target/release/sich");
        assert_eq!(relaunch_exe(plain), plain);
        assert_eq!(relaunch_exe(Path::new("/a/.app.old/x")), PathBuf::from("/a/.app.old/x"));
    }

    #[test]
    fn mac_leftover_selection() {
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let names = n(&["Sich.app", "Sich.app.old", ".sich-update-0.2.0", "Other.app.old", "notes.txt", ".sich-update"]);
        assert_eq!(mac_leftovers(&names, "Sich.app"), n(&["Sich.app.old", ".sich-update-0.2.0"]));
    }

    #[test]
    fn cleanup_mac_removes_only_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        for sub in ["Sich.app", "Sich.app.old", ".sich-update-0.2.0", "Other.app.old"] {
            fs::create_dir_all(d.join(sub).join("inner")).unwrap();
        }
        cleanup_mac(d, "Sich.app");
        assert!(d.join("Sich.app").exists());
        assert!(d.join("Other.app.old").exists());
        assert!(!d.join("Sich.app.old").exists());
        assert!(!d.join(".sich-update-0.2.0").exists());
        cleanup_mac(&d.join("missing"), "Sich.app");
    }

    use std::cell::RefCell;

    struct FakeTools {
        /// Entries created in the stage dir by `extract` (relative paths; trailing `/` = dir).
        entries: Vec<&'static str>,
        verify_ok: bool,
        requirements: Option<&'static str>,
        requirement_ok: bool,
        calls: RefCell<Vec<String>>,
    }

    impl FakeTools {
        fn new() -> Self {
            FakeTools {
                entries: vec!["Sich.app/Contents/MacOS/sich"],
                verify_ok: true,
                requirements: None,
                requirement_ok: true,
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl MacTools for FakeTools {
        fn extract(&self, _zip: &Path, dest: &Path) -> Result<()> {
            self.calls.borrow_mut().push("extract".into());
            for e in &self.entries {
                let p = dest.join(e);
                if e.ends_with('/') {
                    fs::create_dir_all(p)?;
                } else {
                    fs::create_dir_all(p.parent().unwrap())?;
                    fs::write(p, "new")?;
                }
            }
            Ok(())
        }

        fn verify(&self, _app: &Path) -> Result<()> {
            self.calls.borrow_mut().push("verify".into());
            if self.verify_ok { Ok(()) } else { bail!("bad signature") }
        }

        fn requirements_output(&self, _app: &Path) -> Option<String> {
            self.requirements.map(str::to_string)
        }

        fn verify_requirement(&self, _app: &Path, requirement: &str) -> Result<()> {
            self.calls.borrow_mut().push(format!("req:{requirement}"));
            if self.requirement_ok { Ok(()) } else { bail!("requirement not met") }
        }
    }

    fn fake_install() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("Sich.app");
        fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        fs::write(bundle.join("Contents/MacOS/sich"), "old").unwrap();
        (dir, bundle)
    }

    fn no_stage_left(dir: &Path) -> bool {
        fs::read_dir(dir).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".sich-update-"))
    }

    #[test]
    fn bundle_apply_swaps_and_keeps_old() {
        let (dir, bundle) = fake_install();
        let tools = FakeTools::new();
        apply_bundle(Path::new("u.zip"), &bundle, &ver("0.2.0"), &tools).unwrap();
        assert_eq!(read(bundle.join("Contents/MacOS/sich")), "new");
        assert_eq!(read(dir.path().join("Sich.app.old/Contents/MacOS/sich")), "old");
        assert!(no_stage_left(dir.path()));
        assert_eq!(*tools.calls.borrow(), ["extract", "verify"]);
    }

    #[test]
    fn bundle_apply_replaces_previous_backup() {
        let (dir, bundle) = fake_install();
        fs::create_dir_all(dir.path().join("Sich.app.old/stale")).unwrap();
        apply_bundle(Path::new("u.zip"), &bundle, &ver("0.2.0"), &FakeTools::new()).unwrap();
        assert!(!dir.path().join("Sich.app.old/stale").exists());
        assert_eq!(read(dir.path().join("Sich.app.old/Contents/MacOS/sich")), "old");
    }

    #[test]
    fn bundle_apply_checks_designated_requirement_when_signed() {
        let (_dir, bundle) = fake_install();
        let mut tools = FakeTools::new();
        tools.requirements = Some("Executable=/x\ndesignated => identifier \"a\"\n");
        apply_bundle(Path::new("u.zip"), &bundle, &ver("0.2.0"), &tools).unwrap();
        assert_eq!(*tools.calls.borrow(), ["extract", "verify", "req:identifier \"a\""]);
    }

    #[test]
    fn bundle_apply_skips_requirement_for_adhoc_current_app() {
        let (_dir, bundle) = fake_install();
        let mut tools = FakeTools::new();
        tools.requirements = Some("designated => cdhash H\"abc\"\n");
        apply_bundle(Path::new("u.zip"), &bundle, &ver("0.2.0"), &tools).unwrap();
        assert_eq!(*tools.calls.borrow(), ["extract", "verify"]);
    }

    fn assert_untouched(dir: &Path, bundle: &Path) {
        assert_eq!(read(bundle.join("Contents/MacOS/sich")), "old");
        assert!(!dir.join("Sich.app.old").exists());
        assert!(no_stage_left(dir));
    }

    #[test]
    fn bundle_apply_rejects_requirement_mismatch() {
        let (dir, bundle) = fake_install();
        let mut tools = FakeTools::new();
        tools.requirements = Some("designated => identifier \"a\"\n");
        tools.requirement_ok = false;
        assert!(apply_bundle(Path::new("u.zip"), &bundle, &ver("0.2.0"), &tools).is_err());
        assert_untouched(dir.path(), &bundle);
    }

    #[test]
    fn bundle_apply_rejects_bad_signature() {
        let (dir, bundle) = fake_install();
        let mut tools = FakeTools::new();
        tools.verify_ok = false;
        assert!(apply_bundle(Path::new("u.zip"), &bundle, &ver("0.2.0"), &tools).is_err());
        assert_untouched(dir.path(), &bundle);
    }

    #[test]
    fn bundle_apply_rejects_wrong_zip_layout() {
        for entries in [vec!["Sich.app/x", "extra.txt"], vec!["Other.app/x"], vec![]] {
            let (dir, bundle) = fake_install();
            let mut tools = FakeTools::new();
            tools.entries = entries;
            assert!(apply_bundle(Path::new("u.zip"), &bundle, &ver("0.2.0"), &tools).is_err());
            assert_untouched(dir.path(), &bundle);
        }
    }

    #[test]
    fn swap_rolls_back_when_install_fails() {
        let (dir, bundle) = fake_install();
        // The staged app does not exist, so the second rename fails.
        let err = swap_bundle(&bundle, &dir.path().join("missing.app")).unwrap_err();
        assert!(format!("{err:#}").contains("install new app"));
        assert_eq!(read(bundle.join("Contents/MacOS/sich")), "old");
        assert!(!dir.path().join("Sich.app.old").exists());
    }
}
