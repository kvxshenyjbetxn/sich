# Releasing Sich

Releases are published to GitHub Releases of `kvxshenyjbetxn/sich`. The normal way is the cloud
release (GitHub Actions builds Windows and macOS). `scripts/release.ps1` (Windows) and `scripts/release-macos.sh` (Mac) are the local alternative.

## Cloud release (one command)

Prerequisites: `gh auth login`, everything you want released is pushed to `origin/master`
(the workflow builds `origin/master`, not your local checkout).

```powershell
pwsh scripts/release-cloud.ps1 -DryRun                      # builds both platforms, uploads artifacts, publishes nothing
pwsh scripts/release-cloud.ps1 -Bump patch -Notes "What changed"
pwsh scripts/release-cloud.ps1 -Version 0.2.0
```

```bash
scripts/release-cloud.sh --dry-run
scripts/release-cloud.sh --bump minor --notes "What changed"
```

Do a dry run first. In a dry run the build jobs run fully and upload artifacts (download them with
`gh run download <run-id>` to test the macOS zip); nothing is committed, tagged or published.

Workflow `.github/workflows/release.yml` (`workflow_dispatch`, inputs `bump`, `version`, `notes`,
`dry_run`; toolchain pinned in `RUST_TOOLCHAIN`):

- `prepare`: reads the current version, computes the new one (same rules as `release.ps1`: greater
  than current, tag `v<ver>` free on origin) and records the `master` commit SHA.
- `windows`: applies the version (`scripts/set-version.ps1`), `cargo check`, `cargo test`,
  `cargo build --release` with `SICH_RELEASE=1`, `scripts/package-windows.ps1`.
- `macos` (macos-latest, arm64): applies the version, `cargo test`, imports the signing certificate,
  `scripts/bundle-macos.sh --zip` with `SICH_RELEASE=1`.
- `publish` (skipped on dry run): fails if `master` moved since `prepare`; commits `release v<ver>`
  (`Cargo.toml` + `Cargo.lock`) as `github-actions[bot]`, tags, pushes master and the tag, creates the
  release with the four assets. If branch protection blocks the bot push to `master`, allow it
  for `github-actions[bot]` or use the local fallback.

## One-time macOS signing setup

Ad-hoc signing gives every build a new identity, so macOS asks for permissions again after each
update. A stable self-signed identity avoids that. On your Mac:

```bash
scripts/macos-signing-cert.sh --set-secrets --import-local
```

It creates the "Sich Self-Signed" certificate (code signing, 10 years), writes the `.p12` and its
password into `~/.sich-signing/` (chmod 700; `--dir` changes it), sets the repository secrets
`MACOS_CERT_P12` (base64), `MACOS_CERT_PASSWORD`, `MACOS_SIGN_IDENTITY` via `gh`, and imports the
identity into the login keychain so local `SICH_SIGN_IDENTITY="Sich Self-Signed" scripts/bundle-macos.sh`
builds use the same one. Without `--set-secrets` it prints what to set by hand. **Back up
`~/.sich-signing/`**: if it is lost, a new identity means macOS asks for permissions again.

In CI the workflow creates a temporary keychain, imports the p12, tries to mark the certificate as
trusted for code signing (best effort) and signs using the certificate hash (codesign accepts an
untrusted self-signed identity that way). The keychain is deleted at the end. A real release fails
without the secrets; a dry run falls back to ad-hoc signing with a warning. There is no hardened
runtime and no notarization, so Gatekeeper still warns on downloaded copies.

## Local release on two machines (any order)

Use this instead of the cloud workflow when you build on your own Windows PC and Mac. The two scripts
can run one after another in either order for the same version: the first creates the release, the
second only attaches its platform's assets (`gh release upload`).

- Windows: `scripts/release.ps1` (assets `sich-<ver>-windows-x64.zip` + `.sha256`).
- Mac (arm64, "Sich Self-Signed" identity in the keychain, see the signing setup above):
  `scripts/release-macos.sh` (assets `sich-<ver>-macos-arm64.zip` + `.sha256`). Official mac assets
  are never ad-hoc signed; set `SICH_SIGN_IDENTITY` to use another identity name.
  `SICH_TOOLCHAIN` is honored for cargo check/test/build.

Mode is decided from the arguments and whether tag `v<ver>` exists on origin:

| Arguments | Tag on origin | Mode |
|---|---|---|
| `-Version X` / `--version X` | no | create: bump, check, test, build, package, commit `release vX`, tag, push, `gh release create` |
| `-Version X` / `--version X` | yes | attach: build and package, `gh release upload` only (no bump, commit or tag) |
| `-Bump` / `--bump` | no | create (new version computed from the current one) |
| `-Bump` / `--bump` | yes | error |
| none | yes | attach to the current `Cargo.toml` version |
| none | no | error |

