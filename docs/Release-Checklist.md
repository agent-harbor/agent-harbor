# Release Checklist

This document provides a comprehensive checklist for releasing Agent Harbor. It covers
pre-release verification, release workflow monitoring, and post-release validation.

## First Release Setup (One-Time)

Before the first release can be executed, the following operational tasks must be completed.
This is a one-time setup that enables all subsequent releases.

### GPG Key Generation (Linux Package Signing)

- [ ] Generate a 4096-bit RSA GPG key for package signing:
  ```bash
  gpg --full-generate-key
  # Select: RSA and RSA, 4096 bits, no expiration (or 2y for rotation)
  # Name: Agent Harbor Signing Key
  # Email: security@agent-harbor.com
  ```
- [ ] Export the key ID (fingerprint):
  ```bash
  gpg --list-keys --keyid-format long "Agent Harbor Signing Key"
  # Note the 40-character fingerprint
  ```
- [ ] Export the private key for GitHub Secrets:
  ```bash
  gpg --armor --export-secret-keys "<fingerprint>" | base64 -w0 > gpg-key-base64.txt
  ```
- [ ] Document the public key fingerprint for users to verify

### GitHub Secrets Configuration

Configure the following secrets in GitHub Repository Settings > Secrets and variables > Actions:

**Linux Package Signing:**
| Secret | Value | How to Obtain |
|--------|-------|---------------|
| `GPG_SIGNING_KEY` | Base64-encoded GPG private key | `gpg --armor --export-secret-keys KEY_ID \| base64 -w0` |
| `GPG_KEY_ID` | 40-character GPG fingerprint | `gpg --list-keys --keyid-format long` |
| `GPG_PASSPHRASE` | GPG passphrase (if set) | From key generation |

**Cloudflare R2:**
| Secret | Value | How to Obtain |
|--------|-------|---------------|
| `CLOUDFLARE_ACCOUNT_ID` | 32-character account ID | Cloudflare Dashboard URL |
| `CLOUDFLARE_R2_ACCESS_KEY` | R2 API access key | R2 > Manage R2 API Tokens |
| `CLOUDFLARE_R2_SECRET_KEY` | R2 API secret key | R2 > Manage R2 API Tokens |

### Cloudflare R2 Bucket Setup

