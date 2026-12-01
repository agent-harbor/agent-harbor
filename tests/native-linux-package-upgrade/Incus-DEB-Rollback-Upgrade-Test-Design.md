<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words ahdeb dpkg nFPM netplan prereqs
-->

# Incus DEB Rollback Upgrade Test Design

## Scope

This test is the second real Incus package-manager workload proof for the M6
installed-version activation campaign. It is scoped to the core DEB/apt
rollback path and proves two Linux-verifiable fault points:

- `before-adoption`, where the successor daemon fails before current metadata
  is published.
- `after-successor-before-publication`, where the successor daemon has already
  taken over and then fails before current metadata is published.

The proof uses real version N and N+1 `.deb` packages for
`agent-harbor-fs`, `agent-harbor-ai-tools` and `agent-harbor` built from the production nFPM
manifests. The Incus guest installs, fault-injects, and repairs those
packages with real `apt` and `dpkg`, runs the real daemon and real
`ah agent record` runner processes, and reuses the existing
`guest-deb-rollback-upgrade-driver.sh` semantics from the Docker DEB rollback
proof. No LLM server is needed for this slice.

## Prepared Base Snapshot

The workload reuses the prepared Ubuntu Incus DEB base recipe from
`test-incus-deb-package-base`. That recipe is documented in
`Incus-DEB-Upgrade-Test-Design.md` and writes evidence under:

```text
target/test-logs/incus-deb-package-base/<run-id>/
```

The recipe creates generated `ah-incus-deb-base-*` and
`ah-incus-deb-clone-*` instances plus a generated `ahdeb*` Incus bridge,
validates Ubuntu 24.04 and apt prerequisites, creates a base snapshot, writes
`env.sh`, and can preserve the base in keep mode for a workload runner. The
rollback workload accepts an externally supplied `AH_INCUS_DEB_BASE_ENV_FILE`
(under the base's exclusive lease, as
[Incus-DEB-Upgrade-Test-Design.md](Incus-DEB-Upgrade-Test-Design.md#prepared-base-snapshot)
states) or calls `prepare-incus-deb-package-base.sh --keep` and owns cleanup of the
generated base and bridge.

## Workload Runner

`run-incus-deb-rollback-upgrade-test.sh` builds portable Agent Harbor binaries
and real nFPM N/N+1 `.deb` packages for `agent-harbor-fs`, `agent-harbor-ai-tools`
and `agent-harbor`. It copies the prepared base snapshot to a disposable Incus
clone, starts the clone, waits for exec and network readiness, pushes the
package archive plus `guest-deb-rollback-upgrade-driver.sh`, and runs that
driver through `incus exec`.

The host passes the same rollback environment used by the Docker target. The
default Just target keeps the original before-adoption mode:

```text
AH_DEB_ROLLBACK_UPGRADE_VERSION_N
AH_DEB_ROLLBACK_UPGRADE_VERSION_N_PLUS_ONE
AH_DEB_ROLLBACK_UPGRADE_FAULT_MODE=before-adoption
```

Inside the guest, the driver installs N, starts the real daemon and a long
running N `ah agent record` runner, injects
`AH_DAEMON_UPGRADE_FAULT=before-adoption` into the N+1 apt upgrade attempt,
requires the apt/dpkg transaction to fail, verifies current metadata remains
on N, starts a post-failure runner that still resolves to N, repairs the
package configuration with `dpkg --configure -a` and `apt-get install -f`,
verifies N+1 is activated, verifies a new runner resolves to N+1, and proves
cleanup refuses live old runners before succeeding after they exit.

The post-takeover publication-failure Just target reuses the same prepared
Ubuntu base, real nFPM `.deb` packages, real `apt`/`dpkg` transaction, and
guest driver, but sets the Incus wrapper fault mode:

```text
AH_INCUS_DEB_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication
```

The host forwards that mode to the guest as:

```text
AH_DEB_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication
```

The guest injects
`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication` into the N+1
apt upgrade attempt. That fault fires after the successor N+1 daemon takes
over but before current metadata publication succeeds. The expected rollback
state is generation N after the failed transaction: current metadata still
points at N, the original N runner remains live, the daemon is restored to N
from a new process instead of leaving the failed N+1 process in charge, and a
post-failure runner resolves to N. The repair step is the same real
`dpkg --configure -a` plus `apt-get install -f` path; after repair, current
metadata advances to N+1, the daemon hands off to N+1, a new runner resolves
to N+1, and cleanup refuses live old N runners before succeeding after they
exit. Guest evidence must include post-takeover logs that mention both
successor takeover and daemon rollback success.

The host pulls `/evidence`, validates guest `assertions.json`, writes a host
`assertions.json`, deletes the disposable clone before success, and deletes
the generated base and network when the workload created them. Failure output
is compact and prints `evidence:` plus log path and byte-size summaries.
Missing Incus, missing package tools, failed guest prerequisites, rollback
assertion failures, or cleanup failures return nonzero.

## Evidence

The before-adoption workload run creates:

```text
target/test-logs/incus-native-linux-deb-rollback-upgrade/<run-id>/
```

The post-takeover publication-failure workload run creates:

```text
target/test-logs/incus-native-linux-deb-post-takeover-rollback-upgrade/<run-id>/
```

The evidence includes host logs, package build logs, package inventory, Incus
command logs, pulled guest evidence, and host assertions. The host
`assertions.json` confirms `status=passed`, `package_manager=apt`,
the selected `rollback_fault_mode`, including
`rollback_fault_mode=before-adoption` for the before-adoption target and
`rollback_fault_mode=after-successor-before-publication` for the
post-takeover target, old runner survival, post-failure runner root N, repair
activation of N+1, new runner root N+1, cleanup
refusal/success, pulled guest evidence, clone deletion before success, package
cleanup, and generated base/network cleanup. In before-adoption mode the host
also confirms `daemon_pid_unchanged_after_fault=true`. In post-takeover mode
the host confirms
`post_takeover_fault_restored_daemon_from_new_n_process=true` and
`post_takeover_fault_logs_reported_takeover_and_rollback_success=true`. Guest
evidence includes apt/dpkg logs, the faulted apt status, `dpkg --audit`
before and after repair, current metadata snapshots, daemon PID snapshots,
runner manifests, `/proc/<pid>/exe` captures, live-reference snapshots,
cleanup refusal/success logs, post-takeover rollback error-line evidence when
that mode is selected, and guest `assertions.json`.

## Non-Goals

This bounded slice does not implement Incus RPM/dnf, APK/apk, Pacman/Arch,
Incus `agent-harbor-ai-tools`, real-adapter sessions, VM package workloads,
macOS package workloads, Windows package workloads, Linux package release-gate
integration, AppImage auto-update, non-Docker portable/AppImage platform
coverage, broader package-manager/container/VM rollback coverage, or full
M6/M7 completion.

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
