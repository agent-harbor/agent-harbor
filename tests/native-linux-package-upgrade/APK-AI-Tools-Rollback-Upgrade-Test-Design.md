<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words scriptlet
-->

# APK AI Tools Rollback Upgrade Test Design

## Scope

This proof is the APK/apk package-manager rollback slice for the
`agent-harbor-ai-tools` split package. It builds real `agent-harbor-fs`,
`agent-harbor-cli`, and `agent-harbor-ai-tools` APK packages for versions N and
N+1 with production nFPM manifests, production lifecycle scripts, stable
launchers, real portable Nix binaries for the core payload, and deterministic
AI-tool payload fixtures for `codex`, `codex-acp`, and `claude-code-acp`.

The guest runs in an Alpine Docker container. Installs, the faulted upgrade,
package queries, repair, and cleanup are performed with real `apk`. No
production package script is replaced by the test.

## APK Scriptlet Environment

Alpine apk runs maintainer scripts with a sanitized environment. The driver
installs a tiny probe APK with:

```text
env AH_DAEMON_UPGRADE_FAULT=before-adoption apk add --allow-untrusted ...
```

The probe records the scriptlet environment and asserts that
`AH_DAEMON_UPGRADE_FAULT` is absent. Therefore this proof does not rely on
`AH_DAEMON_UPGRADE_FAULT` as the effective APK fault trigger. It still passes
that variable to the N+1 upgrade and records that apk strips it.

For the live daemon, the proof uses the production default root daemon PID file
under `/root/.local/state/agent-harbor/daemon.pid`, because apk also strips the
test-only `AH_NFPM_DAEMON_PID_FILE` override before the production scriptlet
can read it.

## Fault Model

The effective fault is an APK-specific stale live-reference failure:

- Install N `agent-harbor-fs`, `agent-harbor-cli`, and
  `agent-harbor-ai-tools`.
- Start a real packaged N daemon.
- Start a long-running N `/usr/bin/codex --hold ...` under a real packaged
  `ah agent record` runner and prove both resolve through the N activation
  root.
- Start a second real packaged N `ah agent record` runner, wait for its runner
  live reference, kill the runner process, and leave the dead-pid runner live
  reference behind.
- Run the N+1 APK upgrade for all three packages.

The activation command rejects successor adoption while that dead-pid runner
reference exists, so the N+1 post-upgrade scriptlet fails before publishing
current metadata.

## APK Failure And Repair Semantics

The faulted N+1 command is:

```text
env AH_DAEMON_UPGRADE_FAULT=before-adoption apk add --allow-untrusted ...
```

The required APK facts are:

- apk exits nonzero for the scriptlet failure.
- The package database state after the fault is recorded; on the current proof
  path it records N+1 for `agent-harbor-fs`, `agent-harbor-cli`, and
  `agent-harbor-ai-tools`.
- Scriptlet failure evidence is present in the apk logs.
- `current.json`, the daemon PID/version, the old codex child, and the old
  runner stay on N.
- A post-fault direct `/usr/bin/codex` and a post-fault recorded
  `/usr/bin/codex --hold ...` runner still resolve to N.

Repair clears only the induced stale live-reference file, builds a local APK
repository from the same N+1 package files, indexes it with `apk index`, and
runs:

```text
apk fix --allow-untrusted --repository <repo> --reinstall \
  agent-harbor-fs agent-harbor-cli agent-harbor-ai-tools
```

The repair must rerun real N+1 scriptlets through apk, advance current metadata
to N+1, and hand the daemon to an N+1 process.

## Assertions

The proof verifies:

- N installs through `apk add --allow-untrusted`.
- The N managed root contains `ah`, `codex`, `codex-acp`, and
  `claude-code-acp`.
- `/usr/bin/codex` resolves through the N activation root after install.
- A long-running old codex child and its `ah agent record` runner remain live
  on N before, during, and after the faulted upgrade.
- APK strips `AH_DAEMON_UPGRADE_FAULT` from maintainer scripts.
- The stale dead-pid runner live-reference fault is created from a real
  packaged N runner and is the actual fault route.
- The faulted APK upgrade exits nonzero and records scriptlet failure evidence.
- Current metadata and current daemon remain on N after the fault.
- Post-fault direct and recorded codex launches use N.
- Repair with `apk fix --reinstall` against the local N+1 repository advances
  current metadata and daemon execution to N+1.
- Old N codex children and runners survive repair; new direct and recorded
  codex launches use N+1.
- Cleanup refuses N while old AI-tool runner live references exist, then
  succeeds after those old processes exit.

## Evidence Layout

Every run writes a unique directory:

```text
target/test-logs/native-linux-apk-ai-tools-rollback-upgrade/<run-id>/
```

The evidence includes package build logs, expanded nFPM configs, generated
AI-tool fixture payloads, apk environment probe output, apk command/status
logs, APK database and world snapshots before install, after fault, and after
repair, current metadata snapshots, daemon PID/version evidence, AI-tool
metadata outputs, runner manifests, `/proc/<pid>/exe` captures, shell cmdline
captures, stale live-reference evidence, repair repository files and index,
live-reference snapshots, cleanup refusal/success logs, and `assertions.json`.

## Non-Goals

This proof is deliberately APK/apk-only and uses deterministic AI-tool shell
fixtures. It does not claim other package managers' AI-tools rollback
semantics, AppImage, Incus or VM prepared snapshot execution, macOS, Windows,
decoded real third-party adapter package-manager sessions with a mocked LLM,
post-takeover publication failure injection, broader package-manager/container/VM
rollback coverage, or full M6/M7 release gates.