- [ ] Log in to [Cloudflare Dashboard](https://dash.cloudflare.com)
- [ ] Navigate to R2 > Create bucket
- [ ] Create bucket: `apt-agent-harbor`
  - [ ] Enable public access in bucket Settings
  - [ ] Add custom domain: `apt.agent-harbor.com`
- [ ] Create bucket: `yum-agent-harbor`
  - [ ] Enable public access in bucket Settings
  - [ ] Add custom domain: `yum.agent-harbor.com`
- [ ] Create R2 API token:
  - [ ] Go to R2 > Manage R2 API Tokens
  - [ ] Create token with Object Read & Write permissions
  - [ ] Apply to both buckets
  - [ ] Save credentials for GitHub Secrets

### DNS Configuration

- [ ] Add CNAME records for repository domains:
  ```
  apt.agent-harbor.com  CNAME  <bucket-public-url>
  yum.agent-harbor.com  CNAME  <bucket-public-url>
  ```

### Install Script Hosting (Cloudflare Pages)

- [ ] Create Cloudflare Pages project: `install-agentharbor-io`
- [ ] Upload `scripts/install.sh` as `index.html`
- [ ] Configure `_headers` for `Content-Type: text/plain`
- [ ] Add custom domain: `install.agentharbor.io`
- [ ] Test: `curl -fsSL https://install.agentharbor.io | sh -s -- --dry-run`

See [Cloudflare-Install-Script-Setup.md](Cloudflare-Install-Script-Setup.md) for detailed instructions.

### First Release Verification

After completing the above setup, test the full release pipeline:

- [ ] Push a test tag (e.g., `v0.1.0-test`) or use workflow_dispatch with dry_run
- [ ] Verify all workflow jobs complete successfully
- [ ] Verify APT repository is accessible: `curl https://apt.agent-harbor.com/gpg-key.asc`
- [ ] Verify YUM repository is accessible: `curl https://yum.agent-harbor.com/repodata/repomd.xml`
- [ ] Test install script: `curl -fsSL https://install.agentharbor.io | sh -s -- --dry-run`
- [ ] Delete test tag if needed: `gh release delete v0.1.0-test --cleanup-tag`

---

## Release Workflow Overview

When a `v*` tag is pushed to the repository, the release workflow
(`.github/workflows/release.yml`) automatically:

1. **Build Linux packages** (.deb, .rpm, AppImage) for x86_64
2. **Build Docker images** for amd64 and arm64
3. **Build macOS DMG** (signed and notarized)
4. **Verify all packages** in containers
5. **Build and upload APT/YUM repositories** to Cloudflare R2
6. **Create multi-arch Docker manifest**
7. **Publish GitHub Release** with all artifacts
8. **Update Homebrew formula** SHA256 hashes

## Pre-Release Checklist

### Code Preparation

- [ ] All feature branches merged to `main`
- [ ] All CI checks pass on `main` branch
- [ ] CHANGELOG.md updated with release notes (if maintained)
- [ ] Version numbers updated in relevant files:
  - [ ] `Cargo.toml` (workspace version)
  - [ ] `package.json` files (if applicable)
  - [ ] `Info.plist` (macOS app version)

### Secrets Verification

Verify all required GitHub Secrets are configured (Settings > Secrets and variables > Actions):

**Nix/Build:**

| Secret              | Description           | Verification           |
| ------------------- | --------------------- | ---------------------- |
| `CACHIX_AUTH_TOKEN` | Nix binary cache auth | Check Cachix dashboard |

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

| Secret                     | Description           | Verification       |
| -------------------------- | --------------------- | ------------------ |
| `CLOUDFLARE_ACCOUNT_ID`    | Cloudflare account ID | 32 hex characters  |
| `CLOUDFLARE_R2_ACCESS_KEY` | R2 API access key     | Check R2 dashboard |
| `CLOUDFLARE_R2_SECRET_KEY` | R2 API secret key     | N/A                |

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

```bash
# Ensure you're on the main branch
git checkout main
git pull origin main

# Create an annotated tag
git tag -a v1.0.0 -m "Release v1.0.0"

# Push the tag to trigger the release workflow
git push origin v1.0.0
```

**Tag naming conventions:**

- `v1.0.0` - Stable release
- `v1.0.0-rc1` - Release candidate (marked as pre-release)
- `v1.0.0-beta1` - Beta release (marked as pre-release)
- `v1.0.0-alpha1` - Alpha release (marked as pre-release)

### 2. Monitor the Release Workflow

1. Go to Actions tab in GitHub
2. Find the "Release" workflow run for your tag
3. Monitor job progress:

```
build-linux ─────────────────┐
                             ├── verify-linux-packages ── build-and-upload-repos ──┐
build-docker-amd64 ──────────┤                                                     │
                             ├── create-docker-manifest ───────────────────────────┼── publish
build-docker-arm64 ──────────┘                                                     │
                                                                                   │
build-macos ───────────────────────────────────────────────────────────────────────┘
```

**Expected job durations:**

| Job                    | Typical Duration |
| ---------------------- | ---------------- |
| build-linux            | 15-25 min        |
| build-docker-amd64     | 10-15 min        |
| build-docker-arm64     | 15-20 min        |
| build-macos            | 20-30 min        |
| verify-linux-packages  | 5-10 min         |
| build-and-upload-repos | 5-10 min         |
| create-docker-manifest | 1-2 min          |
| publish                | 2-5 min          |

### 3. Troubleshooting Failed Jobs

**build-linux failures:**

- Check Nix build logs for dependency issues
- Verify Cachix token is valid
- Check disk space on runner

**build-macos failures:**

- "No signing identity found": Check `PROD_MACOS_CERTIFICATE` secret
- "Notarization failed": Check API credentials, review notarytool log
- "Provisioning profile expired": Renew profiles in Apple Developer portal

**build-and-upload-repos failures:**

- "GPG signing failed": Verify `GPG_SIGNING_KEY` and `GPG_KEY_ID`
- "Upload failed": Check Cloudflare R2 credentials and bucket permissions

**verify-linux-packages failures:**

- Review container logs in job output
- Package may be missing dependencies
- AppImage may need FUSE/namespace permissions

## Post-Release Verification

### GitHub Release

- [ ] Release page created at `https://github.com/<org>/<repo>/releases/tag/v1.0.0`
- [ ] Release notes generated from commits
- [ ] All expected artifacts attached:
  - [ ] `agent-harbor_1.0.0_amd64.deb`
  - [ ] `agent-harbor-1.0.0.x86_64.rpm`
  - [ ] `agent-harbor-1.0.0-x86_64.AppImage`
  - [ ] `AgentHarbor-1.0.0.dmg`
  - [ ] `ah-macos-arm64.tar.gz`
  - [ ] `ah-macos-x86_64.tar.gz` (if universal build)

### Docker Images

```bash
# Verify multi-arch manifest exists
docker manifest inspect ghcr.io/blocksense-network/agent-harbor:1.0.0

# Test pulling on different architectures
docker pull ghcr.io/blocksense-network/agent-harbor:1.0.0
docker run --rm ghcr.io/blocksense-network/agent-harbor:1.0.0 ah --version

# Verify latest tag updated
docker pull ghcr.io/blocksense-network/agent-harbor:latest
```

### APT Repository

```bash
# Test on Ubuntu/Debian
curl -fsSL https://apt.agent-harbor.com/gpg-key.asc | gpg --show-keys

# Verify package metadata
curl -fsSL https://apt.agent-harbor.com/dists/stable/InRelease | head -50

# Full installation test (in container or VM)
docker run --rm -it ubuntu:24.04 bash -c '
  apt-get update
  apt-get install -y curl gpg
  curl -fsSL https://apt.agent-harbor.com/gpg-key.asc | gpg --dearmor -o /etc/apt/keyrings/agent-harbor.gpg
  echo "deb [signed-by=/etc/apt/keyrings/agent-harbor.gpg] https://apt.agent-harbor.com stable main" > /etc/apt/sources.list.d/agent-harbor.list
  apt-get update
  apt-get install -y agent-harbor
  ah --version
'
```

### YUM Repository

```bash
# Test on Fedora/RHEL
curl -fsSL https://yum.agent-harbor.com/gpg-key.asc | gpg --show-keys

# Verify repository metadata
curl -fsSL https://yum.agent-harbor.com/repodata/repomd.xml | head -30

# Full installation test (in container or VM)
docker run --rm -it fedora:40 bash -c '
  curl -fsSL https://yum.agent-harbor.com/agent-harbor.repo -o /etc/yum.repos.d/agent-harbor.repo
  rpm --import https://yum.agent-harbor.com/gpg-key.asc
  dnf install -y agent-harbor
  ah --version
'
```

### Install Script

```bash
# Test dry-run mode
curl -fsSL https://install.agentharbor.io | sh -s -- --dry-run

# Full installation test
docker run --rm -it ubuntu:24.04 bash -c '
  apt-get update && apt-get install -y curl
  curl -fsSL https://install.agentharbor.io | sh
  ah --version
'
```

### Homebrew

```bash
# Verify formula updated (may need to wait for PR merge)
brew update
brew info blocksense-network/tap/agent-harbor

# Test installation
brew install blocksense-network/tap/agent-harbor
ah --version
```

### macOS DMG

- [ ] Download DMG from GitHub Release
- [ ] Verify signature: `codesign --verify --deep --strict AgentHarbor-1.0.0.dmg`
- [ ] Verify notarization: `spctl --assess --type open --context context:primary-signature AgentHarbor-1.0.0.dmg`
- [ ] Mount DMG and drag to Applications
- [ ] Launch AgentHarbor.app from /Applications
- [ ] Verify CLI symlink created at `/usr/local/bin/ah`
- [ ] Run `ah --version` from terminal

## Rollback Procedure

If critical issues are discovered after release:

### 1. Remove GitHub Release (if needed)

```bash
# Delete the release (keeps the tag)
gh release delete v1.0.0

# Or delete both release and tag
gh release delete v1.0.0 --cleanup-tag
git push --delete origin v1.0.0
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

### 3. Docker Image Rollback

Previous image tags remain available. Update the `:latest` tag manually:

```bash
# Re-tag a previous version as latest
docker pull ghcr.io/blocksense-network/agent-harbor:0.9.0
docker tag ghcr.io/blocksense-network/agent-harbor:0.9.0 ghcr.io/blocksense-network/agent-harbor:latest
docker push ghcr.io/blocksense-network/agent-harbor:latest
```

## Dry-Run Mode

For testing the release workflow without publishing:

1. Go to Actions > Release workflow
2. Click "Run workflow"
3. Check "Dry run (build artifacts but do not publish)"
4. Run the workflow

In dry-run mode:

- All packages are built normally
- Docker images are built but not pushed
- Notarization is skipped (saves Apple quota)
- GitHub Release is not created
- Repository upload is skipped

## References

- [Release workflow](.github/workflows/release.yml)
- [Linux Repository Setup](Linux-Repository-Setup.md)
- [Production Code Signing Guide](contributors/how-to-set-up-production-code-signing.md)
- [Packaging Status](../specs/Public/Packaging.status.org) - M11 milestone
