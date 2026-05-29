<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words ahapk prereq procps scriptlet scriptlets SHLVL
-->

# Incus APK Rollback Upgrade Test Design

## Scope

This test is the next Linux-verifiable M6 Incus package-manager workload
proof. It is scoped to the Alpine APK/apk before-adoption rollback path and
proves one Linux-verifiable fault point:

- `stale-runner-live-reference`, where the N+1 package post-upgrade
  activation fails before the successor daemon takes over because a stale
  dead-pid runner live reference blocks adoption.

It does **not** cover the post-takeover publication-failure mode; that is
tracked as a separate Incus APK slice.

The proof uses real version N and N+1 `.apk` packages for
`agent-harbor-fs` and `agent-harbor-cli` built from the production nFPM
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

Because apk strips `AH_DAEMON_UPGRADE_FAULT`, the proof does not use an
environment fault as the effective trigger. The guest driver intentionally
sets `AH_DAEMON_UPGRADE_FAULT=before-adoption` on the failing `apk add`
command line, records that apk strips it, and uses an
activation-state-level fault instead: a stale dead-pid runner live
reference under `/var/lib/agent-harbor/live-references/`.

The Incus APK rollback proof therefore uses the same Docker-driver
`stale-runner-live-reference` mode and the same
`guest-apk-rollback-upgrade-driver.sh` without modification. The host
runner only accepts `stale-runner-live-reference` and rejects any other
fault mode.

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
builds an unsigned local repo with host `apk index --rewrite-arch x86_64`,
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
binaries and real nFPM N/N+1 `.apk` packages for `agent-harbor-fs` and
`agent-harbor-cli`, plus a tiny `ah-apk-env-probe` nFPM `.apk` whose
post-install script records its environment so the proof captures apk's
scriptlet env-stripping behavior. It copies the prepared base snapshot to
a disposable Incus clone, starts the clone, waits for exec readiness,
validates that guest
`apk add --allow-untrusted --no-cache --quiet jq procps ca-certificates fuse3 tmux`
still succeeds with only the local file repo enabled, pushes the package
archive plus `guest-apk-rollback-upgrade-driver.sh`, and runs that driver
through `incus exec`.

The host passes the rollback environment expected by the guest driver.
The default Just target keeps the stale-runner-live-reference fault mode:

```text
AH_APK_ROLLBACK_UPGRADE_VERSION_N
AH_APK_ROLLBACK_UPGRADE_VERSION_N_PLUS_ONE
AH_APK_ROLLBACK_UPGRADE_FAULT_MODE=stale-runner-live-reference
```

Inside the guest, the driver installs N with `apk add --allow-untrusted`,
starts the real daemon and a long-running N `ah agent record` runner,
records apk's stripping of `AH_DAEMON_UPGRADE_FAULT` and
`AH_DAEMON_ACTIVATION_FAULT` from maintainer scripts via the probe
package, creates a stale dead-pid runner live reference from a real
killed N runner, attempts the N+1 `apk add --allow-untrusted` upgrade and
requires it to fail because the successor activation step refuses to
adopt while the stale reference exists, verifies current metadata remains
on N, verifies the old runner is still on N, starts a post-failure runner
that still resolves to N, clears only the induced stale reference,
repairs with `apk fix --reinstall` against a local N+1 repair repository,
verifies N+1 is activated, verifies a new runner resolves to N+1, and
proves cleanup refuses live old runners before succeeding after they
exit.

The host pulls `/evidence`, validates guest `assertions.json`, writes a
host `assertions.json`, deletes the disposable clone before success, and
deletes the generated base and `ahapk*` network when the workload
created them. Failure output is compact and prints `evidence:` plus log
path and byte-size summaries. Missing Incus, missing package tools,
failed guest prerequisites, rollback assertion failures, or cleanup
failures return nonzero.

## Evidence

The before-adoption (stale runner) workload run creates:

```text
target/test-logs/incus-native-linux-apk-rollback-upgrade/<run-id>/
```

The evidence includes host logs, package build logs, package inventory,
Incus command logs, pulled guest evidence, and host assertions. The host
`assertions.json` confirms `status=passed`, `package_manager_apk=true`,
`rollback_fault_mode=stale-runner-live-reference`,
`old_runner_survived=true`, `daemon_remains_on_n=true`,
`daemon_pid_unchanged_after_fault=true`,
`stale_runner_live_reference_created=true`,
`stale_runner_live_reference_cleared_before_repair=true`,
`apk_scriptlet_preserved_ah_daemon_upgrade_fault=false`,
`apk_recorded_n_plus_one_after_fault=true`,
`post_failure_runner_on_n=true`, `repair_activated_n_plus_one=true`,
`new_runner_on_n_plus_one=true`, `cleanup_refused_live_old_runner=true`,
`cleanup_removed_old_after_runner_exit=true`,
`guest_assertions_passed=true`, `scriptlet_failure_evidence_recorded=true`,
`real_nfpm_apk_packages_built=true`, `no_simulator_shortcuts=true`,
`clone_deleted_before_success=true`,
`generated_base_deleted_or_external=true`, and
`generated_network_deleted_or_external=true`. Guest evidence includes apk
package-manager logs, the faulted `apk add` status, the
`apk-upgrade-fault.expected-error-lines.log` scriptlet error-line
evidence, the apk scriptlet environment probe outputs
(`apk-scriptlet-env-probe.env`, `apk-scriptlet-env-probe.fault`,
`apk-env-probe.status`), the
`stale-runner-live-reference-before-fault.json` and
`stale-runner-live-reference-cleared.json` evidence, the
`apk-repair-repository.txt` and `apk-fix-after-fault.*.log` repair
artifacts, current metadata snapshots, daemon PID snapshots, runner
manifests, `/proc/<pid>/exe` captures, live-reference snapshots, cleanup
refusal/success logs, and guest `assertions.json`.

## Non-Goals

This bounded slice does not implement Incus APK/apk post-takeover
publication-failure rollback (tracked as a separate slice), Incus
Pacman/Arch, Incus `agent-harbor-ai-tools`, real-adapter sessions, VM
package workloads, macOS package workloads, Windows package workloads,
Linux package release-gate integration, AppImage auto-update, non-Docker
portable/AppImage platform coverage, broader package-manager/container/VM
rollback coverage, or full M6/M7 completion. It also does not claim that
`AH_DAEMON_UPGRADE_FAULT=before-adoption` can reach apk maintainer
scripts; the evidence demonstrates the opposite on the tested Alpine
edge / apk-tools version.
