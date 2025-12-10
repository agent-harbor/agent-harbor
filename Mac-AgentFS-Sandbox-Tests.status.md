## Context

- Platform: macOS (AgentFS interpose provider, no FUSE mount). Runtime paths:
  - Interpose socket: `~/Library/Caches/agent-harbor/run/agentfs-interpose/agentfs.sock`
  - AgentFS working copy root used by tests: `~/Library/Caches/agent-harbor/run/agentfs`
- Specs to reference:
  - `specs/Public/AgentFS/AgentFS.md` (high-level behavior and providers matrix).
  - `specs/Public/AgentFS/AgentFS-Core.md` (macOS interpose and snapshot semantics, APFS clonefile notes).
  - `specs/Public/AgentFS/AgentFS-Interpose.md` (control-plane and socket expectations, if present).
- Key implementation files:
  - `crates/ah-fs-snapshots/src/agentfs.rs` (provider logic; socket discovery and workspace prep).
  - `crates/ah-cli/src/sandbox.rs` (CLI sandbox flow, provider selection, telemetry).
  - `crates/ah-fs-snapshots-daemon/src/interpose_manager.rs` (macOS interpose supervisor; default runtime dir; status JSON).
  - `scripts/test-agentfs-sandbox.sh` (harness logic and expectations).
  - `scripts/start-ah-fs-snapshots-daemon.sh` / `scripts/check-ah-fs-snapshots-daemon.sh` (runtime paths, envs).

## How to run (macOS, AgentFS interpose)

1. Verify that the daemon is running: `just check-ah-fs-snapshots-daemon` (state=running, socket_path under `~/Library/Caches/agent-harbor/run/agentfs-interpose/agentfs.sock`).
2. Run full suite (agentfs provider only):
   - `AGENTFS_MOUNT="$HOME/Library/Caches/agent-harbor/run/agentfs" SANDBOX_PROVIDERS="agentfs" AH_ENABLE_AGENTFS_PROVIDER=1 just test-agentfs-sandbox`
3. Run a single test:
   - `LOG_DIR=logs/agentfs-single SANDBOX_PROVIDERS="agentfs" AH_ENABLE_AGENTFS_PROVIDER=1 scripts/test-agentfs-sandbox.sh --test filesystem_isolation`
   - Replace `filesystem_isolation` with any test suffix from `--list` (e.g., `read_through_bind`, `modify_isolation_via_bind`, `orphan_cleanup_on_restart`, `isolation_git_provider`).

If you need to restart the daemon, ask your supervisor for help, as he has access to the required sudo privileges.

### Proposed PATH override + chroot + seatbelt + interactive bridge for macOS interpose

This section is now a complete, end-to-end design for macOS interpose that fixes SIP/DYLD issues, enforces seatbelt and chroot in the privileged daemon, and preserves the “same terminal” experience (stdin/stdout/stderr, signals, exit code) by reusing the recorder follower plumbing (`ah show-sandbox-execution`).

#### Problem

- SIP-protected first binaries (`/bin/bash`, `/bin/cat`, …) strip `DYLD_INSERT_LIBRARIES`, so the interpose shim never loads if argv[0] is SIP.
- We still need: (a) file isolation via AgentFS branch (chroot view), (b) seatbelt policy (AF_UNIX + optional network), (c) interactive UX: user sees live output in their terminal, can type input, send signals, and receive the exact exit code of the sandboxed process.
- chroot + seatbelt require root; the CLI cannot apply them directly.

#### Actors and data flows

- **ah CLI (user process):** prepares AgentFS workspace; rewrites argv/PATH to sandbox-tools twins; opens a PTY + “sandbox session socket” that speaks the existing `TaskManagerMessage` protocol; forwards stdin→socket, socket backlog/live→stdout; forwards window resizes and signals.
- **FS snapshots daemon (root):** receives launch RPC (with argv/env/seatbelt/chroot + optional passed FDs), forks a child trampoline, duplicates provided stdio/PTY onto 0/1/2, applies chroot + seatbelt, drops to uid/gid, execs command, and reports exit back to CLI. Runs a tiny relay to push child PTY bytes into the session socket and apply incoming control messages (input/signal/resize).
- **Trampoline (daemon child pre-exec):** minimal code inside `pre_exec` that applies chroot, chdir, seatbelt, setuid/setgid, and then execs the rewritten argv so the shim loads immediately.

