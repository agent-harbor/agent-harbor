# Package Test Log Hygiene Test Design

## Goal

Add a Linux-verifiable gate for the completed uninterrupted-upgrade package
and prepared-guest test harness slices that prevents verbose inline logs from
returning to host output. The gate closes the M6 checklist item for per-test
log files and concise failure summaries without claiming the full host-side
package harness, remaining Incus package workloads, VM restore executors,
macOS, Windows, AppImage auto-update, or full release gates.

The gate is intentionally about evidence hygiene, not package behavior. It
does not rerun slow package matrices, Docker base-image builds, AppImage
bundling, Incus lifecycle tests, or slow package-manager upgrade workloads.

## Scope

The source-contract check covers the Just-facing package/prepared test
entrypoints that represent completed Linux-verifiable slices:

- Native Linux package upgrade, rollback, post-takeover rollback, matrix,
  prepared-matrix, base-image, Incus DEB upgrade/rollback workload,
  Incus DEB post-takeover rollback workload, Incus RPM upgrade workload,
  Incus RPM rollback workload, Incus RPM post-takeover rollback workload,
  Incus APK upgrade workload, Incus APK rollback workload, Incus APK
  post-takeover rollback workload, Incus Pacman upgrade workload, Incus
  Pacman before-adoption rollback workload, and evidence-gate entrypoints
  under `tests/native-linux-package-upgrade/`.
- Portable tarball and portable/AppImage evidence-gate entrypoints under
  `tests/portable-linux-upgrade/`.
- AppImage upgrade and rollback entrypoints under
  `tests/appimage-linux-upgrade/`.
- Prepared guest lease, lease-maintenance, capability, Docker lifecycle, Incus
  lifecycle, and Incus snapshot recipe entrypoints.
- The Linux package-activation coverage gate.
- The top-level package activation release-gate policy checker.

Helper CLIs such as `with-prepared-guest-lease.sh` and
`prepared-guest-lease-maintenance.sh` are not standalone per-test harnesses;
they are exercised through their Just-facing tests and are expected to write
action-level machine-readable evidence inside the caller's evidence directory.

## Source Contract

For every scoped harness entrypoint, the gate validates the script with
`bash -n` and then extracts a structured source contract:

- A unique evidence directory is rooted at
  `target/test-logs/<test-name>/<run-id>`.
- The `<test-name>` evidence namespace is not reused by another scoped
  entrypoint.
- The run id is generated from UTC time plus the current PID, or is an explicit
  test-only override that falls back to that shape.
- A failure trap or equivalent `on_exit` path is installed.
- Failure output prints an `evidence:` line.
- Prepared matrix wrapper failures also print `failed_step:` and
  `failed_log: <path> (<bytes> bytes)` so host output identifies whether the
  failure happened while preparing base images, validating them, or running the
  nested matrix.
- Failure output reports log paths with byte sizes using `find ... -printf` or
  explicit `wc -c` size reporting.
- Successful output is compact: a pass/prepared line plus an `evidence:` line,
  with optional summary/env-file pointers instead of log contents.
- Machine-readable evidence is produced by the entrypoint or its paired guest
  driver: `assertions.json`, `*-summary.json`, `images.json`,
  `prepare-record.json`, `validation-summary.json`, or action JSON/JSONL files
  as appropriate for that slice.

This is stricter than checking for a few literal strings. The validator records
one contract object per script, verifies path/run-id shape, classifies success
and failure reporting, checks paired guest drivers where host scripts delegate
assertion JSON to a guest, and writes a JSON summary of the source analysis.

## Runtime Fixture Contract

The gate creates controlled passing and failing fixture harnesses in its own
temporary evidence directory and validates observed behavior:

- Passing output is short and includes the evidence path.
- Failing output includes the evidence path and log file sizes.
- Failing output does not dump full log contents inline.
- The evidence directory contains full logs and both JSON assertion and summary
  files.

The fixture intentionally writes a high-entropy large log line that would make
an inline dump obvious. The gate fails if that marker appears in captured
stdout or stderr.

## Real Lightweight Targets

The gate also runs real lightweight targets and validates their observed
output and artifacts:

- `just test-linux-package-activation-gate-self-test`
- `just test-prepared-guest-lease-maintenance`
- `just test-package-activation-release-gate-self-test`
- `just test-native-linux-package-prepared-matrix-evidence-export`
- `just test-native-linux-package-raw-matrix-evidence-export`
- `just test-native-linux-package-post-takeover-rollback-evidence-gate-self-test`

