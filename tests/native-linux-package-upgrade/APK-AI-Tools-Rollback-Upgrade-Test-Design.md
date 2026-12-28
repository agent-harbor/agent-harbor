<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words scriptlet
-->

# APK AI Tools Rollback Upgrade Test Design

## Scope

This proof is the APK/apk package-manager rollback slice for the
`agent-harbor-ai-tools` split package. It builds real `agent-harbor-fs`,
`agent-harbor-ai-tools`, and `agent-harbor` APK packages for versions N and
N+1 with production nFPM manifests, production lifecycle scripts, stable
launchers, real portable Nix binaries for the core payload, and deterministic
AI-tool payload fixtures for `codex`, `codex-acp`, and `claude-code-acp`.

The guest runs in an Alpine Docker container. Installs, the faulted upgrade,
package queries, repair, and cleanup are performed with real `apk`. No
production package script is replaced by the test.

## Fault Modes And Evidence Namespaces

The harness supports two explicit fault modes:

- `unsupported-runner-protocol` is the default used by
  `just test-native-linux-apk-ai-tools-rollback-upgrade`. It preserves the
  original before-adoption-equivalent APK proof and writes evidence under
  `target/test-logs/native-linux-apk-ai-tools-rollback-upgrade/<run-id>/`.
- `after-successor-before-publication` is the post-takeover publication-failure
  mode used by
  `just test-native-linux-apk-ai-tools-post-takeover-rollback-upgrade`. It
  writes evidence under
  `target/test-logs/native-linux-apk-ai-tools-post-takeover-rollback-upgrade/<run-id>/`.

Both modes use the same real APK packages, real `apk add` fault attempt, real
`apk fix --reinstall` repair, production nFPM scripts and stable launchers,
real portable core binaries, and deterministic AI-tool fixture payloads.

## APK Scriptlet Environment

Alpine apk runs maintainer scripts with a sanitized environment. The driver
installs a tiny probe APK with:

```text
env AH_DAEMON_UPGRADE_FAULT=before-adoption \
    AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication \
    apk add --allow-untrusted ...
```

The probe records the scriptlet environment and asserts that
`AH_DAEMON_UPGRADE_FAULT` and `AH_DAEMON_ACTIVATION_FAULT` are both absent.
Therefore the APK proof does not rely on either environment fault reaching
production package scriptlets. The unsupported-runner mode still passes
`AH_DAEMON_UPGRADE_FAULT` to the N+1 upgrade and records that apk strips it.
The post-takeover mode does not rely on
`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication`; it creates a
real activation-store current-pointer publication fault instead.

For the live daemon, the proof uses the production default root daemon PID file
under `/root/.local/state/agent-harbor/server.pid`, because apk also strips the
test-only `AH_NFPM_DAEMON_PID_FILE` override before the production scriptlet
can read it.

## Unsupported-Runner Fault Model

The default effective fault is a live runner that a daemon cannot adopt:

- Install N `agent-harbor-fs`, `agent-harbor-ai-tools`, and
  `agent-harbor`.
- Start a real packaged N daemon.
- Start a long-running N `/usr/bin/codex --hold ...` under a real packaged
  `ah agent record` runner and prove both resolve through the N activation
  root.
- Start a second real packaged N `ah agent record` runner and kill it, which
  leaves its live reference behind.
- Start a third one that declares runner protocol version 0, below the oldest
  version a daemon accepts, and leave it running.
- Run the N+1 APK upgrade for all three packages.

The successor refuses the hand-over while the third runner lives, so the N+1
post-upgrade scriptlet fails before publishing current metadata. The killed
runner's reference does not block a hand-over (`specs/Live-Upgrades.md`, "Stale
runner references"): the refused one keeps it and the repaired one removes it.

## Post-Takeover Fault Model

The post-takeover mode proves publication-failure rollback after successor
daemon takeover without depending on scriptlet environment propagation:

- Install N and verify `current.json` points at N.
- Start a real packaged N daemon.
- Start a long-running N `/usr/bin/codex --hold ...` under a real packaged
  `ah agent record` runner and prove both resolve through the N activation
  root.
