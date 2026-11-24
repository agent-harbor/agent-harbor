<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words replacepkgs scriptlet
-->

# RPM AI Tools Rollback Upgrade Test Design

## Scope

This proof is the RPM/dnf package-manager rollback slice for the
`agent-harbor-ai-tools` split package. It builds real `agent-harbor-fs`,
`agent-harbor-ai-tools`, and `agent-harbor` RPM packages for versions N and
N+1 with the production nFPM manifests, production lifecycle scripts, stable
launchers, real portable Nix binaries for the core payload, and deterministic
AI-tool payload fixtures.

The guest runs in a Fedora-family Docker container. Installs, the faulted
upgrade, package queries, and repair are performed with real `dnf` and `rpm`.
No production package script is replaced by the test.

The harness has two fault modes:

- `before-adoption` is the default target,
  `just test-native-linux-rpm-ai-tools-rollback-upgrade`, and writes under
  `target/test-logs/native-linux-rpm-ai-tools-rollback-upgrade/<run-id>/`.
- `after-successor-before-publication` is the post-takeover publication-failure
  target, `just test-native-linux-rpm-ai-tools-post-takeover-rollback-upgrade`,
  and writes under
  `target/test-logs/native-linux-rpm-ai-tools-post-takeover-rollback-upgrade/<run-id>/`.

## Observed RPM Semantics

The before-adoption N+1 faulted upgrade runs:

```text
env AH_DAEMON_UPGRADE_FAULT=before-adoption dnf install -y ...
```

The post-takeover N+1 faulted upgrade runs:

```text
env AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication dnf install -y ...
```

RPM scriptlet failures are not equivalent to DEB configuration failures. In the
observed Fedora/dnf path, a failing `%post` can still leave `dnf` exiting 0 and
the RPM database recording the N+1 package versions. Therefore neither fault
mode relies on the package-manager exit status alone. The proof requires
scriptlet or activation fault evidence from the dnf/rpm logs, records whether
`dnf` exited nonzero, records whether RPM metadata already shows N+1, and
asserts the activation boundary instead: `current.json`, the serving daemon,
old AI-tool processes, and post-fault launches must remain on N until repair.

In post-takeover mode the required evidence must mention successor daemon
takeover and daemon rollback success. The daemon PID after the failed upgrade
must be a new live N daemon process, not the original N process, and its
`/proc/<pid>/exe` path must be under the N managed installed-version root.

Repair clears the fault and reruns the same N+1 RPM payloads with:

```text
rpm -Uvh --replacepkgs ...
```

That repair path reruns the production scriptlets against the same package
files and must publish N+1 through daemon handoff.

## Assertions

The proof verifies:

- Version N installs through dnf and publishes current metadata for N.
- The N managed root contains `codex`, `codex-acp`, and `claude-code-acp`.
- A real packaged daemon starts from N.
- A long-running packaged `ah agent record` runner starts from N with child
  `/usr/bin/codex --hold ...`; both the runner and shell fixture resolve under
  the N activation root.
- In before-adoption mode, the N+1 upgrade exposes RPM scriptlet or activation
  fault evidence even if `dnf` exits 0 and RPM metadata records N+1. After the
  fault, current metadata remains N, the old daemon PID/version remains N, the
  old codex child and runner stay alive under N, and new post-failure direct
  and recorded `codex` launches still use N.
- In post-takeover mode, the N+1 upgrade exposes activation evidence for
  `AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication`, successor
  daemon takeover, and daemon rollback success. After the fault, current
  metadata remains N, the daemon is restored to N from a new live process, the
  old codex child and old `ah agent record` runner stay alive under N, and new
  post-failure direct and recorded `codex` launches still use N.
- Repair with `rpm -Uvh --replacepkgs` advances current metadata to N+1, hands
  the daemon to an N+1 process, and leaves N+1 `codex`, `codex-acp`, and
  `claude-code-acp` present in the managed root.
- Old N codex children and runners survive the repair; new direct and recorded
  `codex` launches use N+1.
- Cleanup refuses N while old AI-tool runner live references exist, then
  succeeds after those old runners exit.

## Evidence Layout

Every run writes a unique directory:

```text
target/test-logs/native-linux-rpm-ai-tools-rollback-upgrade/<run-id>/
target/test-logs/native-linux-rpm-ai-tools-post-takeover-rollback-upgrade/<run-id>/
```

The evidence includes package build logs, expanded nFPM configs, dnf/rpm logs,
faulted dnf status, package query evidence before install, after install, after
failure, and after repair, current metadata snapshots, scriptlet failure
evidence, daemon PID/version evidence, AI-tool metadata outputs, runner
manifests, `/proc/<pid>/exe` captures for daemon and runner processes, shell
cmdline captures for AI-tool fixtures, live-reference snapshots, cleanup
refusal/success logs, repair reinstall logs, and `assertions.json`.

Post-takeover runs additionally include `fault_mode=after-successor-before-publication`
in `versions.txt`, post-takeover activation error lines, and
`daemon-after-post-takeover-fault.*` evidence proving the restored N daemon PID
is a new live process under the N managed root.

## Non-Goals

This proof is deliberately RPM/dnf-only and uses deterministic AI-tool shell
fixtures. It does not claim other package managers' AI-tools rollback
semantics, AppImage, Incus or VM prepared snapshot execution, macOS, Windows,
decoded real third-party adapter package-manager sessions with a mocked LLM,
APK/apk or Pacman/Arch AI-tools post-takeover publication-failure rollback,
broader package-manager/container/VM rollback coverage, or full M6/M7 release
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