`-Bump` always creates a NEW version. If the current version still lacks this platform's assets,
run without `-Bump` (the script warns about it).

```powershell
# Windows first, then Mac
pwsh scripts/release.ps1 -Version 0.2.0 -Notes "What changed"   # creates v0.2.0 with Windows assets
```
```bash
git pull
scripts/release-macos.sh --version 0.2.0                         # attaches the macOS assets

# Mac first, then Windows
scripts/release-macos.sh --bump patch --notes "What changed"     # creates the release with macOS assets
git pull                                                         # on Windows
pwsh scripts/release.ps1                                         # attaches the Windows assets
```

Attach rules (the second machine):

- Clean working tree. Run `git pull` first (or `git checkout v<ver>`): the script fetches tags and
  requires `HEAD` to be the commit of `v<ver>` and `Cargo.toml` to say `<ver>`. Otherwise it stops
  with "v<ver> was released from <commit>; run `git pull` and retry".
- The GitHub release `v<ver>` must exist. If the tag exists but the release does not (the first
  machine died between push and `gh release create`), the script stops; rerun the create there or
  create the release by hand. It never creates the release in attach mode.
- If this platform's asset is already attached the script stops, unless `-Force` / `--force` (uploads
  with `--clobber`).
- If the create run loses a race (tag already pushed by the other machine) it drops its local tag and
  release commit and says so; then `git reset --hard origin/master` and rerun to attach.

`-DryRun` / `--dry-run` works in both modes: all checks, tests, build and packaging run, the mode and
the GitHub calls it would make are printed, nothing is committed, tagged, pushed or uploaded
(`Cargo.toml`/`Cargo.lock` are restored in create mode). At the end the script prints mode, version,
asset path, sha256, release URL and which platforms the release has or still lacks.

The cloud workflow above remains the one-command option that builds both platforms at once.

Pure logic is in `scripts/release-lib.ps1` / `scripts/release-lib.sh`; tests:
`pwsh scripts/release.tests.ps1` and `bash scripts/release-lib.tests.sh`.

## Create mode details (Windows)

Prerequisites: clean working tree on `master`, `gh auth login` done, Rust toolchain installed.

```powershell
pwsh scripts/release.ps1 -Version 0.1.0 -Notes "What changed"
pwsh scripts/release.ps1 -Bump patch            # computes the next version, auto-generated notes
pwsh scripts/release.ps1 -Version 0.1.0 -DryRun # build + zip + sha256 only, nothing published
```

(A release without the macOS asset just means mac users see no update; add it with `scripts/release-macos.sh`.)

The script checks preconditions (clean tree, `master`, `gh` auth, tag `v<ver>` free locally and on
origin, version greater than current), bumps `[workspace.package] version` in `Cargo.toml`, updates
`Cargo.lock`, runs `cargo check` and `cargo test`, builds with `SICH_RELEASE=1`, packs `dist/` via
`scripts/package-windows.ps1`, then commits `release v<ver>`, tags, pushes and creates the GitHub
release. With `-DryRun`, `Cargo.toml` and `Cargo.lock` are restored afterwards.

Helper functions live in `scripts/release-lib.ps1`; test them (and `package-windows.ps1`) with
`pwsh scripts/release.tests.ps1`.

## Asset format (the in-app updater depends on it)

- Git tag: `v<semver>` (e.g. `v0.1.0`).
- Asset `sich-<ver>-windows-x64.zip` with exactly these files at the zip root (no folder):
  `sich.exe`, `sich-cli.exe`, `conpty.dll`, `OpenConsole.exe`.
- Asset `sich-<ver>-macos-arm64.zip` (Intel builds would be `-macos-x64`) with `Sich.app/` at the
  zip root (made with `ditto -c -k --keepParent`).
- Each zip has `<zip>.sha256` in `sha256sum` format:
  `<lowercase hex>  <zip file name>` followed by a single LF.

## Updater gating

Only builds made with `SICH_RELEASE=1` (the app reads `option_env!("SICH_RELEASE")`) check for
updates. Normal dev builds never do. Never set `SICH_RELEASE` outside the release script or the
release workflow.

## macOS bundle (local)

```bash
SICH_TOOLCHAIN=+1.100.0 scripts/bundle-macos.sh [--zip]
```

Builds release and assembles `target/release/bundle/Sich.app` (icon via `icongen --iconset` +
`iconutil`, bundle id from `SICH_BUNDLE_ID`, default `dev.sich.app`), signs it
(`SICH_SIGN_IDENTITY`, default `-` = ad-hoc; optional `SICH_KEYCHAIN`) and runs
`codesign --verify --deep --strict`. `--zip` also writes `sich-<version>-macos-<arm64|x64>.zip`
(host arch) and its `.sha256`. `SICH_RELEASE` is passed through to cargo untouched (CI sets it to 1;
leave it unset for local dev bundles). The script neither installs nor launches the app.