#### CLI → daemon request (MacosLaunchRequest additions)

- **argv/env:** argv[0] rewritten to `${AH_SANDBOX_TOOLS_DIR}/bin/<cmd>` when the resolved host path is under `/bin` or `/usr/bin` (SIP). Env trimmed to allowlist plus `AH_*`/`AGENTFS_*`.
- **Paths/policy:** workdir, chroot root (AgentFS branch/backstore), allow_read/write/exec lists, AF_UNIX allowlist (must include interpose socket), allow_network flag, allow_file_map + mmap_exec_policy + allowlist, harden_process flag.
- **FD passing:** send either (a) three stdio FDs (stdin/out/err) or (b) a single PTY slave FD; prefer PTY to keep echo/line discipline. Use SCM_RIGHTS over the daemon control socket.
- **Control channel:** session socket path (created by CLI) so the daemon relay can emit `PtyData`/`PtyResize`/`CommandChunk` and receive `InjectInput` + `Signal` (new frame) + resize hints.
- **Metadata:** uid/gid to drop to; optional timeout hint.

#### Daemon behavior

1. Decode request; log argv[0], workdir, chroot, seatbelt allowlists, socket paths.
2. Fork child; in `pre_exec`:
   - `chroot(chroot_root)`; `chdir(workdir)` (default `/`).
   - Seatbelt via `SbplBuilder`:
     - allow_read/write scoped to branch root, `/tmp`, and runtime dirs;
     - allow_exec for sandbox-tools bin and required system libs;
     - allow_unix_socket for interpose socket (and session socket if needed);
     - allow_network only when requested;
     - allow_file_map, mmap exec policy/allowlist;
     - harden_process_info; allow_process_fork.
   - `setgid(gid)` / `setuid(uid)`.
   - `dup2` passed FDs onto 0/1/2 (or attach PTY slave).
   - `execv` rewritten argv so shim loads before seatbelt blocks DYLD.
3. Parent (daemon) does **not wait**; instead spawns two async tasks:
   - **PTY relay:** read child stdout/stderr (or PTY master) → emit `TaskManagerMessage::PtyData` (and `PtyResize` echo) to session socket; optionally split pipes into `CommandChunk` for non-PTY runs.
   - **Control listener:** subscribe to session socket frames and apply:
     - `InjectInput` → write to PTY/pipes;
     - `Signal(sig)` (new frame) → `kill(child_pid, sig)`;
     - `PtyResize(cols, rows)` → `TIOCSWINSZ` on PTY.
4. When child exits, send an `ExitStatus(status)` frame (or reuse `CommandChunk` stream id) to the CLI and close the relay; the daemon returns `MacosLaunchResult { status, stdout:[], stderr:[] }`.

#### CLI interactive bridge (reusing follower design)

- Open a PTY pair locally; master stays with CLI, slave sent to daemon.
- Start a minimal session-socket server (same framing as recorder):
  - backlog buffer, broadcast channel (can reuse `TaskSocketHub` logic).
  - feed session socket data into the terminal: `PtyData`/`CommandChunk` → stdout, `PtyResize` ignored locally, `ExitStatus` captured.
- Forward stdin to `InjectInput`; forward SIGINT/SIGTERM/SIGQUIT and window resizes as `Signal`/`PtyResize`.
- After `ExitStatus`, return that code as the exit code of `ah agent sandbox`.
- Optionally spawn the existing `ah show-sandbox-execution` client pointed at the same session socket to prove multi-follower works (identical UX to ACP follower).

#### Filesystem view inside chroot

