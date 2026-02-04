# Agent Harbor Nix Installation Testing

This directory contains tools for testing the Nix-based installation of Agent Harbor CLI across multiple Linux distributions.

## Overview

We provide multiple approaches for installing and testing Agent Harbor:

1. **Generic Install Script** - Bash script that auto-detects distro and installs
2. **Docker Test Framework** - Automated testing across multiple distros
3. **Cachix-style Install** - One-liner `nix-env` installation
4. **Minimal Test Script** - Quick single-distro validation

## Quick Start

### One-liner install (Cachix-style)

```bash
# Install using nix-env (similar to Cachix)
nix-env -iA ah -f https://raw.githubusercontent.com/blocksense-network/agent-harbor/main/tests/nix-install-test/install.nix

# With binary cache (faster)
NIX_CONFIG="extra-substituters = https://agent-harbor.cachix.org extra-trusted-public-keys = cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY= agent-harbor.cachix.org-1:2x123W9OUoHUzXoSvPv2CRXPo7rjLKAOd6/MkaHFNRA=" \
  nix-env -iA ah -f https://.../install.nix
```

### Generic installer script

```bash
# Download and run the installer
curl -fsSL https://raw.githubusercontent.com/blocksense-network/agent-harbor/main/install/install-agent-harbor.sh | bash

# With GitHub token for private repos
curl -fsSL ... | GITHUB_TOKEN=$(gh auth token) bash
```

## Testing Across Distributions

The `docker-test.sh` script supports two modes: **batch mode** (sequential execution) and **watch mode** (parallel with live monitoring).

### Docker Test Script

```bash
# Run all default tests (batch mode - sequential, waits for all to complete)
cd tests/nix-install-test
chmod +x docker-test.sh
GITHUB_TOKEN=$(gh auth token) ./docker-test.sh all

# Watch mode - parallel containers with live status updates
./docker-test.sh --watch ubuntu:24.04 debian:12

# Test specific distros (batch mode)
./docker-test.sh ubuntu:24.04 debian:12 fedora:41

# Force fresh test (clean ALL cached images - DANGER: loses Gentoo cache!)
./docker-test.sh --clean-all --watch fedora:41
```

#### Watch Mode Features

Watch mode provides real-time monitoring with status indicators:

```
╔═══════════════════════════════════════════════════════╗
║      Agent Harbor Installation Test Monitor           ║
╚═══════════════════════════════════════════════════════╝

  ubuntu:24.04        🟡 installing nix...
  debian:12           🟢 PASSED
  fedora:41           🔴 FAILED  (log: /tmp/tmp.abc123/test.log)
```

Status indicators:

- 🟡 Yellow = In progress
- 🟢 Green = Passed
- 🔴 Red = Failed (with log path shown)

Watch mode uses:

- **Background containers** for parallel execution
- **Staggered starts** (0.5s delay) to prevent Docker concurrency errors
- **ANSI escape codes** for in-place status updates
- **Health check validation** via `ah health --json`
- **Log paths displayed** for failed tests

#### Package Caching

Use `--cache-packages` to build cached base images with native dependencies pre-installed. When combined with `--watch`, cache building happens in parallel with live status updates, showing "preparing native package cache" status for each distro until the cache is ready.

```bash
# Watch mode with parallel cache building - TUI shows cache progress
./docker-test.sh --watch --cache-packages all

# Cache in batch mode (sequential, blocks until all caches built)
./docker-test.sh --cache-packages all

# Subsequent runs use cached images (much faster)
./docker-test.sh --watch all

# Force rebuild cache (DANGER: loses Gentoo cache!)
./docker-test.sh --clean-all --watch --cache-packages all
```

**Note:** Gentoo (`gentoo/stage3:latest`) compiles packages from source, which takes 15-30 minutes. Using `--watch --cache-packages` starts testing distros with ready caches immediately while Gentoo is still building - no waiting for the slowest distro.

#### Supported Distributions

| Distro        | Versions            | Package Manager |
| ------------- | ------------------- | --------------- |
| Ubuntu        | 22.04, 24.04, 25.10 | apt             |
| Debian        | 11, 12              | apt             |
| Fedora        | 40, 41              | dnf             |
| AlmaLinux     | 9                   | dnf             |
| Rocky Linux   | 9                   | dnf             |
| CentOS Stream | 9                   | dnf             |
| Arch Linux    | latest              | pacman          |
| Alpine        | 3.20                | apk             |
| openSUSE      | 15.6                | zypper          |
| Gentoo        | stage3              | emerge          |

### Single-Distro Quick Test

Quick test on a single distribution (batch mode):

```bash
# Test on Ubuntu 24.04
./docker-test.sh ubuntu:24.04

# Test on Fedora with GitHub token
GITHUB_TOKEN=$(gh auth token) ./docker-test.sh fedora:41
```

