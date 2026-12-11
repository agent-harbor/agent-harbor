# Install Script Testing Guide

This document describes how to test the install script (`install/`, bundled by `scripts/bundle-install-script.sh`) end-to-end using
temporary test repositories. This approach allows verifying that the install
script works correctly with package repositories before deploying to production.

## Overview

The install script testing infrastructure consists of:

1. **`install/`**, bundled by **`scripts/bundle-install-script.sh`** - the installation script users run via `curl | sh`; the e2e test bundles it itself
2. **`scripts/build-test-repos.sh`** - Builds test repositories from packages, signed with throwaway keys
3. **`scripts/serve-test-repos.sh`** - Serves test repositories via HTTP
4. **`scripts/verify-install-script-e2e.sh`** - Pipes the bundled script into `sh` in containers and verifies the install

## Quick Start

### Prerequisites

- Built packages in `dist/` directory (`.deb`, `.rpm`, `.apk`, `.pkg.tar.zst`)
- Docker installed and running
- Python 3 (for the HTTP server)

### Build Packages First

```bash
# Build all package formats
just bundle-deb
just bundle-rpm
just bundle-apk
just bundle-archlinux
```

### Run E2E Test on a Single Distro

```bash
# All-in-one test (builds repos, starts server, tests, stops server)
just test-install-script-e2e ubuntu:24.04
```

### Run E2E Tests Manually

```bash
# 1. Build the test repositories, signed with throwaway keys
just build-test-repos

# 2. Start the HTTP server in background
just serve-test-repos-background

# 3. Test the install script on specific distros
just verify-install-script-e2e ubuntu:24.04
just verify-install-script-e2e fedora:41
just verify-install-script-e2e archlinux:latest
just verify-install-script-e2e alpine:latest

# 4. Or test all supported distros at once
just verify-install-script-e2e-all

# 5. Stop the server when done
just stop-test-repos-server
```

## Environment Variables for Testing

The install script supports several environment variables that allow
overriding the default repository URLs. This is used by the E2E tests to
point to the local test repositories:

| Variable              | Description                                          | Default                         |
| --------------------- | ---------------------------------------------------- | ------------------------------- |
| `APT_REPO_URL`        | APT repository URL                                   | `https://apt.agent-harbor.com`  |
| `YUM_REPO_URL`        | YUM/DNF repository URL                               | `https://yum.agent-harbor.com`  |
| `APK_REPO_URL`        | Alpine APK repository URL                            | `https://apk.agent-harbor.com`  |
| `ARCH_REPO_URL`       | Arch Linux repository URL                            | `https://arch.agent-harbor.com` |
| `AH_INSTALL_KEYS_DIR` | The keys a run from the source tree pins (no bundle) | `packaging/keys`                |

No variable skips a signature check. The test repositories are signed with
throwaway keys (`build-test-repos.sh` writes their public halves to
`dist/test-repos/keys/`), and the installer under test pins them: a bundle
built with `scripts/bundle-install-script.sh --keys-dir dist/test-repos/keys`,
or a source-tree run with `AH_INSTALL_KEYS_DIR=dist/test-repos/keys`.

### Example: Testing with Local Repositories

```bash
# Start the test server
./scripts/serve-test-repos.sh -d dist/test-repos -p 8080 --background

# Run the installer with overridden URLs, pinned to the test repositories' keys
APT_REPO_URL=http://localhost:8080/apt \
AH_INSTALL_KEYS_DIR=dist/test-repos/keys \
bash install/install.sh --yes
```

## Repository Structure

After running `build-test-repos`, the output directory has this structure:

```
dist/test-repos/
  keys/             # the throwaway keys' public halves (<FINGERPRINT>.asc, apk/<keyname>.rsa.pub)
  apt/              # APT repository (signed)
    dists/
      stable/
        main/
        InRelease
        Release
    pool/
      main/
  yum/              # YUM repository (signed)
    packages/
    repodata/
    agent-harbor.repo
  apk/              # Alpine APK repository (signed)
    v3.19/
      main/
        x86_64/
          APKINDEX.tar.gz
  arch/             # Arch Linux repository (signed)
    x86_64/
      agent-harbor.db.tar.gz
```

## Supported Distros

The E2E tests support the following distributions:

### Debian/Ubuntu (APT)

- `ubuntu:24.04`
- `ubuntu:22.04`
- `debian:12`

### RHEL/Fedora (YUM/DNF)

- `fedora:40`
- `fedora:41`
- `rockylinux:9`
- `almalinux:9`

### Arch Linux

- `archlinux:latest`

### Alpine Linux

- `alpine:latest`

## CI Integration

The CI workflow (`.github/workflows/ci.yml`) includes a `verify-install-script`
job that:

1. Downloads built packages from the `build-linux-packages` job
2. Builds test repositories signed with throwaway keys
3. Starts an HTTP server to serve the repos
4. Pipes the bundled install script into `sh` on each listed distro
5. Reports success/failure

It runs only when `build-linux-packages` completes.

## Troubleshooting

### Server Won't Start

Check if the port is already in use:

```bash
lsof -i :8080
```

### Container Can't Reach Host

On Linux, Docker containers use `host.docker.internal` to reach the host.
If this doesn't work, try:

```bash
# Use the host network mode instead
docker run --network host ...

# Or get the Docker bridge IP
docker network inspect bridge | grep Gateway
```

### Packages Not Found

Make sure packages exist in the input directory:

```bash
ls -la dist/*.deb dist/*.rpm dist/*.apk dist/*.pkg.tar.zst
```

### Signature Verification Failures

The test repositories are signed with the throwaway keys of the
`build-test-repos.sh` run that built them. The installer must pin those keys:
bundle it with `--keys-dir dist/test-repos/keys`, or run it from the source
tree with `AH_INSTALL_KEYS_DIR=dist/test-repos/keys`. Rebuilding the
repositories generates new keys, so bundle the script again after each rebuild.

## Scripts Reference

### build-test-repos.sh

```bash
./scripts/build-test-repos.sh [OPTIONS]

Options:
  -i, --input-dir DIR     Directory containing packages (default: dist/)
  -o, --output-dir DIR    Output directory (default: dist/test-repos)
  -h, --help              Show help
```

### serve-test-repos.sh

```bash
./scripts/serve-test-repos.sh [OPTIONS]

Options:
  -d, --directory DIR     Directory to serve (default: dist/test-repos)
  -p, --port PORT         Port to listen on (default: 8080)
  -b, --background        Run in background mode
  --pid-file FILE         PID file location
  --stop                  Stop background server
  --status                Check server status
  -h, --help              Show help
```

### verify-install-script-e2e.sh

```bash
./scripts/verify-install-script-e2e.sh [OPTIONS] <distro>

Options:
  --repo-url URL          Base URL for test repos (default: http://host.docker.internal:8080)
  --install-script PATH   A bundled install script (default: bundle install/)
  --skip-webui            Skip webui smoke test
  --test-all              Test all supported distros
  -h, --help              Show help
```

## Just Targets Reference

| Target                             | Description                            |
| ---------------------------------- | -------------------------------------- |
| `build-test-repos`                 | Build signed test repositories         |
| `serve-test-repos`                 | Start HTTP server (foreground)         |
| `serve-test-repos-background`      | Start HTTP server (background)         |
| `stop-test-repos-server`           | Stop background server                 |
| `test-repos-server-status`         | Check server status                    |
| `verify-install-script-e2e DISTRO` | Test the install script on a distro    |
| `verify-install-script-e2e-all`    | Test the install script on all distros |
| `test-install-script-e2e DISTRO`   | All-in-one E2E test                    |
