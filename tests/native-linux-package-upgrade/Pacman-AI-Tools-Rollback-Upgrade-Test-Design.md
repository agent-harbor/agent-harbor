<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words ALPM libalpm noconfirm pacman scriptlet scriptlets
-->

# Pacman AI Tools Rollback Upgrade Test Design

## Scope

This proof is the Pacman/Arch package-manager rollback slice for the
`agent-harbor-ai-tools` split package. It builds real `agent-harbor-fs`,
`agent-harbor-ai-tools`, and `agent-harbor` Arch packages for versions N
and N+1 with production nFPM manifests, generated `.INSTALL` hooks, production
stable launchers, real portable Nix binaries for the core payload, and
deterministic AI-tool payload fixtures for `codex`, `codex-acp`, and
`claude-code-acp`.

The guest runs in an Arch Linux Docker container. Version N install, the
faulted N+1 upgrade, package queries, and repair all use real
`pacman -U --noconfirm`; the test does not invoke package scripts directly or
replace production package hooks.

## Targets And Fault Modes

`just test-native-linux-pacman-ai-tools-rollback-upgrade` keeps the original
before-adoption proof. The host harness defaults
`AH_PACMAN_AI_TOOLS_ROLLBACK_UPGRADE_FAULT_MODE` to `before-adoption` and
writes evidence under:

```text
target/test-logs/native-linux-pacman-ai-tools-rollback-upgrade/<run-id>/
```

`just test-native-linux-pacman-ai-tools-post-takeover-rollback-upgrade` reuses
the same package build and guest driver with
`AH_PACMAN_AI_TOOLS_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication`
and writes evidence under:

```text
target/test-logs/native-linux-pacman-ai-tools-post-takeover-rollback-upgrade/<run-id>/
```

## Pacman Scriptlet Environment