### Viewing Logs

When a test fails in watch mode, the log path is displayed next to the status:

```
  alpine:3.20           🔴 FAILED  (log: /tmp/tmp.abc123/test.log)
```

With `--watch --cache-packages`, log paths are printed at startup for all distros:

```
[INFO] Log files for live monitoring:
  ubuntu:24.04: /tmp/tmp.abc123/test.log
  debian:12: /tmp/tmp.def456/test.log
  gentoo/stage3:latest: /tmp/tmp.ghi789/test.log
  ...
```

Each log file contains **both** the cache building phase and the test execution phase:

```
=== [CACHE BUILD PHASE] 2026-02-04T10:00:00+00:00 ===
[cache] Installing native dependencies...
[cache] -> Using apt-get (Debian/Ubuntu)
...
=== [TEST EXECUTION PHASE] 2026-02-04T10:00:45+00:00 ===
=== Starting Nix + Agent Harbor Installation Test ===
[1/3] Installing Nix package manager...
...
```

View the logs:

```bash
# Tail a specific distro's log in real-time (works from cache build through test)
tail -f /tmp/tmp.abc123/test.log

# Tail all distro logs in separate terminals
for log in /tmp/tmp.*/test.log; do echo "=== $log ==="; tail -f "$log"; done

# View full log
cat /tmp/tmp.abc123/test.log | less
```

**Tip:** Use `--keep-logs` to preserve log directories after the script exits:

```bash
./docker-test.sh --keep-logs --watch alpine:3.20
```

## Manual Docker Testing

For interactive testing, you can use the original pattern:

```bash
# Generic pattern for any distro
docker run --rm -it --env "GITHUB_TOKEN=$(gh auth token)" ubuntu:25.10 bash

# Inside the container:

# 1. Configure Nix with GitHub token
mkdir -p ~/.config/nix
echo "access-tokens = github.com=$GITHUB_TOKEN" >> ~/.config/nix/nix.conf

# 2. Install native deps (distro-specific):
# Ubuntu/Debian:
apt update && apt install -y curl git xz-utils ca-certificates
# Fedora/RHEL:
dnf install -y curl git xz ca-certificates
# Arch:
pacman -Sy --noconfirm curl git xz ca-certificates-utils
# Alpine:
apk add --no-cache curl git xz ca-certificates

# 3. Install Nix
curl -sSfL https://artifacts.nixos.org/nix-installer | sh -s -- install linux --no-confirm --init none
. /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh

# 4. Install Agent Harbor
nix-store -r /nix/store/zvg8if66s3w9kybf7zds0iyvspccffws-agent-harbor-cli-0.1.0 \
   --option extra-substituters https://agent-harbor.cachix.org \
   --option trusted-public-keys 'cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY= agent-harbor.cachix.org-1:2x123W9OUoHUzXoSvPv2CRXPo7rjLKAOd6/MkaHFNRA=' \
   --option narinfo-cache-negative-ttl 0

nix profile add /nix/store/zvg8if66s3w9kybf7zds0iyvspccffws-agent-harbor-cli-0.1.0

# 5. Verify
ah --version
```

## How It Works

### Cachix-style Installation

