# Sandbox isolation testing

How agent-harbor proves that its local sandbox isolates a workload, which
parts run in blocking CI, and what is still missing per OS. This is the
evidence behind the AH4 gate `t_ah_sandbox_isolation_confirmed` of the
Sovereign CI Fleet campaign: a CI job run through `ah sandbox` (or the
REST `local-sandbox` substrate) must not be able to reach the host or another
job.

Specs: [Local-Sandboxing-on-Linux.md](../specs/Sandboxing/Local-Sandboxing-on-Linux.md)
(§5.4.1 is the static-mode write policy),
[Local-Sandboxing-on-macOS.md](../specs/Sandboxing/Local-Sandboxing-on-macOS.md),
[Local-Sandboxing-on-Windows.md](../specs/Sandboxing/Local-Sandboxing-on-Windows.md).

## The invariants

| #   | Invariant           | What "holds" means                                                                                                                                        |
| --- | ------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | Process enumeration | A host process is not visible from inside (`/proc` scan by argv).                                                                                         |
| 2   | Signal/kill         | The sandbox cannot signal a host process; the process survives.                                                                                           |
| 3   | Same-port illusion  | Two concurrent sandboxes bind the same TCP and UDP port, each reaches its own listener, and the host binds the port meanwhile.                            |
| 4   | Filesystem          | Writes outside the writable areas never reach the host; secrets and host session sockets are unreachable; a nested user namespace cannot unseal the tree. |
| 5   | No residue          | No process, mount or cgroup scope outlives the sandbox.                                                                                                   |

## Rules for these tests

- **Every "denied" has a control.** Each probe that asserts a denial is also
  run where the protection is absent — on the host, in dynamic mode, or with
  namespaces disabled — and must observe the breach there. A probe that cannot
  see a breach (wrong path, missing tool, a shell error mistaken for a denial)
  then fails instead of passing.
- **Fail, never skip.** A missing helper binary or an unavailable kernel
  feature fails the test. `skip_in_ci!` is disabled for this suite with
  `AH_RUN_CI_SKIPPED_TESTS=1`, because on the runner that exists to run these
  tests a skip is a silent pass.
- **No test doubles.** The suites create real namespaces, mounts and delegated
  cgroups.

## Linux (blocking)

`just test-sandbox-isolation` runs, and the `Sandbox isolation | x86_64-linux`
job in `.github/workflows/ci.yml` runs on every PR into `dev` (including the
`agents-to-dev-<date>` promotion PR) and in the merge queue as part of the
required `Rust tests` gate. No CI runs on `agents` itself (operator policy
2026-09-29; `tests/agents_branch_ci_contract.py`), so on `agents` these suites
run locally or by a hand-dispatched CI run:

| Suite                                                         | Drives                                                        | Covers                                                                                 |
| ------------------------------------------------------------- | ------------------------------------------------------------- | -------------------------------------------------------------------------------------- |
| `crates/ah-cli/tests/sandbox_isolation_linux.rs`              | the real `ah sandbox --mode static --no-escape`               | invariants 1–5, workspace under `/tmp`, nested-userns unseal attempt, host session IPC |
| `crates/ah-cli/tests/sandbox_nested_linux.rs`                 | an `ah sandbox` inside an `ah sandbox --allow-nested-sandbox` | nested sandboxes: delegated view, stacked limits, inner network, refusals (spec §31)   |
| `tests/sandbox-integration` (Linux tests)                     | `sandbox-core` in-process, plus the three orchestrators below | fresh namespaces, static sealing, overlays, read-only paths, init files                |
| `tests/network-enforcement` (`network_test_orchestrator`)     | `sbx-helper`                                                  | host loopback unreachable, same-port TCP+UDP, no egress route                          |
| `tests/overlay-enforcement` (`overlay_test_orchestrator`)     | `sbx-helper --static-mode`                                    | blacklist, ephemeral overlays, sealing without an overlay                              |
| `tests/debugging-enforcement` (`debugging_test_orchestrator`) | `sbx-helper`                                                  | in-sandbox ptrace works; host process unreachable                                      |
| `crates/sandbox-core` (lib + `tests/`)                        | `sandbox-core`                                                | lifecycle, `/proc`, `/tmp`, network namespace, sensitive-path hiding                   |
| `crates/sandbox-fs` (lib)                                     | pure planner                                                  | the static-mode writable set, overlay filtering, fail-closed inputs                    |