For each target, the gate captures stdout/stderr into its own logs, parses the
reported `evidence:` directory, checks output line and byte limits, and verifies
the expected machine-readable evidence file exists and reports `passed`.
For the package activation release-gate self-test, this includes the standard
coverage fail-closed logs for missing/failing rollback and missing/failing
post-takeover publication-failure rollback evidence.

These targets are deliberately lightweight. The gate must not run the native
package matrix, rollback matrix, package-manager post-takeover rollback
proofs, AI-tools package-manager post-takeover rollback proofs, Docker
base-image builders, AppImage bundler, Incus lifecycle proof, Incus DEB
package workloads including `test-incus-native-linux-deb-post-takeover-rollback-upgrade`,
Incus RPM package workloads including `test-incus-native-linux-rpm-upgrade`,
`test-incus-native-linux-rpm-rollback-upgrade`, and
`test-incus-native-linux-rpm-post-takeover-rollback-upgrade`, Incus APK
package workloads including `test-incus-apk-package-base`,
`test-incus-native-linux-apk-upgrade`,
`test-incus-native-linux-apk-rollback-upgrade`, and
`test-incus-native-linux-apk-post-takeover-rollback-upgrade`, Incus
Pacman package workloads including `test-incus-pacman-package-base`,
`test-incus-native-linux-pacman-upgrade`,
`test-incus-native-linux-pacman-rollback-upgrade`, and
`test-incus-native-linux-pacman-post-takeover-rollback-upgrade`, or slow
evidence-bundle producers.

The prepared-matrix evidence-export self-test uses explicit wrapper self-test
environment variables to replace only the prepare, validate, and matrix
producer commands with local fixture commands. Those command overrides are
ignored unless the matching wrapper self-test flag is set. The self-test also
uses the wrappers' side-effect-free `--print-command-plan` mode with bogus
leaked override variables and no self-test flag to prove normal execution still
selects the real Docker base-image and package-matrix scripts. It then runs
both prepared upgrade and prepared rollback wrappers, verifies successful
summary JSON includes nested prepare, validation, and matrix evidence
directories, and verifies failing runs report the failed step and failed log
without dumping fixture log contents inline.

The raw-matrix evidence-export self-test uses explicit matrix self-test
environment variables to replace only the per-target `just <target>` command
with a local fixture command. Those overrides are ignored unless the matching
raw matrix self-test flag is set. The self-test uses side-effect-free
`--print-command-plan` checks to prove leaked overrides are ignored during
normal command selection, then verifies both raw upgrade and raw rollback
matrix summaries and compact failed-target evidence output.

## Evidence

`just test-package-test-log-hygiene` writes:

- `host.log` with gate progress.
- `source-contracts.json` with one record per scoped harness entrypoint.
- Fixture stdout/stderr logs and fixture evidence directories.
- Real-target stdout/stderr logs.
- `assertions.json` summarizing fixture, source, and real-target checks.

On success, host output stays compact:

```text
package_test_log_hygiene passed
evidence: target/test-logs/package-test-log-hygiene/<run-id>
real_targets: test-linux-package-activation-gate-self-test,test-prepared-guest-lease-maintenance,test-package-activation-release-gate-self-test,test-native-linux-package-prepared-matrix-evidence-export,test-native-linux-package-raw-matrix-evidence-export,test-native-linux-package-post-takeover-rollback-evidence-gate-self-test
```

On failure, the gate prints the evidence directory plus file paths and byte
sizes. Full logs remain in evidence files.

## Non-Goals

This gate does not claim:

- Full host-side package-upgrade harness completion.
- Remaining Incus package-manager workloads beyond the completed DEB/apt
  upgrade, before-adoption rollback, post-takeover rollback, RPM/dnf upgrade,
  RPM/dnf before-adoption rollback, RPM/dnf post-takeover rollback,
  APK/apk upgrade, APK/apk before-adoption rollback, APK/apk
  post-takeover rollback, Pacman/Arch upgrade, and Pacman/Arch
  before-adoption rollback slices.
- QEMU/libvirt VM package workloads or restore executors.
- macOS or Windows package workloads.
- AppImage auto-update behavior.
- Non-Docker portable/AppImage platform coverage.
- Broader package-manager/container/VM rollback fault-injection coverage.
- Full M6 or M7 release-gate orchestration.
