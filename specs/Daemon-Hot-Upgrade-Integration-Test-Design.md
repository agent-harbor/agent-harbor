<!-- cspell:words AHR ACP AppImage Cellar deconfigure dpkg FSKit Homebrew Incus LaunchDaemon NSIS pacman Piper PTY qcow SSE WebUI WinFsp WinFSP ggml preremove -->

# Daemon Hot Upgrade Integration Test Design

## Purpose

The hot-upgrade test suite must prove the production claim:

An Agent Harbor package upgrade can activate a new daemon and runtime payload
while multiple long-running third-party agent sessions continue running, keep
their terminal/session state, and reconnect to the upgraded daemon without
event loss. New sessions must start from the newly activated payload.

The tests follow the existing unified E2E principle: the LLM server is the only
mocked component. The daemon, CLI, session runners, recorder, task manager
wire protocol, filesystem isolation, package activation logic, and installer
hook behavior run as production code or through package-faithful local
simulators.

## Related Specs

The daemon handoff architecture is specified in
[Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md). Package payload layout and
component upgrade stance are specified in
[Packaging.md](Packaging.md#packaged-component-upgrade-stance). This document
defines the production-like tests that prove those two specifications match the
packaged behavior.

## Non-Negotiable Test Rules

- No ignored tests, new graceful skips, weakened assertions, or substring-only
  evidence for the hot-upgrade guarantee.
- Missing required binaries in an enabled test profile are test failures.
- Each test writes a unique log/evidence directory and prints only the path on
  failure.
- All upgrade tests must run after the ordinary suite is green. The first
  milestone for this initiative is restoring the full test suite after the
  Windows/macOS packaging merge.
- The test harness may fake only the LLM provider. Package managers and service
  managers may be represented by local simulators only when the simulator
  executes the same scripts, file moves, locking checks, and process lifecycle
  decisions the real package path uses.
- Linux package-manager release gates run in Docker or Incus containers using
  the real package manager for the target distro. macOS and Windows package
  release gates run in VMs or dedicated disposable hosts because their
  installer, service-manager, and file-lock behavior is platform-specific.

## Architecture Under Test

The current daemon and session ownership split drives the test shape:

- `ah server start --no-access-point-loop` binds `control_sock`, `acp_sock`, `task_manager_sock`, hosts
  REST, writes `server.pid`, and owns daemon accept loops.
- `RecordingAggregator` accepts producer connections on `task_manager_sock`,
  handles `RegisterSession { last_event_seq }`, accepts `SessionEventSeq`, and
  writes `events.ahr`.
- `DaemonSessionClient` already retries and replays sequenced events after a
  daemon restart.
- `GenericLocalTaskManager` prepares sessions and accepts runner/recorder
  connections, but local task manager sockets still use the older session-id
  opening frame for non-daemon launches.
- `SessionLauncher` spawns prepared sessions inside a multiplexer pane, then
  calls `register_external_session`.
- `ah agent record` and `PassthroughRecorder` own the PTY, input injection,
  follower socket, and session backlog for a running session.
- `AcpAgentSession` is safe only when it is nested inside a runner or has an
  equivalent runner process. Direct daemon-owned ACP sessions are not a valid
  hot-upgrade target until wrapped.

The core assertion is therefore not "move an agent process from daemon A to
daemon B." The assertion is "the runner remains alive, pins its versioned
payload, reconnects to daemon B, and daemon B reconstructs coordination state."

## Test Harness Shape

### Process Topology

A representative hot-upgrade test starts:

1. A scenario-driven `llm-api-proxy` mock server.
2. Version N activation store with real `ah`, `llm-api-proxy`, `ah-lib`, helpers,
   bundled agents, and platform resources.
3. Daemon generation N through the stable launcher.
4. At least three concurrent sessions:
   - A native TUI/PTY session launched through `ah agent record`.
   - An ACP session launched through `ah agent record -- ah agent start --agent acp`
     or the equivalent direct launcher path that still has a runner.
   - A terminal-heavy session that emits PTY data, command chunks, resize events,
     and follow-up prompts over the task manager socket.
5. One follower connected to a runner session socket before upgrade and one
   follower that attaches after upgrade.
6. Version N+1 activation store staged in the same filesystem as the current
   pointer.
7. The production upgrade command or package hook entry point that activates
   N+1 and asks the daemon to hot-upgrade.

The harness observes daemon PID files, runner manifests, `events.ahr`, REST/SSE
streams, ACP reconnect behavior, follower socket output, package hook logs, and
process image paths.

### Version Markers

The tests need deterministic proof of which payload executed without building
two unrelated product versions. Use a test-only activation payload wrapper that
points at the same built binaries but injects version markers through:

- A version manifest file next to the activated payload.
- Environment variables inherited by `ah` and runners.
- A small helper binary or script used only for package contract checks.

The product code must not rely on those markers. They exist only so tests can
assert:

- Existing runners keep version N after activation.
- New daemon and new sessions run version N+1.
- Cleanup refuses to delete version N while runners reference it.

### Evidence Model

Each test writes an evidence directory containing:

- `processes.json`: daemon, runner, proxy, agent, filesystem host, and helper
  PIDs plus image paths.
- `versions.json`: current pointer history and per-runner pinned roots.
- `events-before.ahr` and `events-after.ahr` or decoded projections.
- `rest-sse.jsonl`, `acp.jsonl`, and follower socket transcripts.
- Package hook stdout/stderr and service-manager simulator decisions.
- A final `assertions.json` with exact counts, cursors, and version markers.

Console output should stay small and point to this directory on failure.

Evidence holds no inherited secret. A probe that inspects a process
environment, such as a package scriptlet environment probe, records the name
of every variable and the value of only the variables the proof is about (its
fault variables); the value of any other variable is never written, so a
proxy URL or token the runtime injects cannot reach an exported bundle.

## Core Scenarios

### Multi-Session Daemon Handoff

The main scenario drives concurrent sessions while the daemon is upgraded:

1. Start daemon N and wait until all advertised sockets are ready.
2. Start three production sessions and confirm each runner has emitted a
   runner manifest with version N.
3. Send initial prompts through the mock LLM server and collect exact event
   cursors.
4. Connect a follower to at least one session socket and leave it attached.
5. Stage activation payload N+1.
6. Execute the hot-upgrade entry point.
7. While handoff is in progress, send one follow-up prompt and one PTY input
   injection to different sessions.
8. Confirm daemon N+1 publishes `state = active` and daemon N exits only after
   drain.
9. Confirm all old runner PIDs are still alive, still point at version N, and
   have re-registered or reconnected to daemon N+1.
10. Launch a fourth session after upgrade and assert it runs version N+1.
11. Decode every session's event stream and assert no gaps, duplicates, or
    out-of-order sequenced events.
12. Confirm pre-upgrade and post-upgrade followers see a contiguous PTY
    transcript.

This scenario is the production readiness gate for the daemon protocol.

The M3 implementation narrows this scenario to the first runner-backed
production slice and records the remaining surface explicitly in evidence:

- The daemon generations are real `ah server start --no-access-point-loop` subprocesses. Generation
  N+1 is started with `--upgrade-from <server.pid>`, signals generation N to
  drain with SIGTERM, then rebinds the same control, ACP, REST, and task-manager
  endpoint paths. This is an executable SIGTERM/rebind upgrade slice; it is not
  listener file-descriptor handoff and must not be described as hitless listener
  transfer.
- The active sessions are real `ah agent record --passthrough --headless`
  runner subprocesses. Their child payloads are deterministic shell workloads
  for this milestone so the LLM boundary is not needed; the only mocked
  production boundary remains available for later agent-driven variants.
- Runner manifests are written by `ah agent record` before child execution and
  include the runner PID, session id, task-manager socket, session socket,
  executable path, payload root, and payload version marker. Tests assert the
  old runner PIDs stay alive and pinned to version N while a post-upgrade
  runner starts with version N+1. During this test slice, runner daemon-client
  auto-spawn is disabled so a transient rebind gap cannot create an unintended
  replacement daemon outside the upgrade entry point.
- SSE replay for this milestone is cursor-based over durable `events.ahr`
  history using exact numeric event ids. A reconnect from cursor 1 must return
  only event id 2, not the whole historical stream. One old runner is stopped
  after the successor has requested daemon drain and before the test observes
  the successor PID file; the successor must eventually persist that terminal
  event with exact ids `[1, 2]` and no duplicate from cursor 2.
- ACP coverage in M3 uses the daemon-published `acp_sock` with the production
  REST bridge wired back through the daemon's own REST/SSE endpoint. The test
  sends real JSON-RPC `initialize` and `session/load` requests before and after
  the SIGTERM/rebind upgrade. Runner-backed sessions do not yet have a REST
  session metadata row, so `session/load` has a narrow AHR-backed fallback: the
  response marks metadata as unavailable while the stream is served from durable
  `events.ahr` history. Reconnecting to generation N+1 with `after = 1` must
  emit only the terminal status event and no duplicate running status.
- Follower coverage uses the runner-owned session socket directly. A follower
  attached before upgrade and left open through runner stop, and a follower
  attached after upgrade and left open through runner stop, must both see exact
  ordered PTY output markers from the same runner-owned backlog/live stream:
  `pre`, at least one `tick`, and `post`.

### Activation Store and Cleanup

This scenario proves package upgrades are compatible with live sessions:

1. Create N and N+1 activation payloads under a temporary root using the same
   directory names as the target platform.
2. Start a runner from N and make it hold open payload files that mirror real
   late-loaded assets: `ah-lib`, bundled ACP adapter, voice model file, and
   interpose shim or DLL where supported.
3. Activate N+1 through the production activation API.
4. Assert the current pointer changes atomically.
5. Attempt cleanup.
6. Assert cleanup refuses N and reports the blocking runner references.
7. Stop the runner normally.
8. Assert cleanup then removes N after the retention rule is satisfied.

The test must fail if cleanup silently deletes a referenced version or if the
current pointer update is non-atomic.

### Package Hook Upgrade vs Final Removal

This scenario executes package scripts in a fake root and service-manager
simulator:

- Debian/RPM/APK/Arch hooks must activate N+1 and may reload metadata, but must
  not stop `ah-fs-snapshots-daemon`, user daemons, or session runners during an
  upgrade action.
- Final removal hooks may stop services, but must still leave live activation
  payloads and user state unless the action is explicitly forced.
- nFPM-generated package metadata must place runner-capable files under package
  source locations, not directly under `/usr/bin` as long-lived payloads.

The simulator records every `systemctl`, `launchctl`, file removal, and current
pointer mutation. Assertions compare exact command intent, not broad log text.

### Container and VM Package Execution

Package hook simulations are fast contract tests, not the final proof that
developed packages upgrade safely. The release gate has a host-side controller
and a guest-side driver:

1. Build version N and N+1 package artifacts from the same checkout with
   deterministic version markers.
2. Start a clean guest environment for the package family:
   - Docker or Incus containers for Linux `.deb`, `.rpm`, `.apk`, Arch, APT,
     YUM/DNF, Alpine, and Arch repository flows.
   - A NixOS VM or Incus system container for `nixos-rebuild switch` behavior.
   - A macOS VM or dedicated disposable macOS host for Homebrew, cask, app
     bundle, LaunchAgent, and LaunchDaemon behavior.
   - A Windows VM for the MSI, Restart Manager, named pipes, and locked
     EXE/DLL behavior.
3. Install version N through the real package manager or installer.
4. Start the real daemon, multiple real `ah agent record` sessions, and a
   mocked LLM endpoint.
5. Upgrade to N+1 through the real package-manager command, not by directly
   mutating activation-store files.
6. Start a post-upgrade session and assert it uses N+1.
7. Assert old runner PIDs are still alive, still point at version N, and still
   complete their work.
8. Run cleanup and assert it refuses live old versions with exact blocker
   evidence.
9. Copy the evidence directory out of the guest and destroy or roll back the
   guest.

The Linux path extends the repository's existing container packaging practice:
`just verify-deb`, `just verify-rpm`, `just verify-arch`,
`just verify-alpine`, repository verification scripts, and install-script E2E
already install packages in Docker-style containers. The hot-upgrade package
tests add a second package version, live daemon/session workload, activation
handoff, and cleanup assertions to that model. Incus system containers are used
when systemd or a stronger distro service-manager boundary is required.

### Prepared Guest Environments and Leasing

Package tests do not build or provision operating systems as part of the test
body. They start from prepared guest artifacts:

- Docker tests use maintained base images with the required distro packages,
  test user, package-manager tooling, and Agent Harbor development
  prerequisites.
- Incus tests use maintained base images or snapshots, especially for
  system-container cases that need systemd or stronger service-manager
  fidelity.
- VM tests use maintained base snapshots with SSH or WinRM access, VM guest
  additions, package-manager tooling, compiler/runtime dependencies,
  code-signing or installer prerequisites where applicable, and enough cached
  dependencies to build or install the package artifacts under test.

A recipe that downloads distribution packages into a local repository for a
guest verifies each one on the host against the distribution's signing keys,
pinned in the recipe, before it enters the repository, and records the
verified package names, versions and digests in its preparation evidence. A
package that fails verification fails the preparation. The local repository's
own index may be unsigned, since only verified packages enter it; the Agent
Harbor packages under test are the only unsigned packages a guest installs.

The host-side controller follows this lifecycle for every prepared guest run:

1. Acquire an execution slot or exclusive lease for a guest matching the
   required platform, package family, architecture, and capability labels.
2. Wait when every matching slot is busy. Concurrent test processes must not
   reuse a mutable Incus container or VM at the same time.
3. Start from the prepared base artifact: launch a fresh Docker container from
   the base image, clone or restore an Incus guest from the base image/snapshot,
   or restore a leased VM to its named base snapshot.
4. Boot or start the guest and wait for its health check and remote execution
   channel.
5. Run the guest-side package upgrade driver and collect its evidence
   directory.
6. Destroy the disposable container or restore the mutable Incus/VM guest to the
   base snapshot in a cleanup path that runs on success, failure, and timeout.
7. Release the slot only after cleanup succeeds or after the guest is marked
   quarantined for manual repair.

The lease implementation must be process-safe across concurrent local and CI
runs. It can be backed by lock files, a small SQLite lease database, the guest
manager's native lock primitive, or a service API, but it must record the test
run id, owner PID or CI job id, guest id, base artifact id, lease start time,
and last heartbeat. Stale leases are not automatically stolen while a mutable
guest is running; they are surfaced as operator-visible maintenance actions.

The base images and snapshots are maintained artifacts, separate from the
hot-upgrade test suite. Each has its own recipe and validation checks because
operating-system components, package managers, signing tools, language
runtimes, and the Agent Harbor development environment evolve over time.
Updating a base artifact is a deliberate maintenance operation: rebuild or
refresh it, run validation checks, publish the new artifact id, and retire old
artifacts only after no test pool references them.

### Filesystem Host Survival

Filesystem components have different lifecycle owners from the daemon:

- Linux FUSE host and Windows WinFsp host processes stay alive across activation
  switches when mounts are active.
- macOS FSKit extension upgrades are staged and deferred until mounts drain.
- `ah-fs-snapshots-daemon` is not stopped by ordinary package upgrade hooks.
- Interpose shims and mapped DLLs remain under their original version root until
  no process maps them.

The test harness should use real AgentHarborFS modes on platforms where CI supports
them. Where privileged mounts are unavailable locally, the package-safety test
still has to run a real process that opens/maps the payload file and proves
cleanup refuses it.

M4 makes this split executable without overstating platform coverage:

- `e2e_hot_upgrade_agentharborfs_fuse_mount_survives_activation_switch` is a real
  local Linux test. It talks to the already-running worktree
  `ah-fs-snapshots-daemon` through `ah-fs-snapshots-daemonctl`, asserts the
  reported FUSE state is `running`, the FUSE host PID is nonzero, and the
  reported mount point is a usable directory before and after an activation
  switch. The test stages version N and N+1 in an activation store, records a
  `Mount` live reference against the old version root using the live FUSE host
  PID, activates N+1, verifies the same mount remains usable, and asserts
  cleanup of N is refused until the mount reference is removed. The test does
  not start, stop, restart, or unmount the privileged helper.
- `e2e_hot_upgrade_winfsp_host_payload_is_not_overwritten` is a side-by-side
  package-layout contract test that runs on Linux. It stages distinct old and
  new WinFsp host payload files under separate activation roots, records a
  `Mount` live reference for the old host, switches current to N+1, and proves
  the old payload bytes are not overwritten. Cleanup must remove only the old
  version after the live mount reference is removed. This proves the activation
  contract and cleanup protection; it does not claim native Windows driver
  hot-swap until Windows platform CI executes the host.
- `e2e_hot_upgrade_interpose_shim_cleanup_refuses_mapped_dll` maps a real file
  under the old activation root in the current process, uses Linux
  `/proc/<pid>/maps` collection to prove that a file from that root is mapped,
  records a `MappedShim` live reference, and proves cleanup refuses the old
  root. Only after the mapping is dropped and the reference is removed may
  cleanup delete N.
- `e2e_hot_upgrade_snapshot_daemon_not_stopped_by_package_upgrade` executes the
  real nFPM `preremove.sh` and `postinstall.sh` scripts with a fake `systemctl`
  and fake systemd runtime directory. Assertions compare the exact command
  intent: upgrade, deconfigure, failed-upgrade, abort-upgrade, and RPM upgrade
  invocations must emit an empty `systemctl` log; postinstall may only
  `daemon-reload`; final removal
  must still stop and disable the service.
- `e2e_hot_upgrade_fskit_upgrade_defers_until_mount_drain` is a side-by-side
  activation-store contract for macOS FSKit payloads that runs on Linux. It
  stages old and new extension roots, records an active mount reference against
  N, activates N+1 for new mounts, and asserts cleanup of N is blocked until
  the old mount drains. This proves staged activation and retention semantics,
  not native FSKit extension replacement under a mounted filesystem.

### Platform Package Matrix

The platform package tests prove the component stance from `Packaging.md`:

- Nix: live runners create explicit GC roots for their store closure and remove
  them on clean exit.
- Native Linux packages: package-owned source is staged into
  `/var/lib/agent-harbor/versions/<version>` and `/usr/bin/ah` is only a stable
  launcher.
- Homebrew: runners do not execute from an old Cellar keg that `brew cleanup`
  may remove unless that keg is explicitly pinned.
- macOS app/cask: app bundle replacement does not remove active CLI or
  privileged helper payloads.
- Windows MSI: installer source under `resources` activates into
  `%ProgramData%` or `%LOCALAPPDATA%`; locked EXE/DLL/model files are not
  overwritten; WinFsp detection remains enforced.

M5 makes the local contract matrix executable in
`crates/ah-activation-store/tests/m5_platform_package_matrix.rs`. Each test
uses the shared activation-store cleanup model from M2/M4, writes a unique
`target/test-logs/ah-activation-store/<test>-<pid>-<nonce>.log`, and keeps
static packaging assertions paired with a side-by-side activation simulation.
Static text/config checks are used only to verify that package sources and
installer documentation still advertise the same contract the activation store
executes. M6 then proves the developed packages through the container/VM
package execution model above.

- `e2e_native_linux_nfpm_package_contract_stages_versioned_payloads` reads the
  real nFPM manifests and hook scripts. It asserts native Linux package
  manifests stage runner-capable payloads under versioned
  `/usr/lib/agent-harbor/pkg/${VERSION}` package-source roots, install only
  stable launchers under `/usr/bin`, keep `ah-lib` in the versioned source root,
  and do not stop or restart services during upgrade hooks. It then stages two
  native Linux activation roots under `/var/lib/agent-harbor/versions`, records
  daemon, runner, mount, and `ah-lib` references against N, activates N+1, and
  proves cleanup refuses N until all live references are removed.
- `e2e_macos_app_upgrade_activates_side_by_side_payload` stages app-bundle
  package sources for N and N+1, activates user and privileged payloads into the
  macOS support-directory layouts, and records live runner plus privileged mount
  references against N. The test replaces the package-source app bundle with
  N+1, proves the active N payload bytes remain unchanged, selects N+1 for new
  launches, and refuses cleanup until live references drain. It also asserts
  the Homebrew cask and `install/install-native.sh` no longer claim that
  `/Applications/Agent Harbor.app/Contents/Resources/cli/ah` is the hot-upgrade
  runtime path; they must point at a stable launcher/current pointer or document
  the remaining gap.
- `e2e_windows_installer_upgrade_preserves_locked_cli_and_voice_assets` stages
  Windows MSI package-source resources containing `cli/ah.exe`,
  `ah_sandbox_interpose_shim.dll`, `agentharborfs-winfsp-host.exe`, Whisper, and
  Piper assets, then activates N and N+1 into the ProgramData-style store. It
  records live references for a locked CLI, mapped DLL, WinFsp host, Whisper
  model, and Piper model under N, activates N+1, and proves neither installer
  source replacement nor cleanup mutates the locked N payload. The static half
  asserts the MSI WinFsp prerequisite check remains wired in (the MSI is the
  only Windows installer since 2026-11-25).
- `e2e_electron_payload_contract_covers_cli_ahlib_voice_and_helpers` parses the
  actual `electron-app/electron-builder.yml` platform blocks and requires the
  activation-source resources needed by daemon and runner payloads:
  `ah-lib`, CLI `ah`, `llm-api-proxy`, daemon/helper binaries, WinFsp host,
  Windows interpose DLL, macOS sandbox tools, macOS FSKit extension resources,
  and Windows voice models. This test is intentionally structural rather than
  substring-only: each required `to:` path must appear in the correct platform
  block.
- `e2e_portable_side_by_side_upgrade` stages portable tarball extraction roots
  side by side, records live runner references against N, moves a current
  pointer to N+1, and proves cleanup refuses the active N root. It also
  documents and tests the negative boundary: if a portable payload is
  overwritten in the same live extraction path, the side-by-side guarantee is
  void and the package contract must say so. (Until 2026-11-18 it also staged
  AppImage extraction roots, for the retired Linux AppImage channel.)

### M6 Rollback, Cleanup, and Compatibility Gate

M6 closes the remaining failure-mode coverage without claiming more than the
current executable implementation provides. The daemon handoff path is still
the M3 SIGTERM/rebind slice, so rollback coverage is a safe pre-drain
validation gate rather than listener-FD handoff rollback. Generation N+1 reads
activation-store live runner references, sets aside each one whose runner
process is gone, and checks the declared runner protocol versions of the rest
before it may request generation N to drain; once they pass, it removes the
references it set aside. A runner's process is gone when its pid is dead, or
when the pid now belongs to another process, one whose start time differs from
the start time the reference records; a live pid whose start time cannot be
compared counts as the runner. A runner killed outright (an OOM kill, a host
crash) never removes its own reference, and before this rule its leftover
blocked every later hand-over on the host (`specs/Live-Upgrades.md`
§ Defects, "Stale runner references"). Removing a gone runner's reference
signals no process. The deterministic M6 fault injection fails inside that
validation gate, before N is signalled, before N+1 writes the daemon PID file,
and before the activation current pointer is advanced. The test must prove
daemon N is still the active PID-file owner, N runners keep their original PIDs
and payload roots, `events.ahr` continues to receive runner status, N accepts a
new runner after the failed upgrade attempt, and the staged N+1 activation root
remains available for retry.

`e2e_hot_upgrade_rollback_keeps_old_current_on_failed_adoption` is the required
rollback scenario. It starts daemon N and live runner-backed sessions through
the existing M3 harness, stages N+1 in the activation store, launches N+1 with
the M6 fault injection enabled, and asserts:

- the N+1 daemon exits non-zero from the pre-drain runner adoption validation
  gate, after seeing live runner references;
- the old daemon PID file still points at generation N;
- the activation store's current pointer remains on N;
- old runner PIDs are still alive, still pinned to the N payload root, and can
  finish normally with terminal session events persisted;
- a runner started after the failed upgrade is accepted by daemon N and records
  contiguous status events.

`e2e_public_activate_installed_version_rollback_keeps_old_current_on_failed_adoption`
is the Linux-local public activation regression for the same failure phase. It
uses the real `ah server activate-installed-version --storage-mode managed`
entry point against a live daemon and runner reference, injects
`AH_DAEMON_UPGRADE_FAULT=before-adoption`, and verifies the activation command
fails before publishing `current.json`. This closes the public-command rollback
path for the current SIGTERM/rebind implementation without claiming the broader
container, VM, package-manager, macOS, Windows, or future listener-FD rollback
gates.

`e2e_public_activate_installed_version_rolls_back_daemon_on_post_takeover_publication_failure`
is the Linux-local public activation regression for the next failure phase. It
stages both N and N+1 as managed activation-store roots whose `bin/ah` entries
can start real daemon subprocesses. The activation command captures the
previous current runtime before it starts N+1. A hidden command-side fault hook,
`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication`, fires only
after the N+1 daemon has taken over the PID file and before the command
publishes the N+1 current pointer. On that fault, or on a real publication
error after N+1 takeover, the command must start
`${previous_current.root}/bin/ah server start --no-access-point-loop --daemon-child --upgrade-from
<pid-file>` using the current PID-file state so daemon N drains N+1 and retakes
the advertised sockets. The command returns a clear failure that says whether
the daemon rollback succeeded. The activation-store current pointer remains on
N, existing long-running runners remain alive and pinned to N, their follower
transcripts continue, and a runner started after the failed activation is
accepted by daemon N and uses root N. This proof is Linux-local public
activation coverage only; package-manager, container, VM, macOS, Windows, and
future listener-FD rollback gates remain separate.

`e2e_hot_upgrade_cleanup_removes_only_unreferenced_versions` is the required
cleanup scenario. It stages current N+1, a live old N, and an unrelated
unreferenced version. Cleanup must remove only the unreferenced activation
root. Cleanup of N must fail closed and report the exact live blockers for all
hot-upgrade-owned resource classes: daemon, runner, filesystem mount, mapped
shim, and voice session. After those live references are removed, cleanup may
remove N and must leave current N+1 intact.

`e2e_hot_upgrade_old_runner_compatibility_window` is the required old-runner
compatibility scenario. The runner manifest and daemon registration handshake
carry a bounded runner protocol version. Daemon N+1 must accept a runner that
declares the oldest supported protocol version in the compatibility window and
persist its session events. It must reject a runner that declares an unsupported
older protocol version, surface the rejection in daemon logs/connection state,
and leave the runner process alive until the test stops it explicitly.

## Assertions

The hot-upgrade suite must assert all of the following:

- Old runner PIDs survive daemon replacement.
- New sessions use the N+1 activated payload.
- Old sessions keep version N payload references until they exit.
- `events.ahr` for each active session has exact contiguous event sequences.
- REST/SSE and ACP clients reconnect from a cursor and do not duplicate visible
  events.
- PTY input, resize, follower attach, and session socket backlog still work
  after upgrade.
- Package upgrade hooks never stop daemons, runners, mounts, or privileged
  services outside the explicit final-removal path.
- Cleanup refuses every live referenced payload root and prints the blocker.
- Rollback leaves daemon N active and leaves the current pointer on N when
  pre-drain adoption validation fails before commit, and when the public
  activation command fails after successor takeover but before current-pointer
  publication. Listener-FD handoff rollback is future work because the current
  executable path is SIGTERM/rebind.

## Implementation Notes

Reuse existing E2E patterns instead of creating a one-off shell harness:

- Build the Rust harness as an integration crate or module near
  `tests/unified-e2e` so it can share process orchestration, evidence capture,
  and scenario files.
- Reuse `LlmMockServer` from `llm-api-proxy` for deterministic LLM responses.
- Reuse `RecorderHandle` only after strengthening its tests so recorder spawn
  failures fail the suite instead of being accepted during development.
- Reuse daemon reconnect tests as unit/integration coverage, but do not treat
  them as sufficient for package hot-upgrade readiness. They prove event replay,
  not multi-session process survival or package safety.
- Prefer a small typed activation-store library over shell-only installers so
  Linux, macOS, Windows, Homebrew, and Nix tests exercise the same logic.

## Milestone Relationship

The implementation milestones are tracked in
[Daemon-Hot-Upgrades.milestones.org](../milestones/Daemon-Hot-Upgrades.milestones.org).
M0 restores the full suite. Later milestones add the activation-store library,
production-like multi-session hot-upgrade E2E tests, platform package tests,
rollback tests, cleanup tests, and final full-suite gates.
