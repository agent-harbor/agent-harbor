<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words ahapk prereq procps scriptlet scriptlets SHLVL
-->

# Incus APK Rollback Upgrade Test Design

## Scope

This test is the next Linux-verifiable M6 Incus package-manager workload
proof. It is scoped to the Alpine APK/apk rollback path and proves two
Linux-verifiable fault points:

- `unsupported-runner-protocol`, where the N+1 package post-upgrade
  activation fails before the successor daemon takes over because a live
  runner declares a protocol version the successor does not support.
- `after-successor-before-publication`, where the successor N+1 daemon has
  already taken over and then fails before the activation-store `current`
  pointer is published, so the daemon is rolled back to a new N process.

The proof uses real version N and N+1 `.apk` packages for
`agent-harbor-fs`, `agent-harbor-ai-tools` and `agent-harbor` built from the production nFPM
manifests. The Incus guest installs, fault-injects, and repairs those
packages with real `apk add --allow-untrusted` and `apk fix --reinstall`,
runs the real daemon and real `ah agent record` runner processes, and
reuses the existing `guest-apk-rollback-upgrade-driver.sh` semantics from
the Docker APK rollback proof. No LLM server is needed for this slice.

## APK Scriptlet Environment

Alpine apk maintainer scripts run with a sanitized environment that strips
both `AH_DAEMON_UPGRADE_FAULT` and `AH_DAEMON_ACTIVATION_FAULT` from the
scriptlet environment, even when those variables are set on the `apk add`
command line. The guest driver records that behavior with an `apk add`
environment probe package and asserts that both fault variables are
absent from the scriptlet environment.

Because apk strips both fault variables, the proof does not use an
environment fault as the effective trigger for either mode. The guest
driver still sets `AH_DAEMON_UPGRADE_FAULT` / `AH_DAEMON_ACTIVATION_FAULT`
on the failing `apk add` command line, records that apk strips them, and
uses an activation-state-level fault instead:

- In `unsupported-runner-protocol` mode the driver starts a live
  runner that declares runner protocol version 0. Its live reference under
  `/var/lib/agent-harbor/live-references/` makes the successor refuse the
  hand-over before the activation-store `current` pointer moves.
- In `after-successor-before-publication` mode the driver injects a real
  activation-store `current` pointer publication fault: it pre-creates a
  blocking directory at the `current` pointer pathname itself (it removes the
  symlink and creates a directory of the same name, never touching the
  version root the symlink pointed at) so the successor N+1
  daemon takes over and then fails when it tries to publish the new
  pointer. The daemon then rolls back from N+1 to a fresh N process.

The Incus APK rollback proof therefore uses the same
`guest-apk-rollback-upgrade-driver.sh` as the Docker APK proof without
modification and accepts both `unsupported-runner-protocol` and
`after-successor-before-publication` fault modes through
`AH_INCUS_APK_ROLLBACK_UPGRADE_FAULT_MODE`. Other modes are rejected.

## Prepared Base Snapshot

The workload reuses the prepared Alpine edge Incus APK base recipe from
`test-incus-apk-package-base`. That recipe is documented in
`Incus-APK-Upgrade-Test-Design.md` and writes evidence under:

```text
target/test-logs/incus-apk-package-base/<run-id>/
```

The recipe creates generated `ah-incus-apk-base-*` and
`ah-incus-apk-clone-*` instances plus a generated `ahapk*` Incus bridge,
fetches a fixed Alpine edge prerequisite `.apk` closure on the host with
`apk fetch --recursive --root <staging> --arch x86_64 --allow-untrusted`,
builds a local repo with host `apk index --rewrite-arch x86_64`,
signs its index with a key made for the run and trusted by the guest,
pushes the repository into the guest at
`/opt/agent-harbor-apk-prereq-repo/x86_64/`, rewrites
`/etc/apk/repositories` to only the local repo, validates Alpine and
`apk add --allow-untrusted` prerequisites through a disposable clone,
creates a base snapshot, writes `env.sh`, and can preserve the base in
keep mode for a workload runner. The rollback workload accepts an
externally supplied `AH_INCUS_APK_BASE_ENV_FILE` /
`AH_INCUS_APK_ROLLBACK_BASE_ENV_FILE` or calls
`prepare-incus-apk-package-base.sh --keep` and owns cleanup of the
generated base and bridge.