The `install.nix` expression mimics how [Cachix](https://cachix.org) does their installation:

1. **Fake Derivations**: We create "fake" Nix derivations that point to pre-built store paths (passed as parameters)
2. **`nix-env -iA`**: Users can install with a familiar command
3. **Smart Fallback**: If no pre-built binary exists:
   - When run from inside the repo: uses the local flake (`../../`)
   - When run remotely: uses `github:blocksense-network/agent-harbor`

The key technique is `mkFakeDerivation` which creates derivation-shaped objects with pre-set `outPath` pointing to cached store paths. Store paths are now parameterized at the top of the file for easy updating.

### Generic Installer Script

The `install-agent-harbor.sh` script:

1. **Auto-detects** the OS and architecture
2. **Installs native dependencies** using the appropriate package manager
3. **Installs Nix** using the official installer
4. **Configures Cachix** as a binary substituter
5. **Installs Agent Harbor** from cache or builds from source

### Docker Test Framework

The `docker-test.sh`:

1. **Maps distros** to Docker images and package manager commands
2. **Generates test scripts** that run inside containers
3. **Validates** the full installation flow
4. **Reports** pass/fail for each tested distribution

## Updating for New Releases

By default, `install.nix` uses `null` for all store paths, meaning it will **always use the flake** (local or remote) rather than pre-built store paths. This is the safest default for open-source distribution.

### When to Use Store Paths

Store paths are only needed when you want to:

1. **Optimize installation speed** - Skip building from source
2. **Provide binary cache installation** - Use `nix-env -iA` with cached paths
3. **Support systems without flakes** - Older Nix installations

### Setting Store Paths (Optional Optimization)

#### Option 1: Automated Update (Recommended)

Use the Just command to set the path for your current system:

```bash
# Build .#ah and update install.nix with the store path
just test-nix-install-update
```

This will:

1. Build `.#ah` and extract the store path
2. Detect your system architecture
3. Update the corresponding parameter in `install.nix` (or set to `null` if not available)
4. Show a git diff of the changes

To reset all paths to `null` (e.g., before a release):

```bash
just test-nix-install-reset
```

#### Option 2: Manual Update

```bash
# Build and get store path
nix build .#ah --print-out-paths
# Output: /nix/store/NEW-HASH-agent-harbor-cli-0.2.0

# Push to Cachix
cachix push agent-harbor ./result

# Update install.nix with the new path
sed -i 's|x86_64_linux_path ? null|x86_64_linux_path ? "/nix/store/NEW-HASH-..."|' install.nix
```

#### Option 3: Override at Install Time

Users can override the store path when installing:

```bash
# With store path (fast - uses binary cache)
nix-env -iA ah -f install.nix --argstr x86_64_linux_path "/nix/store/custom-path"

# Without store path (slower - builds from flake)
nix-env -iA ah -f install.nix  # Uses flake automatically
```

### Files to Update for Releases

When releasing, you may optionally update:

| File                      | What to Update                                      |
| ------------------------- | --------------------------------------------------- |
| `install.nix`             | Store path parameters (optional, defaults to flake) |
| `install-agent-harbor.sh` | `STORE_PATHS` array                                 |

### Testing After Update

```bash
# Test with flake (default behavior)
nix-env -iA ah -f tests/nix-install-test/install.nix --dry-run

# Test with specific store path
nix-env -iA ah -f tests/nix-install-test/install.nix --argstr x86_64_linux_path "/nix/store/..."

# Test on all distros
just test-nix-install-all
```

## CI/CD Integration

The framework provides special modes for CI/CD environments that are non-interactive and output plain text with proper exit codes.

### GitHub Actions Matrix Strategy

The recommended approach for CI is to use the matrix generation feature:

```yaml
name: Test Nix Installation

on: [push, pull_request]

jobs:
  # Generate the test matrix
  matrix:
    runs-on: ubuntu-latest
    outputs:
      matrix: ${{ steps.generate.outputs.matrix }}
    steps:
      - uses: actions/checkout@v4
      - name: Generate test matrix
        id: generate
        run: |
          MATRIX=$(./tests/nix-install-test/docker-test.sh --ci-matrix all)
          echo "matrix=$MATRIX" >> $GITHUB_OUTPUT

  # Test each distro in parallel
  test:
    needs: matrix
    runs-on: ubuntu-latest
    strategy:
      fail-fast: false
      matrix: ${{ fromJson(needs.matrix.outputs.matrix) }}
    steps:
      - uses: actions/checkout@v4
      - name: Test Nix installation
        env:
          GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}
        run: |
          ./tests/nix-install-test/docker-test.sh --ci ${{ matrix.distro }}
```

### CI Mode Features

The `--ci` flag provides:

- **Non-interactive output** - No ANSI escape codes, plain text only
- **GitHub Actions annotations** - Uses `::group::`, `::notice::`, `::error::` for log grouping
- **Single distro focus** - Runs one distro at a time (for matrix jobs)
- **Proper exit codes** - Returns 0 on success, 1 on failure
- **Full log output** - Streams all logs to stdout for CI capture

### CI Matrix Generation

Generate a JSON matrix for GitHub Actions:

```bash
# Generate matrix for all default distros
./docker-test.sh --ci-matrix all
# Output: {"include":[{"distro":"ubuntu:24.04","safe_name":"ubuntu-24.04"},...]}

# Generate matrix for specific distros
./docker-test.sh --ci-matrix ubuntu:24.04 fedora:41 debian:12
```

The `safe_name` field is useful for artifact naming (replaces `:` and `/` with `-`).

### Using Just Commands

Convenient Just targets for CI:

```bash
# Output matrix JSON
just test-nix-install-matrix

# Run single distro test (for matrix jobs)
just test-nix-install-ci ubuntu:24.04

# Run with cache (requires Docker layer caching setup)
just test-nix-install-ci-with-cache ubuntu:24.04
```

### Docker Layer Caching in CI

To cache the native package installations (avoiding Gentoo 30-minute compiles on every run):

```yaml
- name: Cache Docker layers
  uses: actions/cache@v4
  with:
    path: /tmp/.docker-cache
    key: docker-cache-${{ matrix.safe_name }}-${{ github.sha }}
    restore-keys: |
      docker-cache-${{ matrix.safe_name }}-

- name: Load cached images
  run: |
    if [ -f /tmp/.docker-cache/${{ matrix.safe_name }}.tar ]; then
      docker load < /tmp/.docker-cache/${{ matrix.safe_name }}.tar
    fi

- name: Test with cache
  run: |
    ./docker-test.sh --ci --cache-packages ${{ matrix.distro }}

- name: Save cached images
  run: |
    mkdir -p /tmp/.docker-cache
    CACHED_IMG=$(docker images -q ah-test-base-${{ matrix.safe_name }} 2>/dev/null)
    if [ -n "$CACHED_IMG" ]; then
      docker save ah-test-base-${{ matrix.safe_name }} > /tmp/.docker-cache/${{ matrix.safe_name }}.tar
    fi
```

See the full workflow in `.github/workflows/test-nix-install.yml`.

## Quick Test Guide

### For Developers (Quick Iteration)

```bash
# Quick single-distro test (fastest)
just test-nix-install --watch fedora:41

# Watch a specific distro in real-time
just test-nix-install --watch ubuntu:24.04

# Test all default distros with full health checks (batch mode)
just test-nix-install all

# Clean cache and test (useful when debugging)
just test-nix-install --clean --watch fedora:41
```

### For CI/CD (Non-Interactive)

```bash
# Generate matrix JSON for GitHub Actions
./tests/nix-install-test/docker-test.sh --ci-matrix all

# Run single distro test (for matrix jobs)
./tests/nix-install-test/docker-test.sh --ci ubuntu:24.04

# With GitHub token for private repos
GITHUB_TOKEN=$(gh auth token) ./tests/nix-install-test/docker-test.sh --ci ubuntu:24.04

# Using Just (convenient shortcuts)
just test-nix-install-matrix
just test-nix-install-ci ubuntu:24.04
```

### Testing Locally Without Docker

```bash
# Test install.nix directly (uses local flake)
nix-env -iA ah -f tests/nix-install-test/install.nix --dry-run

# Actually install from local flake
nix profile install .#ah

# Run health check
ah health --json | jq .
```

### What Gets Tested

The test framework validates:

1. **Native dependencies** - curl, git, xz-utils installed correctly
2. **Nix installation** - Determinate Systems installer works
3. **Flake evaluation** - `github:blocksense-network/agent-harbor` accessible
4. **Binary installation** - `ah` command available in PATH
5. **Health check** - `ah health --json` returns valid JSON
6. **Basic functionality** - `ah --help` works

### Health Check Output Example

```json
{
  "agents": [
    {
      "name": "Claude CLI",
      "available": true,
      "version": "1.2.3",
      "authenticated": true
    }
  ],
  "terminal": {
    "shell": "/bin/bash",
    "multiplexer": "none"
  },
  "fs_snapshot": {
    "provider": "git",
    "healthy": true
  }
}
```

## Troubleshooting

### "No pre-built binary available"

This is expected - the install.nix defaults to using the flake (store paths are `null` by default).

### "Binary cache not working"

Verify the substituter configuration:

```bash
nix show-config | grep substituter
```

### "GitHub token not working"

Ensure the token has access to the private repository:

```bash
# Test the token
curl -H "Authorization: token $GITHUB_TOKEN" https://api.github.com/user
```

### Docker tests hang or timeout

The tests install Nix from scratch which takes time. For a quick single-distro test:

```bash
# Quick test on specific distro (watch mode with progress updates)
just test-nix-install --watch ubuntu:24.04
```

### "dnf_pkgs: unbound variable" error

If you see this error in the test output, it may be due to:

1. **Docker image caching**: Cached images with older versions of the test script
2. **Stale containers**: Leftover containers from previous interrupted runs

**Solution - Clean and retry:**

```bash
# Remove test containers only (keeps cached base images like Gentoo)
./docker-test.sh --clean-tests --watch all

# Remove ALL cached images and force fresh install (DANGER: loses Gentoo cache!)
./docker-test.sh --clean-all --watch fedora:41

# Or manually clean up:
docker rm -f $(docker ps -aq --filter "name=ah-test-")
docker rmi $(docker images -q --filter "reference=ah-test-base-*")
```

The `--clean-tests` flag removes only test containers (safest, keeps your Gentoo cache). Use `--clean-all` only when you really need fresh package installs for all distros.

## References

- [Cachix Install Script](https://cachix.org/api/v1/install) - Inspiration for our approach
- [Nix Installer](https://github.com/DeterminateSystems/nix-installer) - The installer we use
- [Nix Manual - Binary Caches](https://nixos.org/manual/nix/stable/package-management/binary-cache-substituter.html)
