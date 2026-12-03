# Releasing Sich

Releases are published to GitHub Releases of `kvxshenyjbetxn/sich`. The normal way is the cloud
release (GitHub Actions builds Windows and macOS). `scripts/release.ps1` is a Windows-only local fallback.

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

## Local fallback (Windows only)

Prerequisites: clean working tree on `master`, `gh auth login` done, Rust toolchain installed.

```powershell
pwsh scripts/release.ps1 -Version 0.1.0 -Notes "What changed"
pwsh scripts/release.ps1 -Bump patch            # computes the next version, auto-generated notes
pwsh scripts/release.ps1 -Version 0.1.0 -DryRun # build + zip + sha256 only, nothing published
```

It publishes the Windows assets only; mac users then see no update for that version. To add macOS
by hand on a Mac: `SICH_RELEASE=1 scripts/bundle-macos.sh --zip`, then
`gh release upload v<ver> target/release/bundle/sich-<ver>-macos-arm64.zip{,.sha256}`.
(A release without the macOS asset just means mac users see no update.)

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