Pacman has package-manager-specific scriptlet semantics, so this proof keeps
the Pacman environment probe from the core Pacman rollback proof. Before Agent
Harbor is installed, the guest installs and upgrades a tiny generated Arch
probe package. The probe's `post_upgrade()` writes the names of its
environment's variables to `pacman-scriptlet-env-probe-upgrade.env` (values
only for the fault variables, as [Daemon-Hot-Upgrade-Integration-Test-Design.md](../../specs/Daemon-Hot-Upgrade-Integration-Test-Design.md#evidence-model) requires) and records the fault variables in
`pacman-scriptlet-env-probe-upgrade.fault`.

The Agent Harbor fault path is allowed only after the probe proves that:

```text
AH_DAEMON_UPGRADE_FAULT=before-adoption
AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication
```

reach Pacman's generated `.INSTALL` `post_upgrade()` function. If a future
Pacman/libalpm build stops preserving either environment variable, the test
fails early with the probe files in the evidence directory instead of silently
switching to a different fault model.

## Fault Model

In `before-adoption` mode, the faulted upgrade runs:

```text
env AH_DAEMON_UPGRADE_FAULT=before-adoption pacman -U --noconfirm \
  agent-harbor-fs-N+1.pkg.tar.zst \
  agent-harbor-ai-tools-N+1.pkg.tar.zst \
  agent-harbor-N+1.pkg.tar.zst
```

The production nFPM Arch package emits `.INSTALL` hooks whose
`post_upgrade()` functions run the shared `postinstall.sh`. The hook merges the
split package payloads under
`/var/lib/agent-harbor/versions/<version>` and invokes
`ah daemon activate-installed-version --storage-mode managed` from the staged
N+1 `bin/ah` once the core CLI payload is present.

With a live N daemon and a live N `ah agent record` runner whose child is
`/usr/bin/codex --hold ...`, the N+1 activation command starts the successor
daemon and then fails before adoption because
`AH_DAEMON_UPGRADE_FAULT=before-adoption` is present. The required rollback
boundary is that N+1 is not published as current and the N daemon plus N
AI-tool processes remain usable.

In `after-successor-before-publication` mode, the faulted upgrade runs:

```text
env AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication pacman -U --noconfirm \
  agent-harbor-fs-N+1.pkg.tar.zst \
  agent-harbor-ai-tools-N+1.pkg.tar.zst \
  agent-harbor-N+1.pkg.tar.zst
```

That mode injects the failure after N+1 successor daemon takeover but before
current metadata publication. The required rollback boundary is that
`current.json` remains on N, activation logs mention successor takeover and
daemon rollback success, and the daemon is restored to N from a new live N
process while old N AI-tool processes remain usable.

## Pacman Failure Semantics

The proof records Pacman's observed behavior rather than assuming DEB, RPM, or
APK semantics. Pacman may print
`error: command failed to execute correctly`, exit 0, and record the N+1
packages in the local package database even though the Agent Harbor activation
scriptlet failed. That is acceptable only if activation state remains on N.

After the faulted transaction, the test requires:

- Pacman command status, stdout/stderr, `/var/log/pacman.log`, package query
  output, and local database snapshots are recorded.
- Scriptlet or activation fault evidence is present in Pacman output or logs.
- `current.json` still points to N.
- In `before-adoption` mode, the daemon PID file still names the old N daemon
  PID and version.
- In `after-successor-before-publication` mode, the daemon PID file names a
  new live N daemon process restored after successor takeover rollback.
- The old N `codex --hold` child and old N `ah agent record` runner remain
  live under the N activation root.
- A new direct `/usr/bin/codex` launch after the fault still resolves to N.
- A new post-fault `ah agent record -- /usr/bin/codex --hold ...` runner still
  resolves to N.

## Repair Path

Repair clears the active fault by omitting the fault environment variable and
reinstalling the same N+1 package files with Pacman:

```text
pacman -U --noconfirm \
  agent-harbor-fs-N+1.pkg.tar.zst \
  agent-harbor-ai-tools-N+1.pkg.tar.zst \
  agent-harbor-N+1.pkg.tar.zst
```

This is a package-manager repair path. It reruns the generated N+1
`post_upgrade()` hooks without direct script invocation. After repair, the
test requires current metadata to advance to N+1 through daemon handoff while
old N AI-tool processes and old N runner references remain live.

## Assertions

The proof verifies:

- Version N installs through Pacman and publishes current metadata for N.
- The N managed root contains `codex`, `codex-acp`, and `claude-code-acp`.
- The generated Arch `.INSTALL` hooks for `agent-harbor` and
  `agent-harbor-ai-tools` contain `post_install()`, `post_upgrade()`, and
  installed-version activation wiring.
- Pacman preserves `AH_DAEMON_UPGRADE_FAULT=before-adoption` into
  `post_upgrade()`.
- Pacman preserves
  `AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication` into
  `post_upgrade()`.
- A real packaged daemon starts from N.
- A long-running packaged `ah agent record` runner starts from N with child
  `/usr/bin/codex --hold ...`; both the runner and shell fixture resolve under
  the N activation root.
- The N+1 upgrade exposes Pacman scriptlet or activation fault evidence even
  if Pacman exits 0 and package metadata records N+1.
- After a before-adoption fault, current metadata remains N, the old daemon
  PID/version remains N, the old codex child and runner stay alive under N,
  and new post-failure direct and recorded `codex` launches still use N.
- After a post-takeover fault, current metadata remains N, Pacman output or
  logs record successor takeover and daemon rollback success, the daemon is
  restored to N from a new live process, the old codex child and runner stay
  alive under N, and new post-failure direct and recorded `codex` launches
  still use N.
- Reinstalling the same N+1 package files through Pacman advances current
  metadata to N+1, hands the daemon to an N+1 process, and leaves N+1 AI tools
  present in the managed root.
- Old N codex children and runners survive repair; new direct and recorded
  `codex` launches use N+1.
- Cleanup refuses N while old AI-tool runner live references exist, then
  succeeds after those old runners exit.

## Evidence Layout

Every run writes a unique directory:

```text
target/test-logs/native-linux-pacman-ai-tools-rollback-upgrade/<run-id>/
target/test-logs/native-linux-pacman-ai-tools-post-takeover-rollback-upgrade/<run-id>/
```

The evidence includes package build logs, expanded nFPM configs, generated
Arch `.INSTALL` inspections, package file listings, the Pacman environment
probe, Pacman command/status logs, Pacman log snapshots, package query and
local database snapshots before install, after fault, and after repair,
current metadata snapshots, daemon PID/version evidence, AI-tool metadata
outputs, runner manifests, `/proc/<pid>/exe` captures, shell cmdline captures,
live-reference snapshots, cleanup refusal/success logs, repair reinstall logs,
and `assertions.json`. Post-takeover runs additionally include
`fault_mode=after-successor-before-publication` in `versions.txt` and
machine-readable assertions for restored daemon rollback and log evidence.

## Non-Goals

This proof is deliberately Pacman/Arch-only and uses deterministic AI-tool
shell fixtures. It does not claim AppImage, Incus/VM prepared snapshot
execution, macOS, Windows, decoded real third-party adapter package-manager
sessions with a mocked LLM, broader package-manager/container/VM rollback
coverage, AI-tools post-takeover release-gate coverage, or full M6/M7 release
gates.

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
