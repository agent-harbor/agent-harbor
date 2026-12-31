# Release Checklist

This document provides a comprehensive checklist for releasing Agent Harbor. It covers
pre-release verification, release workflow monitoring, and post-release validation.

## First Release Setup (One-Time)

Before the first release can be executed, the following operational tasks must be completed.
This is a one-time setup that enables all subsequent releases. See the detailed guides below.

### Setup Guides

| Component                   | Guide                                                                                          |
| --------------------------- | ---------------------------------------------------------------------------------------------- |
| GPG key for package signing | [How to Set Up Linux Package Signing](contributors/how-to-set-up-linux-package-signing.md)     |
| Cloudflare R2 repositories  | [How to Set Up Cloudflare Repositories](contributors/how-to-set-up-cloudflare-repositories.md) |
| Install script hosting      | [How to Set Up Install Script Hosting](contributors/how-to-set-up-install-script-hosting.md)   |
| macOS code signing          | [How to Set Up Production Code Signing](contributors/how-to-set-up-production-code-signing.md) |

### First Release Verification

After completing the above setup, test the full release pipeline:

- [ ] Run `just test-release-contracts` and fix what fails
- [ ] Push a test tag (e.g., `v0.1.0-test`) or use workflow_dispatch with dry_run
- [ ] Verify all workflow jobs complete successfully
- [ ] Verify APT repository is accessible: `curl https://apt.agent-harbor.com/agent-harbor-archive-keyring.asc`
- [ ] Verify YUM repository is accessible: `curl https://yum.agent-harbor.com/repodata/repomd.xml`
- [ ] Test install script: `curl -fsSL https://install.agent-harbor.com | sh -s -- --help` (shows help to verify script is accessible)
- [ ] Delete test tag if needed: `gh release delete v0.1.0-test --cleanup-tag`

---

## Release Workflow Overview

When a `v*` tag is pushed to the repository, the release workflow
(`.github/workflows/release.yml`) automatically:

1. **Build Linux packages** (.deb, .rpm, .apk, Arch, portable tarballs) for x86_64, and the Electron Linux app (AppImage only: the native packages carry the desktop app, see [Migration-Guide-Lightweight-Packages.md](Migration-Guide-Lightweight-Packages.md))
2. **Build macOS DMG** (signed and notarized)
3. **Verify the Linux packages** in containers (`verify-linux-packages` and `verify-electron-linux`); macOS and Windows are checked in their build jobs
4. **Build and upload APT/YUM/Arch/Alpine repositories** to Cloudflare R2, once every job the release requires (the Linux, macOS and Windows x64 builds, the checks of the Linux packages and the AppImage, the install script and the check for internal host names) has succeeded, so a failed one leaves the repositories unchanged
5. **Stage the Homebrew tap release** (macOS CLI tarballs and the cask) in `agent-harbor/homebrew-tap`, once step 4 has succeeded, with `republish_tag` too, so Homebrew never moves ahead of the Linux repositories; the tap's own workflow publishes the release and updates the cask (the CLI-only formula is retired, BPP-M2p)
6. **Publish GitHub Release** with all artifacts, after steps 4 and 5

## Pre-Release Checklist

### Code Preparation

- [ ] The commit to release has landed on a branch that [`release-refs.toml`](../release-refs.toml) lists
- [ ] CHANGELOG.md updated with release notes (if maintained)
- [ ] Version numbers updated in relevant files:
  - [ ] `Cargo.toml` (workspace version)
  - [ ] `package.json` files (if applicable)
  - [ ] `Info.plist` (macOS app version)