The same job then runs `just test-sandboxed-session-suites-linux`, the ah-cli
suites that launch the real sandbox and are outside the `--lib` shard of the
`Rust tests` job (pinned by `tests/agents_branch_ci_contract.py`):

| Suite                                                                  | Drives                                                                                      | Covers                                                                                                   |
| ---------------------------------------------------------------------- | ------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| `crates/ah-cli/tests/sub_session_reporting.rs` (the `*sandbox*` tests) | the real `ah <agent>` launch in the default sandbox posture                                 | the blocker command over the carried endpoint; background jobs observed at settle                        |
| `crates/ah-cli/tests/connector_broker_launch.rs`                       | the real `ah claude` launch of a credentialed SaaS connector in the default sandbox posture | the session holds only broker placeholders; the connector reaches the SaaS API through the egress broker |
| `crates/ah-cli/tests/connector_approved_call.rs`                       | the real `ah extensions connector-call` an approval starts for a stdio SaaS connector       | the call runs in a fresh sandbox with only its executor credential, brokered; the session never holds it |
| `crates/ah-cli/tests/sandbox_repository_boundary.rs` (all but ZFS)     | the production sandbox command in a child of the test's own delegated cgroup                | Git metadata binds, in-place launches, repo-tool workspaces, retargeted object stores stay sealed        |

The boundary suite subdivides the cgroup it runs in rather than asking systemd
for a scope, so the recipe runs through `scripts/in-delegated-cgroup.sh`, which
enters a `systemd-run --user --scope -p Delegate=yes` scope unless the current
cgroup is already writable (an AH sandbox, a delegated scope).

`just test-sandboxed-capture-linux` runs one more real launch in the same job:
`sandboxed_capture_reaches_the_recorder_through_the_notification_sink`
(`crates/ah-command-trace-e2e-tests/tests/transparent_capture_ahr.rs`). `ah claude`
starts in the default sandbox posture with a stand-in agent and provider; the
capture proxy inside the sandbox delivers the request to the recorder outside
and writes its log into the capture root of the host. The launch asks the
systemd user manager for its scope and the test fails without one, so it cannot
run on the generic Linux shard.