## Workload Runner

`run-incus-apk-rollback-upgrade-test.sh` builds portable Agent Harbor
binaries and real nFPM N/N+1 `.apk` packages for `agent-harbor-fs`, `agent-harbor-ai-tools`
and `agent-harbor`, plus a tiny `ah-apk-env-probe` nFPM `.apk` whose
post-install script records its environment so the proof captures apk's
scriptlet env-stripping behavior. It copies the prepared base snapshot to
a disposable Incus clone, starts the clone, waits for exec readiness,
validates that guest
`apk add --allow-untrusted --no-cache --quiet jq procps ca-certificates fuse3 tmux`
still succeeds with only the local file repo enabled, pushes the package
archive plus `guest-apk-rollback-upgrade-driver.sh`, and runs that driver
through `incus exec`.

The host passes the rollback environment expected by the guest driver.
The default Just target uses the unsupported-runner-protocol fault mode:

```text
AH_APK_ROLLBACK_UPGRADE_VERSION_N
AH_APK_ROLLBACK_UPGRADE_VERSION_N_PLUS_ONE
AH_APK_ROLLBACK_UPGRADE_FAULT_MODE=unsupported-runner-protocol
```

The post-takeover publication-failure Just target reuses the same prepared
Alpine base, real nFPM `.apk` packages, real `apk add --allow-untrusted`
transaction, and guest driver, but sets the Incus wrapper fault mode:

```text
AH_INCUS_APK_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication
```

The host forwards that mode to the guest as:

```text
AH_APK_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication
```

Inside the guest, the driver installs N with `apk add --allow-untrusted`,
starts the real daemon and a long-running N `ah agent record` runner,
records apk's stripping of `AH_DAEMON_UPGRADE_FAULT` and
`AH_DAEMON_ACTIVATION_FAULT` from maintainer scripts via the probe
package, and then takes the fault-mode-specific path.

In `unsupported-runner-protocol` mode the driver starts an N runner that
declares an unsupported protocol version and kills another N runner, which
leaves its live reference behind. It attempts the N+1
`apk add --allow-untrusted` upgrade and requires it to fail with the
successor's message about the live runner's reference, verifies that neither
reference was removed and the live runner was not ended, verifies current metadata remains on N, verifies the old runner
is still on N (daemon PID unchanged), starts a post-failure runner that
still resolves to N, ends only the unsupported runner, repairs
with `apk fix --reinstall` against a local N+1 repair repository,
verifies N+1 is activated and the killed runner's reference is gone, verifies a new runner resolves to N+1, and
proves cleanup refuses live old runners before succeeding after they
exit.

In `after-successor-before-publication` mode the driver pre-creates a real
activation-store `current` pointer publication fault (a blocking directory
at the `current` pointer pathname, where the new symlink must be renamed), attempts the N+1
`apk add --allow-untrusted` upgrade and requires it to fail after the
successor N+1 daemon has taken over but before the new `current` pointer
is published. The expected rollback state is generation N after the
failed transaction: current metadata still points at N, the original N
runner remains live, the daemon is restored to N from a new process
instead of leaving the failed N+1 process in charge, and a post-failure
runner resolves to N. The repair step is the same real
`apk fix --reinstall` path; after repair, current metadata advances to
N+1, the daemon hands off to N+1, a new runner resolves to N+1, and
cleanup refuses live old N runners before succeeding after they exit.
Guest evidence must include scriptlet logs that mention both successor
takeover and daemon rollback success.