- Replace the activation-store `current` pointer path with a directory while
  leaving `current.json` valid and pointing at N. The driver records
  `current-pointer-directory-fault.path`,
  `current-json-before-publication-fault.json`, and later
  `current-pointer-directory-fault-cleared.path`.
- Run the N+1 APK upgrade for all three packages with no activation env-fault
  assumption.

The successor daemon takes over, the production current-pointer publication
path fails because `current` is a directory, activation rolls back to a new
live N daemon process, and apk exits nonzero. The required log evidence must
mention successor daemon takeover and daemon rollback success.

## APK Failure And Repair Semantics

The faulted N+1 command of the unsupported-runner mode is:

```text
env AH_DAEMON_UPGRADE_FAULT=before-adoption apk add --allow-untrusted ...
```

The post-takeover N+1 command is a plain real APK upgrade after the
current-pointer directory fault has been created:

```text
apk add --allow-untrusted ...
```

The required APK facts are:

- apk exits nonzero for the scriptlet failure.
- The package database state after the fault is recorded; on the current proof
  path it records N+1 for `agent-harbor-fs`, `agent-harbor-ai-tools`, and
  `agent-harbor`.
- Scriptlet failure evidence is present in the apk logs.
- In post-takeover mode, the evidence must also prove successor daemon
  takeover, daemon rollback success, restored daemon N from a new process, and
  `current.json` still valid on N.
- `current.json`, the daemon PID/version, the old codex child, and the old
  runner stay on N.
- A post-fault direct `/usr/bin/codex` and a post-fault recorded
  `/usr/bin/codex --hold ...` runner still resolve to N.

Repair clears only the induced fault for the active mode: the unsupported
runner, which is ended and removes its own reference, or the activation-store `current`
directory in post-takeover mode. It then builds a local APK repository from the
same N+1 package files, indexes it with `apk index`, and runs:

```text
apk fix --allow-untrusted --repository <repo> --reinstall \
  agent-harbor-fs agent-harbor-ai-tools agent-harbor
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
- APK strips both `AH_DAEMON_UPGRADE_FAULT` and
  `AH_DAEMON_ACTIVATION_FAULT` from maintainer scripts.
- The default fault is a live packaged N runner that declares an unsupported
  protocol version. The failed upgrade names its reference and does not end it.
- A killed N runner's reference is kept by the failed upgrade and removed by the
  repaired one.
- In post-takeover mode, the current-pointer directory fault is created only
  after N current metadata exists, then cleared before repair.
- The faulted APK upgrade exits nonzero and records scriptlet failure evidence.
- Current metadata and current daemon remain on N after the fault.
- In post-takeover mode, log evidence reports successor takeover and daemon
  rollback success, and the daemon is restored to a new live N process.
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
target/test-logs/native-linux-apk-ai-tools-post-takeover-rollback-upgrade/<run-id>/
```

The evidence includes package build logs, expanded nFPM configs, generated
AI-tool fixture payloads, apk environment probe output, apk command/status
logs, APK database and world snapshots before install, after fault, and after
repair, current metadata snapshots, daemon PID/version evidence, AI-tool
metadata outputs, runner manifests, `/proc/<pid>/exe` captures, shell cmdline
captures, per-mode fault creation and cleanup evidence, repair repository files
and index, live-reference snapshots, cleanup refusal/success logs, and
`assertions.json`.

Post-takeover runs additionally include `fault_mode=after-successor-before-publication`
in `versions.txt`, post-takeover activation error lines, current-pointer
directory fault files, and `daemon-after-post-takeover-fault.*` evidence
proving the restored N daemon PID is a new live process.

## Non-Goals

This proof is deliberately APK/apk-only and uses deterministic AI-tool shell
fixtures. It does not claim other package managers' AI-tools rollback
semantics, AppImage, Incus or VM prepared snapshot execution, macOS, Windows,
decoded real third-party adapter package-manager sessions with a mocked LLM,
Pacman/Arch AI-tools post-takeover publication-failure rollback,
non-Docker package-manager/container/VM rollback coverage, or full M6/M7
release gates.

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