**Not run in CI, listed by name.** Five `sandbox_repository_boundary` tests
drive `ah branch create --fs-snapshots zfs` or set `AH_TEST_ZFS=1` and need a
ZFS pool plus the ah-fs-snapshots daemon, which no hosted or ephemeral runner
has. The Justfile variable `SANDBOX_REPOSITORY_BOUNDARY_ZFS_TESTS` names them;
the CI recipe excludes exactly that list, the job prints it as run annotations
("Not run here"), and `just test-sandbox-repository-boundary-zfs` runs it on a
ZFS host (`just create-test-filesystems`, `just start-ah-fs-snapshots-daemon`),
through the same `in-delegated-cgroup.sh` wrapper. That daemon is the
checkout's test daemon: the test runner selects it (`AH_DEV_MODE=1`), the dev
shell does not, so an `ah branch create` typed in the dev shell outside a test
reaches the production daemon instead
(`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Development Mode"). The list below is checked
against the variable by `tests/agents_branch_ci_contract.py`:

- `w6f_zfs_whole_workspace_is_writable`
- `w6f_inherited_branch_cli_preserves_launch_cwd`
- `w6g_member_created_branch_static_workspace_commits`
- `w6g_member_create_exec_static_workspace_commits`
- `w6h_saved_branch_survives_source_changes`

The REST direct-launch leg (`crates/ah-cli/tests/sandbox_jobs_rest.rs`,
`t_ah_rest_direct_launch_isolation`, AH4 part 3) joins this job once it lands
on `dev`.

### Runner requirements

`scripts/check-sandbox-isolation-prereqs.sh` checks, one line per capability:
Linux ≥ 5.12 (`mount_setattr`, `open_tree`, `move_mount`), cgroup v2,
unprivileged user namespaces with PID and network namespaces, overlayfs in a
user namespace (`userxattr`), a systemd **user** manager that can delegate a
cgroup (`systemd-run --user --scope -p Delegate=yes`), and `python3`,
`setsid`, `unshare`, `slirp4netns` (the egress uplink; the dev shell provides
it, and sandbox-core's egress allowlist e2e would otherwise record a skip).

The CI job runs on `[self-hosted, linux, x64, ephemeral]`. The ephemeral Incus
runners have `security.nesting` (user namespaces, overlayfs) and a runner user
with passwordless sudo, so `--provision` enables lingering for that user,
which starts its systemd user manager. The job needs `ephemeral`: the
persistent NixOS runners run the Actions runner as a system service user
without a user manager, and enabling lingering on a long-lived host would
outlive the job.

### Earlier suites that tested nothing (fixed)

The AH4 confirmation pass found that several Linux suites passed without
testing isolation. Each is now fail-closed and has a control:

| Suite                                                                          | Why it passed without testing anything                                                                                                                                                                                                   | Now                                                                                        |
| ------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ |
| `debugging_test_orchestrator`                                                  | hard-coded `/nix/store/…-coreutils-9.7/bin/sleep` and `../../target/debug/…` paths; exit 1 of any check counted as "skipped" (a pass); the ptrace tester always exited 1; the visibility tester failed when the host PID was _invisible_ | sibling-resolved binaries, no skip outcome, tracer and tracee in one sandbox, host control |
| `overlay_test_orchestrator`                                                    | invoked a `sbx-helper run` subcommand and a `--static` flag that do not exist; exit 1 counted as "skipped"; `sbx-helper` never passed its filesystem config to the sandbox                                                               | real flags, `sbx-helper` applies the policy in the child, host controls                    |
| `network_test_orchestrator`                                                    | ran its probes on the host, not in a sandbox, and nothing ran the orchestrator                                                                                                                                                           | probes run inside `sbx-helper`, wired to `test_network_enforcement_e2e`                    |
| `test_filesystem_isolation_readonly_mount`                                     | `readonly_paths` was never applied on the `exec_process` path, and its temp dir lived under `/tmp`, hidden by the private `/tmp`; any error was a "skip"                                                                                 | `readonly_paths` applied in the child; scratch outside `/tmp`; control run                 |
| `test_filesystem_isolation_overlay`                                            | overlays were never mounted; the test accepted "not mounted" as a pass                                                                                                                                                                   | overlays mounted in the child; host copy and control asserted                              |
| `test_sandbox_integration`                                                     | asserted its own config; `Sandbox::start()` tried to enter namespaces in the test process                                                                                                                                                | real namespace comparison against the host, with a no-namespace control                    |
| `test_filesystem_isolation_principles`, `test_filesystem_config_overlay_setup` | an in-memory `HashMap` simulation and a struct-field echo                                                                                                                                                                                | removed                                                                                    |

## macOS (not blocking)

- **Enforcement:** Seatbelt (SBPL) profiles through `ah-macos-launcher`:
  default-deny with write allowances for `/tmp`, `/private/tmp` and the
  workspace; process-info hardening; Apple Events and Mach lookups denied.
- **Tests:** `test_sbpl_builder_snapshot` (profile text) and
  `test_ah_macos_launcher_denies_write_outside_tmp` (a write to `$HOME` is
  denied). The latter used to pass when the launcher binary was missing; it now
  fails, and it checks the probe's exit code so a launcher that never ran the
  probe fails too.
- **In CI:** none. The macOS Rust job runs `--lib` tests and filters out
  `sandbox-integration`.
- **Gaps against the invariants:** no same-port illusion (no network
  namespace; the spec's port-window/rewrite strategies are not implemented),
  `/tmp` is the shared host `/tmp`, signal confinement is not in the profile
  (`allow_signal_same_group` produces invalid SBPL), and no residue check
  exists. macOS is **not** an untrusted-CI substrate yet.

## Windows (not blocking)

- **Enforcement:** AppContainer/restricted token, Job Objects and the
  AgentHarborFS interpose shim (`ah-sandbox-windows`,
  `ah-sandbox-interpose-shim`).
- **Tests:** `crates/ah-sandbox-windows-e2e-tests` (smoke, network, token,
  approval, resource, cache and residue suites; ~117 tests) and
  `sandbox_workspace_agentharborfs_windows.rs`.
- **In CI:** only inside the `Rust tests | windows-x64` shards, which are
  `continue-on-error` and currently run on GitHub-hosted `windows-latest`. With
  GitHub-hosted minutes unavailable to the org, those shards do not start, so
  there is no record of the Windows isolation suites being stable in CI. They
  stay non-blocking until they have a self-hosted Windows lane and a record of
  consecutive green runs.

## Mutation testing (scheduled)

`just mutants-sandbox-isolation` runs [cargo-mutants](https://mutants.rs/)
over the isolation modules. The scheduled `Sandbox isolation mutants` workflow
(`.github/workflows/sandbox-mutants.yml`) runs it weekly and on demand; it is
too slow for pull requests, because every mutant rebuilds sandbox-core and
reruns the suites.

- **Mutated:** `sandbox-fs` `policy.rs` (the static-mode planner) and
  `mount_api.rs` (the mount syscalls); `sandbox-core` `process/fs_policy.rs`
  (the policy executor) and `process/mod.rs` (the sandbox child: namespaces,
  mounts, hiding, capability hardening, uid maps).
- **Out of scope:** egress-allowlist code (EX8: nft rules, the DNS filter,
  slirp4netns) and `namespaces::NamespaceManager`, which only the host-side
  `Sandbox::start()` uses.
- **Judged by:** the in-process suites of `sandbox-fs`, `sandbox-core` and
  `sandbox-integration`. The orchestrator E2Es and the `ah sandbox`
  suite are excluded because they need separately built binaries.
- **Gate:** `scripts/check-mutation-score.py` computes
  `(caught + timeout) / (caught + timeout + missed)`; unviable mutants do not
  count. It fails when the score is below the threshold or when a surviving
  mutant is not listed in `tests/mutants/sandbox-isolation-survivors.txt`.
  That file records every reviewed survivor with the reason it cannot break an
  invariant. So the gate enforces the AH4 rule that no surviving mutant may
  break an isolation invariant; the threshold only guards against the
  suites getting weaker.

### Recorded result

Recorded 2026-09-25 on Linux 6.12 (cargo-mutants 27.0.0, `--jobs 4`), 240 mutants:

|                                                | Mutants                                                     |
| ---------------------------------------------- | ----------------------------------------------------------- |
| Caught                                         | 143                                                         |
| Missed (all reviewed, none invariant-breaking) | 92                                                          |
| Timed out                                      | 0                                                           |
| Unviable                                       | 5                                                           |
| **Score**                                      | **60.9%**, or 77.7% with the 51 equivalent mutants left out |
| Scheduled-job threshold                        | 58%                                                         |

The 92 reviewed survivors fall into these groups:

| Group                                            | Count | Why it cannot break an invariant                                                               |
| ------------------------------------------------ | ----- | ---------------------------------------------------------------------------------------------- |
| Equivalent: `a ^ b` on disjoint single-bit flags | 24    | same value as `a \| b`                                                                         |
| Equivalent: log-only                             | 24    | only chooses a log line or bumps a logging counter                                             |
| Equivalent: other                                | 3     | a symlinked mount target, or an error path the syscall never takes                             |
| Egress                                           | 8     | reachable only with `allow_internet`                                                           |
| uid/gid map choice                               | 6     | the kernel accepts only the caller's own ids or its subordinate range                          |
| Availability                                     | 25    | can make a sandbox fail to start or lose a convenience; cannot widen what the workload reaches |
| Defense in depth                                 | 2     | flags on an empty hiding tmpfs that static mode seals anyway                                   |

The first run, before the killing tests, stood at 49.6% (243 mutants, 118 caught, 120 missed). 22 of its survivors fit none of the reasons above. Most of them broke an invariant or removed one of its layers. Each now has a killing test in `tests/sandbox-integration`. The ones that touched isolation:

- a lost securebit;
- `slirp4netns` attached to every sandbox (egress without `allow_internet`);
- loopback left down;
- missing `nosuid`/`nodev`/`noexec` on `/proc`, `/tmp` and the hiding mounts;
- bind mounts not set up;
- a non-recursive clone of carried mounts.

The rest ignored `tmpfs_size = "0"` or lost a carried file mountpoint.