The host pulls `/evidence`, validates guest `assertions.json`, writes a
host `assertions.json`, deletes the disposable clone before success, and
deletes the generated base and `ahapk*` network when the workload
created them. Failure output is compact and prints `evidence:` plus log
path and byte-size summaries. Missing Incus, missing package tools,
failed guest prerequisites, rollback assertion failures, or cleanup
failures return nonzero.

## Evidence

The before-adoption (unsupported runner) workload run creates:

```text
target/test-logs/incus-native-linux-apk-rollback-upgrade/<run-id>/
```

The post-takeover publication-failure workload run creates:

```text
target/test-logs/incus-native-linux-apk-post-takeover-rollback-upgrade/<run-id>/
```

The evidence includes host logs, package build logs, package inventory,
Incus command logs, pulled guest evidence, and host assertions. The host
`assertions.json` confirms `status=passed`, `package_manager_apk=true`,
the selected `rollback_fault_mode`, including
`rollback_fault_mode=unsupported-runner-protocol` for the before-adoption
target and `rollback_fault_mode=after-successor-before-publication` for
the post-takeover target, `old_runner_survived=true`,
`daemon_remains_on_n=true`,
`apk_scriptlet_preserved_ah_daemon_upgrade_fault=false`,
`apk_recorded_n_plus_one_after_fault=true`,
`post_failure_runner_on_n=true`, `repair_activated_n_plus_one=true`,
`new_runner_on_n_plus_one=true`, `cleanup_refused_live_old_runner=true`,
`cleanup_removed_old_after_runner_exit=true`,
`guest_assertions_passed=true`, `scriptlet_failure_evidence_recorded=true`,
`real_nfpm_apk_packages_built=true`, `no_simulator_shortcuts=true`,
`clone_deleted_before_success=true`,
`generated_base_deleted_or_external=true`, and
`generated_network_deleted_or_external=true`. In before-adoption mode the
host also confirms `daemon_pid_unchanged_after_fault=true`,
`unsupported_runner_live_reference_created=true`,
`unsupported_runner_refusal_reported=true`,
`unsupported_runner_ended_before_repair=true`,
`stale_runner_live_reference_created=true`,
`stale_runner_live_reference_kept_by_refused_upgrade=true`, and
`stale_runner_live_reference_removed_by_repair=true`. In
post-takeover mode the host confirms
`post_takeover_fault_restored_daemon_from_new_n_process=true` and
`post_takeover_fault_logs_reported_takeover_and_rollback_success=true`.
Guest evidence includes apk package-manager logs, the faulted `apk add`
status, the `apk-upgrade-fault.expected-error-lines.log` scriptlet
error-line evidence, the apk scriptlet environment probe outputs
(`apk-scriptlet-env-probe.env`, `apk-scriptlet-env-probe.fault`,
`apk-env-probe.status`), the
`unsupported-runner-live-reference-before-fault.json`,
`unsupported-runner-refusal.log`,
`stale-runner-live-reference-before-fault.json` and
`stale-runner-live-reference-removed.path` evidence when that mode is
selected, post-takeover daemon-rollback evidence when the
`after-successor-before-publication` mode is selected, the
`apk-repair-repository.txt` and `apk-fix-after-fault.*.log` repair
artifacts, current metadata snapshots, daemon PID snapshots, runner
manifests, `/proc/<pid>/exe` captures, live-reference snapshots, cleanup
refusal/success logs, and guest `assertions.json`.

## Non-Goals

This bounded slice does not implement Incus Pacman/Arch, Incus
`agent-harbor-ai-tools`, real-adapter sessions, VM package workloads,
macOS package workloads, Windows package workloads, Linux package
release-gate integration, AppImage auto-update, non-Docker
portable/AppImage platform coverage, broader package-manager/container/VM
rollback coverage, or full M6/M7 completion. It also does not claim that
`AH_DAEMON_UPGRADE_FAULT=before-adoption` or
`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication` can reach
apk maintainer scripts; the evidence demonstrates the opposite on the
tested Alpine edge / apk-tools version, which is why both proofs use
real activation-state-level faults rather than environment-driven ones.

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
