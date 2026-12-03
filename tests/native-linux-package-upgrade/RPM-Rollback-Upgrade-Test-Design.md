<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words replacepkgs
-->

# RPM Rollback Upgrade Test Design

## Scope

This proof is the RPM/dnf package-manager rollback slice for installed-version
activation. It builds real `agent-harbor-fs`, `agent-harbor-ai-tools` and `agent-harbor` RPM
packages for versions N and N+1 with the production nFPM manifests, production
post-install and pre-remove package lifecycle hooks, the production stable
launcher, and real portable Nix binaries.

The guest runs in a Fedora-family Docker container. It installs version N and
attempts the faulted N+1 upgrade with `dnf`, so dependency resolution and the
initial transaction use the normal Fedora package manager path.

## RPM Fault Semantics

The default faulted upgrade runs:

```text
env AH_DAEMON_UPGRADE_FAULT=before-adoption dnf install ...
```

The nFPM RPM postinstall script inherits that environment and invokes
`ah daemon activate-installed-version`. The activation command starts the
successor daemon and fails during pre-drain runner adoption validation before
publishing the N+1 current pointer.

The post-takeover publication-failure proof reuses the same packages and guest
driver with `AH_RPM_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication`.
In that mode, the faulted upgrade runs:

```text
env AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication dnf install ...
```

The activation command fails after successor daemon takeover but before current
metadata publication. The rollback requirement is different from the
before-adoption path: current metadata must remain on N, the old runner must
remain live, and the daemon must be restored to N from a new live root-N process
whose `/proc/<pid>/exe` is under the N installed-version root. The dnf/rpm logs
must include both the post-takeover failure and daemon rollback success.

RPM/dnf scriptlet failures are not treated like DEB half-configured packages.
There is no `dpkg --audit` equivalent state for this proof to expect. In the
Fedora 40 proof run, which predates BPP-M2p and installed the then CLI-only
package beside `agent-harbor-fs`, `dnf` printed `Complete!`, exited 0, reported a
`%post` scriptlet error for the package carrying `ah`, and the RPM database
recorded both packages at N+1. That is the behavior the
driver preserves instead of hiding: it records the actual `dnf` exit status,
the `dnf`/`rpm` logs, and `rpm -q` evidence after the fault. If a future
Fedora/dnf/rpm combination exits nonzero for the same scriptlet failure, the
test records and asserts the nonzero status. If RPM records N+1 despite the
postinstall failure, the test requires explicit scriptlet/fault evidence while
still proving that Agent Harbor activation state stayed on N.

## Repair Path

After the fault is cleared, the repair uses:

```text
rpm -Uvh --replacepkgs <N+1 RPM package files>
```

This is package-manager-level repair, not a direct script invocation. It
consumes the same N+1 RPM artifacts and reruns their RPM scriptlets even if the
same version is already recorded in the RPM database. The proof uses `rpm`
directly for repair because the desired operation is specifically "rerun the
installed package scriptlets from these local RPM artifacts"; repository-backed
`dnf reinstall` is not required for the local-file proof and can add unrelated
repository/source ambiguity.

## Assertions

The proof records and verifies:

- Version N installs through dnf and publishes current metadata for N.
- A real packaged daemon runs from N.
- A long-running real packaged `ah agent record` runner runs from N.
- The faulted N+1 dnf transaction exposes the actual RPM result: nonzero dnf
  status when that is how the platform reports it, or an N+1 RPM database entry
  with scriptlet-failure evidence when rpm records the package.
- In before-adoption mode, after the fault current metadata still points at N,
  the daemon PID remains the old N daemon, the old N runner is still live, and a new
  `/usr/bin/ah agent record` runner still resolves to N.
- In post-takeover mode, after the fault current metadata still points at N,
  the old N runner is still live, the daemon version is N, the daemon PID is a
  new live process different from the original N daemon, the restored daemon
  executable is under the N installed-version root, and fault logs mention
  successor takeover failure plus daemon rollback success.
- `rpm -Uvh --replacepkgs` without the fault completes postinstall repair,
  advances current metadata to N+1, and hands the daemon to an N+1 process.
- Old N runners survive the repair; new runners launched after repair use N+1.
- Managed cleanup refuses N while old N runners are live and removes N after
  those runners exit.

## Evidence Layout

Every run writes a unique directory:

```text
target/test-logs/native-linux-rpm-rollback-upgrade/<run-id>/
target/test-logs/native-linux-rpm-post-takeover-rollback-upgrade/<run-id>/
```

The evidence includes package build logs, expanded nFPM configs, dnf/rpm logs,
the selected fault mode in `versions.txt`, the faulted dnf exit status, package
query evidence before install, after install, after fault, and after repair,
activation-store current metadata snapshots, daemon PID snapshots, runner
manifests, `/proc/<pid>/exe` captures, live-reference snapshots, cleanup
refusal/success logs, package query output, post-takeover rollback error-line
extracts when applicable, and `assertions.json` naming the rollback facts.

## Non-Goals

This proof is intentionally limited to RPM packages installed with dnf and
repaired with rpm inside a Docker Linux guest. It does not claim DEB/apt, APK,
Pacman, AI-tools split-package rollback, AppImage, portable tarball rollback,
Incus or VM restore behavior, macOS, Windows, real-adapter package-manager
sessions, RPM/dnf AI-tools post-takeover publication failure injection, APK or
Pacman post-takeover publication failure injection, or full release-gate
coverage.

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
