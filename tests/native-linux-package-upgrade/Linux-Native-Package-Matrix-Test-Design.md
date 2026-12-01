<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words subtests
-->

# Linux Native Package Upgrade Matrix Test Design

## Scope

This test is the Linux-verifiable M6 slice for installed-version activation.
It is a host-side Docker matrix gate over the already implemented native Linux
package-manager proofs. It does not replace those proofs and does not create
weaker package simulations; it runs the same Just targets that build real nFPM
packages and install or upgrade them through the target distribution package
manager.

The matrix covers:

- DEB core package upgrades with Ubuntu `apt`/`dpkg`.
- RPM core package upgrades with Fedora `dnf`/`rpm`.
- APK core package upgrades with Alpine `apk`.
- Pacman core package upgrades with Arch `pacman`.
- DEB, RPM, APK, and Pacman `agent-harbor-ai-tools` split-package upgrades.

The Linux-only matrix is an implemented slice of M6, not the full M6
container/VM package matrix. Incus system-container coverage, prepared VM lease
pools, macOS, Windows, real third-party adapter sessions with a mocked LLM
server, AppImage coverage, broader package-manager/container/VM rollback
coverage, and full
release gates remain outstanding. The DEB/apt, RPM/dnf, APK/apk, and Pacman
core rollback proofs plus the DEB/apt, RPM/dnf, APK/apk, and Pacman AI-tools
rollback proofs are separate targets, not part of this matrix runner.

## Real Versus Mocked Behavior

The matrix runner is intentionally thin. Each subtest remains responsible for
building package artifacts, starting the guest container, installing version N,
running live daemon and runner processes, upgrading to N+1, checking activation
metadata, and proving cleanup behavior.

Real components exercised by the subtests:

- Production nFPM manifests, lifecycle scripts, and stable launchers.
- Real package-manager commands inside Docker guests.
- Real portable `ah`, `ah daemon serve`, and `ah agent record` processes.
- Real activation-store current metadata, live-reference tracking, and cleanup
  refusal or success behavior.

Mocked or deterministic components:

- The AI-tools proofs use deterministic shell payloads for `codex`,
  `codex-acp`, and `claude-code-acp`. They verify package split/merge behavior
  and process pinning, but they do not exercise the real third-party ACP
  adapter protocol.
- No LLM server is started by this matrix slice. Mocked-LLM, real-adapter
  multi-session scenarios remain a separate outstanding test design.

## Host Concurrency

The matrix runner uses a repo-local `flock` lock under
`target/test-locks/native-linux-package-upgrade-matrix.lock`. The lock is held
for the full matrix run so two hosts sharing the same checkout cannot
interleave evidence, compete for the same Docker daemon capacity, or create
confusing package-test side effects in the same `target/` tree.

The lock does not require root. If another matrix run is active, the runner
waits for the lock instead of starting a second matrix concurrently.

## Evidence Layout

Every run creates a unique directory:

```text
target/test-logs/native-linux-package-upgrade-matrix/<run-id>/
```

The evidence directory contains:

- `matrix.log` with host orchestration timestamps.
- `docker-version.txt` and `docker-info.txt`.
- `environment.json` with host metadata and effective Docker image variables.
- `subtests/<target>.log` for each completed or failed Just target.
- `records.jsonl`, an append-only execution record.
- `matrix-summary.json`, a compact machine-readable summary containing the
  target name, status, log path, and parsed subtest evidence directory.

Each subtest log preserves full stdout and stderr from the corresponding Just
target. The runner parses the subtest's printed `evidence: ...` line and records
it in `matrix-summary.json`. If a subtest exits successfully without printing
an evidence line, the matrix fails because the evidence contract is incomplete.
It also fails when the printed directory existed before that target started, or
is a directory another target of the same run printed: a matrix summary lists
only evidence that its own run produced.

On success, the runner prints only a concise pass line and the matrix evidence
directory. On failure, it prints the matrix evidence directory plus file path and
size summaries for the relevant logs.

## Out Of Scope

This Docker matrix does not satisfy the full M6 release gate by itself. The
following work remains:

- Incus package-upgrade runs for Linux scenarios that need a stronger
  service-manager boundary.
- Prepared VM lease pools with exclusive queueing, heartbeat, stale-lease
  detection, restore-to-base-snapshot behavior, and quarantine.
- macOS Homebrew, cask/app-bundle, LaunchAgent, and LaunchDaemon package
  upgrade proofs.
- Windows NSIS/MSI package upgrade proofs with locked executable, DLL, and
  helper-process evidence.
- Mocked-LLM multi-session tests that use real third-party ACP adapters.
- AppImage activation coverage.
- Broader package-manager/container/VM successor-daemon fault injection.
- Final release gates that require every supported package family to have
  passing container-backed or VM-backed upgrade evidence.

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