- [ ] An all-green [dry run](#dry-run-mode) of that commit, version bump included, has passed

### Secrets Verification

Verify all required GitHub Secrets are configured (Settings > Secrets and variables > Actions):

**Nix/Build:**

| Secret             | Description                         | Verification                   |
| ------------------ | ----------------------------------- | ------------------------------ |
| `ATTIC_PULL_TOKEN` | Nix binary cache (Attic) pull token | `setup-nix` steps authenticate |

**macOS Code Signing:**

| Secret                        | Description                    | Verification                           |
| ----------------------------- | ------------------------------ | -------------------------------------- |
| `PROD_MACOS_CERTIFICATE`      | Base64 Developer ID .p12       | `echo $secret \| base64 -d \| file -`  |
| `PROD_MACOS_CERTIFICATE_PWD`  | .p12 password                  | N/A                                    |
| `PROD_MACOS_SIGNING_IDENTITY` | Full signing identity string   | Match certificate CN                   |
| `APPLE_TEAM_ID`               | Apple Developer Team ID        | 10-character alphanumeric              |
| `NOTARY_API_KEY`              | Base64 App Store Connect .p8   | `echo $secret \| base64 -d \| head -1` |
| `NOTARY_API_KEY_ID`           | API key ID                     | 10-character alphanumeric              |
| `NOTARY_API_ISSUER_ID`        | API issuer UUID                | UUID format                            |
| `PROVISION_PROFILE_APP`       | Base64 host app profile        | Check expiration                       |
| `PROVISION_PROFILE_EXTENSION` | Base64 FSKit extension profile | Check expiration                       |

**Linux Package Signing:**

| Secret            | Description               | Verification                                      |
| ----------------- | ------------------------- | ------------------------------------------------- |
| `GPG_SIGNING_KEY` | Base64 GPG private key    | `echo $secret \| base64 -d \| gpg --list-packets` |
| `GPG_KEY_ID`      | GPG key fingerprint       | 40 hex characters                                 |
| `GPG_PASSPHRASE`  | GPG passphrase (optional) | N/A                                               |

**Cloudflare R2:**

| Secret                  | Description           | Verification       |
| ----------------------- | --------------------- | ------------------ |
| `CLOUDFLARE_ACCOUNT_ID` | Cloudflare account ID | 32 hex characters  |
| `R2_ACCESS_KEY_ID`      | R2 API access key     | Check R2 dashboard |
| `R2_SECRET_ACCESS_KEY`  | R2 API secret key     | N/A                |

### Infrastructure Verification

- [ ] Cloudflare R2 buckets exist:
  - [ ] `apt-agent-harbor` bucket
  - [ ] `yum-agent-harbor` bucket
- [ ] Custom domains configured:
  - [ ] `apt.agent-harbor.com` -> APT bucket
  - [ ] `yum.agent-harbor.com` -> YUM bucket
- [ ] Self-hosted runners available:
  - [ ] `[self-hosted, nixos, x86-64-v3]` (Linux x86_64)
  - [ ] `[self-hosted, nixos, aarch64]` (Linux ARM64)
  - [ ] `[self-hosted, nix-darwin]` (macOS)

## Creating a Release

### 1. Create and Push the Tag

Enable the Release workflow first (Actions > Release workflow): a tag pushed
while it is disabled starts no run, and enabling it later does not start the
missed one. A run with `republish_tag` needs it enabled too. Disable it again
when the run has ended.

A tag runs the `release.yml` of its own commit, not the newest one. Before you
tag, check that the commit contains the order in which jobs may publish:

```bash
git merge-base --is-ancestor cc50c7b3e37a <commit> && echo "may be tagged"
```

If it prints nothing, do not tag that commit.

Do not cancel the run, and do not push the same tag again, while a publishing job
is running: the job stops in the middle of its upload. If it happens, run the
workflow with `republish_tag` for that release right afterwards.

```bash
# Check out the commit that the dry run passed on
git fetch origin
git checkout --detach <commit>
git submodule update --recursive

# Tag only if a branch that release-refs.toml lists contains the commit.
# The tag's name comes from the version in that commit's Cargo.toml.
scripts/check-release-ref-ancestry.sh --require-clean HEAD &&
  just create-version-tag

# Push the tag to trigger the release workflow
git push origin vX.Y.Z
```

**Tag naming conventions:**

- `vX.Y.Z` - Release
- `vX.Y.Z-rc1` - Release candidate (marked as pre-release)
- `vX.Y.Z-beta1` - Beta release (marked as pre-release)
- `vX.Y.Z-alpha1` - Alpha release (marked as pre-release)

### 2. Monitor the Release Workflow

1. Go to Actions tab in GitHub
2. Find the "Release" workflow run for your tag
3. Monitor job progress:

```
build-electron-linux-x64 ─┬── verify-electron-linux ───────────────────┐
                          └── build-linux ── verify-linux-packages ────┤
other Linux builds ────────────────────────────────────────────────────┤
build-macos ───────────────────────────────────────────────────────────┼── build-and-upload-repos ── stage-homebrew-tap-release-assets ── publish
build-windows-x64 ─────────────────────────────────────────────────────┤
generate-install-script ───────────────────────────────────────────────┘
```

`release-fleet-names-gate` stands between the two halves: it scans what every
build produced, so nothing is uploaded until all builds have ended.

`build-linux` starts only when `build-electron-linux-x64` has finished: it puts
the Electron x64 app that job built (the `electron-linux-x64-app` artifact)
into the unified `agent-harbor` packages instead of building it again
(specs/Packaging.md § "WebUI embedding and verification"). A failed
`build-electron-linux-x64` therefore also skips `build-linux` and every Linux
package.

**Expected job durations:**

| Job                    | Typical Duration                          |
| ---------------------- | ----------------------------------------- |
| build-linux            | 15-25 min, after build-electron-linux-x64 |
| build-macos            | 20-30 min                                 |
| verify-linux-packages  | 5-10 min                                  |
| build-and-upload-repos | 5-10 min                                  |
| publish                | 2-5 min                                   |

### 3. Troubleshooting Failed Jobs

**build-linux failures:**

- Check Nix build logs for dependency issues
- Verify the Attic pull token is valid
- Check disk space on runner

**build-macos failures:**

- "No signing identity found": Check `PROD_MACOS_CERTIFICATE` secret
- "Notarization failed": Check API credentials, review notarytool log
- "Provisioning profile expired": Renew profiles in Apple Developer portal

**build-and-upload-repos failures:**

- "GPG signing failed": Verify `GPG_SIGNING_KEY` and `GPG_KEY_ID`
- "GPG_SIGNING_KEY does not hold the key packaging/keys/ names": the release secrets hold another key than the repositories trust; the message names both fingerprints
- "Upload failed": Check Cloudflare R2 credentials and bucket permissions

**verify-linux-packages failures:**

- Nothing is published until this job succeeds. If the cause was the runner, re-run the failed jobs of the same run
- Review container logs in job output
- Package may be missing dependencies

## Post-Release Verification

### GitHub Release

- [ ] Release page created at `https://github.com/<org>/<repo>/releases/tag/vX.Y.Z`
- [ ] Release notes generated from commits
- [ ] All expected artifacts attached:
  - [ ] `agent-harbor_X.Y.Z_amd64.deb`
  - [ ] `agent-harbor-X.Y.Z.x86_64.rpm`
  - [ ] `Agent.Harbor-X.Y.Z.AppImage` (Electron, x64)
  - [ ] No Nix-bundler `agent-harbor` .deb/.rpm and no Nix-bundler AppImage (none is built since BPP-M2n); `agent-harbor-fs-nix_*` is the only `-nix` asset
  - [ ] `AgentHarbor-X.Y.Z.dmg`
  - [ ] `ah-macos-arm64.tar.gz`
  - [ ] `ah-macos-x86_64.tar.gz` (if universal build)

### APT Repository

```bash
# Test on Ubuntu/Debian
curl -fsSL https://apt.agent-harbor.com/agent-harbor-archive-keyring.asc | gpg --show-keys

# Verify package metadata
curl -fsSL https://apt.agent-harbor.com/dists/stable/InRelease | head -50

# Full installation test (in container or VM)
docker run --rm -it ubuntu:24.04 bash -c '
  apt-get update
  apt-get install -y curl
  curl -fsSL https://apt.agent-harbor.com/agent-harbor-archive-keyring.pgp -o /usr/share/keyrings/agent-harbor-archive-keyring.pgp
  echo "deb [signed-by=/usr/share/keyrings/agent-harbor-archive-keyring.pgp] https://apt.agent-harbor.com stable main" > /etc/apt/sources.list.d/agent-harbor.list
  apt-get update
  apt-get install -y agent-harbor-archive-keyring agent-harbor
  ah --version
'
```

### YUM Repository

```bash
# Test on Fedora/RHEL
curl -fsSL https://yum.agent-harbor.com/agent-harbor-archive-keyring.asc | gpg --show-keys

# Verify repository metadata
curl -fsSL https://yum.agent-harbor.com/repodata/repomd.xml | head -30

# Full installation test (in container or VM)
docker run --rm -it fedora:40 bash -c '
  curl -fsSL https://yum.agent-harbor.com/agent-harbor.repo -o /etc/yum.repos.d/agent-harbor.repo
  curl -fsSL https://yum.agent-harbor.com/agent-harbor-archive-keyring.asc -o /etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor
  dnf install -y agent-harbor-archive-keyring agent-harbor
  ah --version
'
```

### Docs Site

- [ ] When the package repositories are published, push the release commit to
      `live-docs`: `deploy-sites.yml` then publishes the docs site. Its
      installation page names the files and the key that this release serves, so
      it goes live with the release, not before.
- [ ] Run the page's APT and DNF steps on a clean host.

### Install Script

```bash
# Show help (verifies script is accessible and working)
curl -fsSL https://install.agent-harbor.com | sh -s -- --help

# Full installation test
docker run --rm -it ubuntu:24.04 bash -c '
  apt-get update && apt-get install -y curl
  curl -fsSL https://install.agent-harbor.com | sh
  ah --version
'
```

### Homebrew

```bash
# Verify the cask updated (may need to wait for the tap's publish workflow).
# The tap has no formula: the CLI-only formula is retired (BPP-M2p).
brew update
brew info --cask agent-harbor/tap/agent-harbor

# Test installation
brew install --cask agent-harbor/tap/agent-harbor
ah --version
```

### macOS DMG

- [ ] Download DMG from GitHub Release
- [ ] Verify signature: `codesign --verify --deep --strict AgentHarbor-X.Y.Z.dmg`
- [ ] Verify notarization: `spctl --assess --type open --context context:primary-signature AgentHarbor-X.Y.Z.dmg`
- [ ] Mount DMG and drag to Applications
- [ ] Launch Agent Harbor.app from /Applications
- [ ] Verify CLI symlink created at `/usr/local/bin/ah`
- [ ] Run `ah --version` from terminal

## Rollback Procedure

If critical issues are discovered after release:

### 1. Remove GitHub Release (if needed)

```bash
# Delete the release (keeps the tag)
gh release delete vX.Y.Z

# Or delete both release and tag
gh release delete vX.Y.Z --cleanup-tag
git push --delete origin vX.Y.Z
```

### 2. Revert Package Repositories

APT and YUM repositories retain previous versions. Users can downgrade:

```bash
# APT: Install specific version
sudo apt install agent-harbor=0.9.0

# YUM: Install specific version
sudo dnf downgrade agent-harbor-0.9.0
```

To remove the broken version from repositories, update the packages in
`dist/packages/` and re-run the repository build/upload process.

The Arch and Alpine repositories, the Homebrew tap and the R2 direct-download
`latest` aliases offer users no older version to choose. Roll them forward:
release the fix under a new version number. Never upload different bytes
under a version that was already published, on any channel: mirrors, caches
and users' checksums keep the first ones.

The end-user Docker image is discontinued (specs/Packaging.md, "Discontinued:
the Docker image"): no release builds or pushes it, so there is no image to
roll back, and its `:latest` tag is not moved again.

## Dry-Run Mode

For testing the release workflow without publishing:

1. Record the full SHA of the commit to test: signed, landed, and the tip of
   the branch you dispatch from.
2. In the dev shell, on that commit, run `just test-release-contracts`. It runs the
   contract tests of the release workflows and builds no release. Fix what fails
   first and start again at step 1: a dry run takes hours, and a branch without CI
   does not run these tests.
3. Enable the Release workflow (Actions > Release workflow).
4. Click "Run workflow", choose the branch from step 1, check "Dry run (build
   artifacts but do not publish)" and run it once.
5. Compare the run's `head_sha` with the recorded SHA
   (`gh run view <run id> --json headSha`). If they differ, cancel the run: it
   is void and proves nothing.
6. When the run has ended, disable the workflow again.

In dry-run mode:

- All packages are built normally
- Notarization is skipped (saves Apple quota)
- GitHub Release is not created
- The APT and YUM repositories are signed with the release key, installed from and deleted; nothing is uploaded (`verify-linux-repo-signing`)
- Signed macOS and Windows files are verified in their job and then deleted; the run keeps their checksums and the results for a day (`macos-signing-record`, `windows-<arch>-signing-record`). Unsigned macOS and Windows dry-run files are kept for three days
- The Windows MSI goes to the staging feed only when `stage_windows_feed` is checked and the MSI is unsigned

## References

- [Release workflow](.github/workflows/release.yml)
- [How to Prepare a Release Milestones File](contributors/how-to-prepare-a-release-milestones-file.md) - the per-release plan and its standard milestones
- [Linux Repository Setup](Linux-Repository-Setup.md)
- [Linux Package Signing Guide](contributors/how-to-set-up-linux-package-signing.md)
- [Cloudflare Repositories Guide](contributors/how-to-set-up-cloudflare-repositories.md)
- [Install Script Hosting Guide](contributors/how-to-set-up-install-script-hosting.md)
- [Production Code Signing Guide](contributors/how-to-set-up-production-code-signing.md)
- [Packaging Status](../specs/Public/Packaging.status.org) - M11 milestone