- Chroot root = AgentFS branch/backstore path from provider.
- `/bin` and `/usr/bin` are symlinked to sandbox-tools; ensure `AGENTFS_INTERPOSE_RUNTIME_DIR` (and `agentfs.sock`) is mirrored/symlinked inside the chroot.
- Any absolute exec/lib paths needed by the shim or seatbelt must be mirrored or symlinked into the chroot (tool bundle + minimal system libs).
- Writes should flow through interpose into the AgentFS branch; chroot tree stays clean except for tool links and runtime socket mirror.

#### Seatbelt specifics

- Default deny; explicit allowlists for read/write/exec; AF_UNIX connect to interpose socket mandatory; allow_network only when requested.
- allow_file_map plus mmap exec policy (0 allow, 1 deny-with-allowlist, 2 deny).
- Harden process-info; allow_process_fork; allow signals only within same sandbox (seatbelt hardening).

#### Telemetry and logging

- Daemon log (world-readable) must include: argv[0], chroot root, workdir, seatbelt policy summary, passed-FD mode (stdio vs PTY), session socket path, child PID, spawn timestamp, exit status.
- CLI should log session socket path and whether follower attachment is active.
- Timeouts: log spawn→exec elapsed; if child not observed within N seconds, kill and report.

### Implementation milestones (each must be verifiable by automated tests)

1. **Protocol & transport foundations** — **DONE (partial)**
   - Added `TaskManagerMessage::Signal` + `TaskManagerMessage::ExitStatus` and round-trip tests in `ah-core`.
   - Extended `MacosLaunchRequest/Result` with `stdio_mode`/`fd_count`, `session_socket`, and echoed `stdio_mode` in daemon replies; daemon logs stdio info.
   - Implemented exit-status emission from daemon to a session socket with passing test `server::tests::exit_status_is_published_to_session_socket` (`just test-rust-single exit_status_is_published_to_session_socket`).
   - TODO: FD SCM_RIGHTS plumbing in daemon client/server and mock socket tests.

2. **Daemon trampoline + PTY relay** — **IN PROGRESS**
   - Child now uses piped stdio when a session socket is present; daemon relay pushes stdout/stderr as `CommandChunk` and applies `InjectInput`/`Signal` to stdin/child PID; `ExitStatus` still emitted at exit.
   - Relay now uses a **single session socket** (stdout/stderr + control + `ExitStatus` multiplexed); signal handling works and exits quickly.
   - PTY mode is available when `stdio_mode=2` (master relayed as `PtyData`); resize forwarding is now wired; SCM_RIGHTS-based stdio attachment and keep-alive/error cleanup remain.
   - Tests: `server::tests::exit_status_is_published_to_session_socket` and `server::tests::signal_terminates_child_via_session_socket` now pass (`just test-rust-single exit_status_is_published_to_session_socket` / `signal_terminates_child_via_session_socket`).

3. **CLI session socket + launch bridge**
   - Embed a lightweight session-socket server in `ah agent sandbox` (reuse `TaskSocketHub`-style backlog/broadcast).
   - Allocate PTY master/slave; send slave FD in launch request; forward stdin→InjectInput, resizes→PtyResize, signals→Signal; render backlog/live to stdout.
   - Exit code of `ah agent sandbox` equals daemon child exit.
   - Tests: CLI-level test in `crates/ah-cli/tests` that runs `ah agent sandbox -- echo hi` against a mocked daemon responder injecting canned PTY frames; assert output, resize forwarding, and exit code. Run via `just test-rust-single sandbox_session_socket_smoke`.

4. **Chroot view & runtime mirroring**
   - Provider plumbs branch/backstore path into launch request; CLI mirrors sandbox-tools `/bin`/`/usr/bin` and interpose runtime/socket into chroot.
   - Tests: new mac-only harness case in `scripts/test-agentfs-sandbox.sh` (e.g., `t16_chroot_view`) that asserts `command -v bash` resolves inside chroot and that `agentfs.sock` is reachable from within the sandbox. Runs via `SANDBOX_PROVIDERS=\"agentfs\" AH_ENABLE_AGENTFS_PROVIDER=1 just test-agentfs-sandbox --test t16_chroot_view`.

