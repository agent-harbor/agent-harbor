<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words dpkg prereqs
-->

# DEB Rollback Upgrade Test Design

## Scope

This proof is the DEB/apt-only package-manager rollback slice for installed
version activation. It builds real `agent-harbor-fs`, `agent-harbor-ai-tools` and `agent-harbor`
DEB packages for versions N and N+1 with the production nFPM manifests,
production post-install and pre-remove package lifecycle hooks, the production stable launcher,
and real portable Nix binaries.

The guest runs in an Ubuntu or Debian Docker container and uses `apt-get` for
the install and faulted upgrade attempt. The repair path uses `dpkg
--configure -a`, so the same package maintainer script is retried by the
package manager after the injected failure is cleared.

## Fault Models

The default rollback proof keeps the original pre-adoption fault model:

```text
env AH_DAEMON_UPGRADE_FAULT=before-adoption apt-get install ...
```

The nFPM postinstall hook inherits that environment from apt/dpkg and invokes
`ah daemon activate-installed-version`. The activation command starts the
successor daemon and fails during pre-drain runner adoption validation before
publishing the N+1 current pointer. The test requires the apt upgrade attempt
to exit nonzero and requires `dpkg --audit` to report incomplete package
configuration after the failure.

The post-takeover publication-failure proof reuses the same packages and guest
driver with:

```text
env AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication apt-get install ...
```

That hook fires after the N+1 successor daemon has taken over the PID file but
before current metadata is published. The activation command must fail the
package-manager attempt, leave current metadata on N, and restore the daemon to
version N from a new process. The evidence requires activation logs mentioning
the post-takeover failure and daemon rollback success.

## Assertions

The proof records and verifies:

- Version N installs through apt and publishes current metadata for N.
- A real packaged daemon runs from N.
- A long-running real packaged `ah agent record` runner runs from N.
- The faulted N+1 apt upgrade fails as expected instead of being treated as a
  normal successful upgrade.
- In the default pre-adoption mode, after the fault current metadata still
  points at N, the daemon PID remains the old N daemon, the old N runner is
  still live, and a new `/usr/bin/ah agent record` runner still resolves to N.
- In post-takeover mode, after the fault current metadata still points at N,
  the daemon PID is live, different from the original N PID, reports version
  N, and executes from the N installed-version root; the old N runner remains
  live and a new `/usr/bin/ah agent record` runner still resolves to N.
- `dpkg --configure -a` without the fault completes package configuration,
  advances current metadata to N+1, and hands the daemon to an N+1 process.
- Old N runners survive the repair; new runners launched after repair use N+1.
- Managed cleanup refuses N while old N runners are live and removes N after
  those runners exit.

## Evidence Layout

Every run writes a unique directory:

```text
target/test-logs/native-linux-deb-rollback-upgrade/<run-id>/
target/test-logs/native-linux-deb-post-takeover-rollback-upgrade/<run-id>/
```

The evidence includes package build logs, expanded nFPM configs, apt/dpkg logs,
the faulted apt exit status, `dpkg --audit` output before and after repair,
activation-store current metadata snapshots, daemon PID snapshots, runner
manifests, `/proc/<pid>/exe` captures, live-reference snapshots, cleanup
refusal/success logs, package query output, and `assertions.json` naming the
rollback facts. `versions.txt` and `assertions.json` record the active fault
mode.

## Non-Goals

This proof is intentionally limited to DEB packages installed and repaired
with apt/dpkg inside a Docker Linux guest. It does not claim RPM/dnf, APK,
Pacman, AI-tools split-package rollback, AppImage, portable tarball rollback,
Incus or VM restore behavior, macOS, Windows, real-adapter package-manager
sessions, post-takeover publication-failure rollback for other package
managers, or full release-gate coverage.

## The Package Set

Since BPP-M2p (`specs/Packaging.md` § Package Hierarchy, PKG-AREQ10) the
package that carries `ah` and its activation is `agent-harbor`, which depends
on `agent-harbor-fs` and `agent-harbor-ai-tools` of its own version; the
retired CLI-only package this proof installed before is no longer built. The
runner expands each production nFPM config with `nfpm-package-set.py`. The
`ah`, snapshot daemon, AgentHarborFS and proxy binaries are the real portable
builds. Every other payload is a stand-in: Appium, `oq`, the AI tools (unless
this proof stages its own versioned AI-tools payloads), and a stub Electron app
that nothing in the guest starts. Every dependency on a distribution package
except `tmux` and `fuse3` is left out, so the guest needs nothing the prepared
base images do not carry. The Electron libraries and the desktop stack are
checked by `tests/nfpm_package_relations_test.py` and the release's repository
installs, not here.
