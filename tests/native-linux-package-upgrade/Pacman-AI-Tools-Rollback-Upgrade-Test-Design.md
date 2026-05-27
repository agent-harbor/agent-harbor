<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words ALPM libalpm noconfirm pacman scriptlet scriptlets
-->

# Pacman AI Tools Rollback Upgrade Test Design

## Scope

This proof is the Pacman/Arch package-manager rollback slice for the
`agent-harbor-ai-tools` split package. It builds real `agent-harbor-fs`,
`agent-harbor-cli`, and `agent-harbor-ai-tools` Arch packages for versions N
and N+1 with production nFPM manifests, generated `.INSTALL` hooks, production
stable launchers, real portable Nix binaries for the core payload, and
deterministic AI-tool payload fixtures for `codex`, `codex-acp`, and
`claude-code-acp`.

The guest runs in an Arch Linux Docker container. Version N install, the
faulted N+1 upgrade, package queries, and repair all use real
`pacman -U --noconfirm`; the test does not invoke package scripts directly or
replace production package hooks.

## Pacman Scriptlet Environment

Pacman has package-manager-specific scriptlet semantics, so this proof keeps
the Pacman environment probe from the core Pacman rollback proof. Before Agent
Harbor is installed, the guest installs and upgrades a tiny generated Arch
probe package. The probe's `post_upgrade()` writes the complete environment to
`pacman-scriptlet-env-probe-upgrade.env` and records the fault variable in
`pacman-scriptlet-env-probe-upgrade.fault`.

The Agent Harbor fault path is allowed only after the probe proves that:

```text
AH_DAEMON_UPGRADE_FAULT=before-adoption
```

reaches Pacman's generated `.INSTALL` `post_upgrade()` function. If a future
Pacman/libalpm build stops preserving that environment variable, the test fails
early with the probe files in the evidence directory instead of silently
switching to a different fault model.

## Fault Model

The faulted upgrade runs:

```text
env AH_DAEMON_UPGRADE_FAULT=before-adoption pacman -U --noconfirm \
  agent-harbor-fs-N+1.pkg.tar.zst \
  agent-harbor-cli-N+1.pkg.tar.zst \
  agent-harbor-ai-tools-N+1.pkg.tar.zst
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
- The daemon PID file still names the old N daemon PID and version.
- The old N `codex --hold` child and old N `ah agent record` runner remain
  live under the N activation root.
- A new direct `/usr/bin/codex` launch after the fault still resolves to N.
- A new post-fault `ah agent record -- /usr/bin/codex --hold ...` runner still
  resolves to N.

## Repair Path

Repair clears the fault by omitting `AH_DAEMON_UPGRADE_FAULT` and reinstalling
the same N+1 package files with Pacman:

```text
pacman -U --noconfirm \
  agent-harbor-fs-N+1.pkg.tar.zst \
  agent-harbor-cli-N+1.pkg.tar.zst \
  agent-harbor-ai-tools-N+1.pkg.tar.zst
```

This is a package-manager repair path. It reruns the generated N+1
`post_upgrade()` hooks without direct script invocation. After repair, the
test requires current metadata to advance to N+1 through daemon handoff while
old N AI-tool processes and old N runner references remain live.

## Assertions

The proof verifies:

- Version N installs through Pacman and publishes current metadata for N.
- The N managed root contains `codex`, `codex-acp`, and `claude-code-acp`.
- The generated Arch `.INSTALL` hooks for `agent-harbor-cli` and
  `agent-harbor-ai-tools` contain `post_install()`, `post_upgrade()`, and
  installed-version activation wiring.
- Pacman preserves `AH_DAEMON_UPGRADE_FAULT=before-adoption` into
  `post_upgrade()`.
- A real packaged daemon starts from N.
- A long-running packaged `ah agent record` runner starts from N with child
  `/usr/bin/codex --hold ...`; both the runner and shell fixture resolve under
  the N activation root.
- The N+1 upgrade exposes Pacman scriptlet or activation fault evidence even
  if Pacman exits 0 and package metadata records N+1.
- After the fault, current metadata remains N, the old daemon PID/version
  remains N, the old codex child and runner stay alive under N, and new
  post-failure direct and recorded `codex` launches still use N.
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
```

The evidence includes package build logs, expanded nFPM configs, generated
Arch `.INSTALL` inspections, package file listings, the Pacman environment
probe, Pacman command/status logs, Pacman log snapshots, package query and
local database snapshots before install, after fault, and after repair,
current metadata snapshots, daemon PID/version evidence, AI-tool metadata
outputs, runner manifests, `/proc/<pid>/exe` captures, shell cmdline captures,
live-reference snapshots, cleanup refusal/success logs, repair reinstall logs,
and `assertions.json`.

## Non-Goals

This proof is deliberately Pacman/Arch-only and uses deterministic AI-tool
shell fixtures. It does not claim AppImage, Incus/VM prepared snapshot
execution, macOS, Windows, decoded real third-party adapter package-manager
sessions with a mocked LLM, post-takeover publication failure injection,
broader package-manager/container/VM rollback coverage, or full M6/M7 release
gates.