5. **Seatbelt hardening & AF_UNIX data-plane**
   - Finalize SBPL allowlists (branch-root-scoped RW, sandbox-tools exec, AF_UNIX interpose socket, mmap policy, optional network).
   - Tests: add a mac-only integration that runs `cat` and a tiny read/write program inside the sandbox, asserting successful AF_UNIX fd_open/fstat/stat (no timeouts) and that writes land in AgentFS branch not host. Run via `just test-agentfs-sandbox --test interpose_dataplane_allows_rw`.

6. **Follower compatibility & multi-attach**
   - Confirm the new session socket is compatible with `ah show-sandbox-execution`; allow multiple followers to read the same stream while CLI runs.
   - Tests: CLI test that starts sandbox, then attaches follower mid-run; asserts both see identical output and injected input unblocks the process. Run via `just test-rust-single sandbox_follower_multi_attach`.

7. **Docs, telemetry, and regression suite**
   - Update specs/status docs, log fields (stdio mode, session socket, chroot root, child PID, timings, exit code).
   - Add a consolidated regression test suite target (e.g., `just test-agentfs-sandbox-macos-interpose`) that runs milestones’ new cases plus T16.0.
   - Tests: ensure `just test-rust` and `just test-agentfs-sandbox` include all new cases and pass in CI.

### Exhaustive outstanding tasks (keep in sync)

- **SCM_RIGHTS + PTY wiring:** Add FD passing to daemon client/server; support both 3-FD and single PTY modes with `stdio_mode`/`fd_count` honored end-to-end.
- **Single-session socket relay:** **DONE** – daemon now multiplexes stdout/stderr, control, and exit status on one socket; PTY path exists and applies resizes.
- **Resize handling:** **DONE** – `PtyResize` is forwarded from the CLI on SIGWINCH and applied via TIOCSWINSZ in the daemon relay.
- **CLI session socket + PTY bridge:** Session socket now starts from CLI and streams CommandChunk/PtyData/ExitStatus to the user; stdin + signal (INT/TERM/QUIT) + resize forwarding implemented; follower attach/backlog fanout added at the CLI socket layer. PTY mode is now the default when a session socket is present; SCM_RIGHTS stdin/out/err is used only when no session socket is requested, and daemon kills the child if the session socket connect fails.
- **Fix signal test:** **DONE** – `signal_terminates_child_via_session_socket` completes in <200ms and reports non-zero exit.
- **Chroot/runtime mirroring:** Provider must supply branch/backstore chroot; mirror sandbox-tools `/bin`/`/usr/bin` and interpose runtime/socket into chroot so shim and socket are reachable.
- Working directory now defaults to the prepared workspace even when no chroot is requested; chroot requests are passed to the daemon even when the CLI is unprivileged (fallback launcher strips chroot to keep local runs working); interpose socket allowance includes symlink targets to avoid AF_UNIX denials.
- **Seatbelt AF_UNIX/data-plane:** Add explicit interpose-socket allowance; scope RW to branch root + `/tmp` + runtime; verify fd_open/fstat/stat succeed (AF_UNIX timeouts eliminated).
- **Harness/mac tests:** Add mac-only tests for PTY interactive flow, resize, signal forwarding, chroot visibility (`command -v bash` inside chroot), AF_UNIX data-plane, follower multi-attach. Added T15.99 (seatbelt/chroot disabled transport probe) marked XFAIL pending interpose data-plane fix.
- **Timeouts/telemetry:** Instrument spawn/exec/relay timing; configurable timeout; log stdio mode, session socket, chroot root, child PID, seatbelt summary, exit status.
- **Cleanup/lifecycle:** Ensure relay tasks stop on child exit; handle socket errors; avoid FD leaks; tidy chroot artifacts.
- **Regression target:** Add a grouped mac interpose target (e.g., `just test-agentfs-sandbox-macos-interpose`) running new cases + T16.0; keep status.md updated as work lands.
- **Shim reconnect symbol:** Export and exercise reconnect hook in interpose shim; harness currently warns “reconnect symbol not found” and stalls during T16.0.
- **Launch/socket routing clarity:** Ensure harness and CLI honor `AH_FS_SNAPSHOTS_DAEMON_SOCKET` when provided so mac-only user-mode daemons can be exercised; add explicit logging of the resolved daemon socket and the interpose socket used for shim connections; validate that both sockets are reachable before launch.

#### Outstanding implementation tasks

- Implement SCM_RIGHTS FD passing in daemon client/server; extend `MacosLaunchRequest/Result` to carry “stdio mode” and `ExitStatus`. **(SCM_RIGHTS now supported for stdio_mode=1; CLI sends dup'd stdin/out/err, daemon uses them.)**
- Add `Signal` frame to `TaskManagerMessage` (or a sandbox-specific union) and wire resize forwarding. **(Signal + resize forwarding now present on the CLI path; daemon wire remains SCM_RIGHTS TODO.)**
- Embed a tiny session-socket server in `ah agent sandbox`; reuse `TaskSocketHub` backlog/broadcast helpers.
- PTY plumbing in daemon relay (non-blocking, propagates EOF, cleans up on exit).
- Mirror runtime dirs and sandbox-tools links into chroot before exec.
- Tests: end-to-end macOS interpose run that asserts: shim loads (`which cat` -> sandbox-tools), AF_UNIX connects succeed (no data-plane timeouts), stdin echo works, Ctrl+C is delivered, exit code is preserved, and host workspace remains clean.

## Approved spec deviation notes (updated 2025-12-07, macOS interpose)

- Seatbelt now gets applied in the daemon-launched path (pre-exec in the child), but daemon launch still times out; data-plane I/O still times out and falls back. Write routing into an AgentFS branch is unverified; current effect is read-only denial rather than overlay isolation.
- Shim loads via non-SIP binaries and handshake can succeed; AF_UNIX/data-plane requests still fail with timeouts, so interpose redirection is not yet functional.
- `AGENTFS_BRANCH_ID` is set before launch but binding is unverified; branch isolation not yet demonstrated.
- stdio hand-off is incorrect: daemon-launched child currently inherits the daemon’s stdio instead of the user’s TTY; we need an FD-passing mechanism so the launched process uses the caller’s stdin/out/err.
- Bind-mount/branch view remains unverified; exec_path still resolves to host workspace (no chroot in client; daemon chroot path still to be plumbed).
- Seatbelt requirements (target design):
  - Scope writes to branch/backstore root + `/tmp` + daemon runtime/socket dirs; remove blanket `allow_write("/")`.
  - Explicitly allow AF_UNIX connect to the interpose socket; keep `allow_file_map`/mmap allowances as scoped.
  - Allow exec from sandbox-tools, chrooted `/bin`/`/usr/bin`, and required system libs.
- Storage expectations (target): writes should flow through interpose to the daemon/backstore; chroot is containment only and should stay clean aside from tool links/runtime socket mirrors.

## Recent run summaries

- 2025-12-08 (macOS, provider=agentfs, new PTY/single-socket path): unit session-socket tests pass. Running `scripts/test-agentfs-sandbox.sh --test sandbox_tools_resolution` now hangs after launch; log `logs/agentfs-single-20251208-1406/t16_0_tools_resolution.log` shows shim reconnect warning (`AgentFsHarness: reconnect symbol not found in interpose shim`) and no exit within 4 minutes. Indicates daemon/CLI launch path still stalls; need timeout/telemetry around mac trampoline and to export reconnect symbol in shim.
- 2025-12-04 (macOS, provider=agentfs): socket detected and used; failures T16.2, T18.3, T18.4, T18.6, T18.9; skips: Linux-only + ZFS.
- 2025-12-05 (macOS, provider=agentfs, after mmap policy changes): same failures persist (T16.2, T18.3, T18.4, T18.6, T18.9). `mmap_exec_policy=Allow` is reported in telemetry, but `cat` still fails with `memory exhausted`, so the mmap issue is not resolved by allowing executable mmaps.
- 2025-12-05 (evening, provider=agentfs, with automatic shim injection + `file-map` allowance): added data `file-map` permission in SBPL and auto-set `DYLD_INSERT_LIBRARIES` to `libagentfs_interpose_shim.dylib`. Failures persist on T16.2: `cat: memory exhausted` still appears and the marker file persists on host. Exec path reported equals the host workspace, indicating no chroot/redirected view; likely the shim is not injected because SIP-protected /bin/bash and /bin/cat ignore `DYLD_INSERT_LIBRARIES`.
- 2025-12-06 (macOS, provider=agentfs): added T16.0 Sandbox Tools Resolution harness test; fixed provider selection bug in the harness (fallback default became `agentfs` again) and added a nix-store fallback for `AH_SANDBOX_TOOLS_DIR`. T16.0 now **passes** and confirms `command -v bash` resolves to the sandbox-tools bash inside the sandbox. Chroot is currently skipped (non-root). `AGENTFS_INTERPOSE_*` env vars now propagate, and the shim handshake can complete when it reaches the socket.
- 2025-12-06 (follow-up): workspace-local `.agentfs-runtime/agentfs.sock` path is now created and used as the hinted interpose socket; we symlink to the existing daemon socket when the supervisor is already running. Harness remains non-root so chroot is skipped; T16.0 continues to pass.
- 2025-12-06 (late): daemon launch path instrumented to log PATH/env-count, child PID, and kill on 10s timeout. Fresh run of `scripts/test-agentfs-sandbox.sh --test interpose_handshake` after daemon restart: daemon launch still times out at 10s (child pid logged and SIGKILLed), CLI falls back to local launcher, shim handshake succeeds, but fd_open/fstat/stat requests still time out and fall back to host I/O. Logs: `logs/agentfs-single/t16_05_handshake.log`, `~/Library/Logs/agent-harbor/agentfs-trampoline.log` (spawned pid + timeout/kill).
- 2025-12-07 (post-restart, agentfs default on): `interpose_handshake` passes via fallback. Daemon launch still times out at 10s (warn logged); shim handshake succeeds; data-plane fd_open/fstat/stat still time out and fall back. Daemon log is now world-readable (mode 0644) and shows the `LaunchAgentfsSandbox` request carrying seatbelt config; no child completion entries, so timeout persists. Trampoline log still absent because daemon launch times out before logging there.
- 2025-12-06 (late, macOS): daemon launch path now logs env count + PATH and kills timed-out children (10s) with SIGKILL; logs land in `~/Library/Logs/agent-harbor/agentfs-trampoline.log`. Run `scripts/test-agentfs-sandbox.sh --test interpose_handshake` passes via fallback (daemon launch still times out after 10s; child pid logged and killed). Shim handshake succeeds in fallback, but fd_open/fstat/stat still time out and fall back. Logs: `logs/agentfs-single/t16_05_handshake.log`, trampoline log shows `spawned child pid=...` then `launch timed out after 10s; sending SIGKILL...`.
- 2025-12-09 (macOS, PTY transport focus): Added non-blocking recvmsg guard in daemon server to tolerate `EAGAIN` on SCM_RIGHTS read; added 5s timeout around CLI daemon launch so fallback occurs promptly; added `AH_FS_SNAPSHOTS_LOG_DIR` override for user-mode daemon logs. Repeated T15.99 runs still **XFAIL** with 30s timeout (no payload echoed, data-plane stalls). Attempts to run a user-space daemon on `/tmp/agentfsd-user.sock` (world-writable socket) did not change outcome; harness still connects to the system interpose socket and times out.

### New tests (2025-12-06)

- Added T16.0 **Sandbox Tools Resolution** (macOS-only) to `scripts/test-agentfs-sandbox.sh`. The test runs `ah agent sandbox -- bash -c 'command -v bash'` and passes when the resolved bash path equals `$AH_SANDBOX_TOOLS_DIR/bin/bash`, confirming the SIP-safe PATH rewrite is active inside the sandbox. It also records `AH_SANDBOX_CHROOT_ROOT` for visibility into whether a chroot was requested.

### New tests (2025-12-08)

- Added `session_server_forwards_control_frames` unit test in `crates/ah-cli` to verify the session socket broadcasts control-plane frames (PTY resize + signals) toward the daemon connection.
- SCM_RIGHTS path covered by existing client/server unit wiring; reuse `session_server_forwards_control_frames` to ensure control path intact after stdio changes.

### New tests (2025-12-09)

- Added mac-only harness probe **T15.99 Transport Without Seatbelt/Chroot** to `scripts/test-agentfs-sandbox.sh`. It sets `AH_MACOS_DISABLE_SEATBELT=1` and `AH_MACOS_DISABLE_CHROOT=1`, then pipes a payload through `cat` to exercise the PTY/control transport end-to-end. Current result: **XFAIL** (times out waiting for PTY transport; interpose data-plane still unresponsive even without seatbelt/chroot). Logs: `logs/agentfs-sandbox-20251209-023856/t15_99_transport.log`, `logs/agentfs-sandbox-20251209-030610/t15_99_transport.log`, `logs/agentfs-sandbox-20251209-034417/t15_99_transport.log`.

## Per-test observations (failing)

### T16.2 Filesystem Isolation (bind mount path)

- Shim loads and handshake can succeed when socket reachable, but data-plane ops (fd_open/fstat/stat) time out; seatbelt AF_UNIX connect/write likely still constrained.
- Write attempts fail with `Read-only file system`, so the marker does not persist — isolation achieved via denial, not via AgentFS overlay/branch.
- No evidence yet of bind/overlay view; branch root still not exposed.

### T18.3 Read Through Bind

- Sandbox command exits 1. Harness expects to read seed file via bind path relative to workspace; bind mount not present on mac interpose.
- Likely same root cause: no bind-mount visibility path; test should be skipped or rewritten for interpose semantics.

### T18.4 Modify Isolation via Bind

- Sandbox exits 1; relies on bind mount to map host path to AgentFS overlay. Not available on mac interpose.
- Needs mac-specific adaptation or skip.

### T18.6 Orphan Cleanup on Restart

- Initial sandbox run fails; restart path invokes Linux daemon restart and user-mode fallback that depend on fuse helpers.
- For mac interpose, need a mac-specific restart/cleanup check or skip with rationale.

### T18.9 Isolation Git Provider

- Git provider prepares a worktree, but the sandbox command still exits 1.
- Shim handshake can succeed, but data-plane requests time out (same AF_UNIX/data-plane issue as T16.2).
- Re-run with new logging and AF_UNIX fixes once implemented.

### Additional observations (2025-12-05 run)

- Telemetry shows `mmap_exec_policy=Allow`.
- Shim loads reliably after PATH rewrite (non-SIP binaries), but cannot connect to `agentfs.sock` inside the sandbox; AF_UNIX connect is likely blocked by seatbelt.
- `AGENTFS_BRANCH_ID` is not visible inside the sandbox even though the provider sets it; branch binding cannot happen.
- T16.2 currently “passes” only because writes are denied (`Read-only file system`); no proof of overlay isolation.
- T18.9 still fails (exit 1); lack of log capture in the last run prevents precise error attribution.
- Log directory creation was added, but tee still warns because the `DETAIL_LOG` assignment happens before `mkdir -p` in the script (needs a small follow-up fix).
- Exported `AH_SANDBOX_CHROOT_ROOT` from the mac launcher for observability. Current value is expected to be `disabled` until we can supply a branch-root path that contains both the workspace and the interpose socket; otherwise chrooting would hide the socket from the shim.
- Added nix-store discovery for sandbox-tools when the wrapper env var is absent; mac harness now uses `/nix/store/*-sandbox-tools` automatically when available. Harness default provider selection bug fixed (was passing `agentfs:-agentfs`).
- New mac-only unit tests: `rewrite_command_uses_sandbox_tools_for_sip_binary`, `rewrite_command_leaves_non_sip_binary_intact`, and `discover_sandbox_tools_dir_finds_nix_store_bundle` (guarded; passes on local nix dev shell).

### Sandbox-tools implementation references (for readers)

- Build/packaging: `flake.nix` defines the `sandbox-tools` package (symlinkJoin of bash/coreutils/etc.) and wraps `ah` with `AH_SANDBOX_TOOLS_DIR_DEFAULT`; the bundle is included in the `agent-harbor` output.
- Runtime wiring: `crates/ah-cli/src/sandbox.rs` (PATH prepend, chroot `bin`/`usr/bin` symlinks, seatbelt `allow_exec`, `file-map`, socket/runtime RW allowances, shim injection).
- Env controls: `AH_SANDBOX_TOOLS_DIR` (override), `AH_SANDBOX_TOOLS_DIR_DEFAULT` (baked-in), `AGENTFS_INTERPOSE_SOCKET`, `AGENTFS_INTERPOSE_RUNTIME_DIR` (daemon paths needed for shim IPC).

### Suggestions to investigate next

1. **Daemon launch hang:** Trim launch env (drop heavy NIX_PATH/PATH entries) and/or raise timeout to 20s; add per-phase timings around spawn/exec to pinpoint the 10s stall. Goal: make daemon launch succeed so fallback is not needed.
2. **Seatbelt from daemon launch:** Ensure SBPL applied by daemon pre-exec (current design) covers AF_UNIX connect/write to interpose socket; verify by observing data-plane requests once daemon launch succeeds.
3. **AF_UNIX/data-plane allowances:** Add explicit seatbelt rule (or `allow_network` when unix sockets are whitelisted) so fd_open/fstat/stat reach the daemon; current data-plane requests time out even after successful handshake.
4. **First process must be non-SIP:** Detect when argv[0] would resolve to /bin|/usr/bin and rewrite to sandbox-tools twin before launch to ensure shim loads immediately.
5. **AgentFS branch-root chroot:** Have provider return a branch/backstore `exec_path`; chroot there in the mac launcher; mirror only required absolute paths.
6. **Tighten seatbelt writes:** Once chrooted, scope writes to branch root + `/tmp` + daemon runtime/socket dirs; remove blanket `allow_write("/")`.
7. **Seatbelt mmap scope:** Keep `file-map`; after branch-root is used, scope to branch root.
8. **Bind semantics/tests:** Re-run T18.3/T18.4/T18.6 after AF_UNIX + chroot fixes; adjust expectations or skip if bind path not available on interpose.
9. **Validation:** Add mac checks: shim load, `which cat`/`command -v bash` -> sandbox-tools, no `memory exhausted`, host workspace clean in T16.2.
10. **Branch env propagation:** Ensure `AGENTFS_BRANCH_ID` survives into sandboxed env for branch binding.
11. **Harness logging & root-owned logs:** Keep creating log dirs before runs; consider chowning daemon logs at start for post-run inspection.
12. **Single-socket daemon override:** Make the harness prefer `AH_FS_SNAPSHOTS_DAEMON_SOCKET` when set and fall back to the interpose default only when unset; add a quick connectivity probe to that socket so user-mode daemons can be exercised without sudo.

## Next steps (suggested)

- Implement daemon-side trampoline launch path (macOS): RPC schema, privileged runner, chroot + setuid + env restore, stdio passthrough.
- Add seatbelt AF_UNIX connect allowance for the interpose socket path and re-test data-plane ops; re-run T16.0/T16.2/T18.x to confirm handshake + fd_open succeed and overlay isolation is functional.
- Update mac harness to exercise the daemon-launch path and assert shim handshake success (no “handshake failed” in logs) and branch isolation (no host writes).
- Keep bind-based/restart tests gated or adapted for interpose until chroot+handshake path is validated.
