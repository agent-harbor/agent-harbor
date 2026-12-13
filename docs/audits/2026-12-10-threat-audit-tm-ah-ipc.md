# Threat-model security audit: daemon IPC (area tm-ah-ipc)

<!-- cspell:words peereid PEERPIDFD PEERCRED overcommit agentharborfsd -->
<!-- cspell:ignore authorises authorisation neutralised -->

This is a light-mode audit: the code was read and nothing was run (no
builds, no tests, no services, no probes). Two further readers went through
the code: one swept the helper and per-session sockets, and one confirmed
each finding against the code and the model text independently.
Cross-session claims are recorded in `audit-claim` under area `tm-ah-ipc`.

- Read at `origin/agents` `b52caa772a55` (the brief named `f358c1fb7f`, an
  ancestor with no changes in scope).
- Re-checked before filing at `455b516656b4`: no cited code, spec or related
  issue had changed.

Actors: another local user on a shared host, a sandboxed agent, a
prompt-injected agent's output, and a malicious repository.

Issues filed: 5, all security-classed and all reported to the audit
coordinator before filing.

## Surfaces read

| Surface                                                         | Paths (at `b52caa772a`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| --------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| IPC transport, peer attestation, owner-only bind, Windows pipes | `crates/ah-ipc/src/{lib,peer,readiness}.rs`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| Daemon control socket: request gates, frame decode              | `crates/ah-server/src/rpc/{server,client}.rs`, `crates/ah-core/src/control_plane_wire.rs`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| Socket paths and parent directories, bind and accept loop       | `crates/ah-server/src/{paths,lifecycle}.rs`, `crates/ah-acp-bridge/src/lib.rs` (`default_uds_path`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| Task-manager socket paths and frame cap                         | `crates/ah-core/src/task_manager_wire.rs`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| Daemon start: stale sockets, run/ leaf, in-place exec           | `crates/ah-cli/src/daemon/{runtime,exec_in_place,serve,isolated,handover,mod}.rs`, `crates/ah-server/src/exec_handover.rs`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Session identity (which user a session runs as)                 | `crates/ah-cli/src/server/session_identity.rs`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Clients                                                         | `crates/ah-cli/src/{acp,session_write,browser_handoff}.rs`, `crates/ah-tui/src/recorder_control_link.rs`, `crates/ah-cli/src/session_cmd.rs` (session socket dirs)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| Helper and per-session sockets (second reader's sweep)          | `crates/ah-background-proc/src/control.rs`, `crates/ah-remote-session-daemon/src`, `crates/ah-fs-snapshots-daemon/src/{client,server,main,interpose_manager}.rs`, `crates/agentharborfs-daemon/src/daemon.rs`, `crates/ah-cli/src/{sandbox,line_endpoint,session_fork}.rs`, `crates/ah-cli/src/agent/start.rs`, `crates/ah-mux/src/tmux.rs`, `crates/ah-cli/src/use_cmd/desktop/{session,speech,substrate_runner}.rs`, `crates/llm-api-proxy/src/{credential_broker,notification_socket}.rs`, `crates/ah-sudo-broker/src/{server,pty_exec,policy,shim}.rs`, `crates/ah-command-relay`, `crates/ah-key-custody`, `crates/ah-project-materializer/src/credentials.rs`, `crates/ah-recorder/src/session_moments.rs`, `crates/ah-static-inject`, `crates/ah-proc-contain`, `crates/ah-cli/src/server/{guest_runner,enrollment_ipc}.rs` |

The sweep `rg 'UnixListener::bind|peer_cred|SO_PEERCRED|getpeereid|NamedPipeServer|ServerOptions::new|set_permissions|runtime_dir|socket_path'`
was run over `crates/`, and every production bind and accept site it found
was read.

## Model and spec sections checked

- `docs/Security-Review-Threat-Model.md`: Assets, Trust Boundaries, Threat
  Actors, Local Credential Storage, VM and Devcontainer Prerequisites. The
  model names daemon sockets as an asset but states no IPC invariant of its
  own. The IPC rules live in the specs below.
- `specs/Auto-Daemonization.md`:
  - § Non-goals (one daemon per user, `0o600`);
  - AD-AREQ10, the `run/task-manager/` leaf;
  - § Sockets and ports;
  - socket cleanup and `refuse_live`;
  - § The two-process model (listener and client attestation, the Windows
    exemption);
  - § PID file trust;
  - § Cross-platform.
- `specs/Daemon-Hot-Upgrades.md`, via `exec_handover.rs`: the exec request
  file, preflight, and adopting passed listeners by `getsockname`.
- `specs/Sandboxing/Local-Sandboxing-on-Linux.md` § 5.4.1: host session IPC,
  the daemon's own endpoints, root-run daemons, the fs-snapshots socket
  carried in dynamic posture, and the "Not covered" list.
- `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 10.1 and § 20.
- `specs/Sandboxing/Privileged-Daemon.md`: socket permissions, client
  authentication, requested identities, and security considerations.
- `specs/Sandboxing/Sudo-Broker.md`: peer verification.
- `specs/Local-State-Channels.md`: the socket path table.
- `specs/Credential-Threat-Model.md`: read for scope; no IPC-specific
  invariant was found beyond the above.

## Findings filed

Ranked by what a listed actor gains.

| #   | Severity | Actor and gain                                                                                                                                                                                               | Live or latent                                                                           | Issue                                                                                                                                             |
| --- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| F1  | high     | a security record held until its fix lands                                                                                                                                                                   | —                                                                                        | —                                                                                                                                                 |
| F2  | high     | a security record held until its fix lands                                                                                                                                                                   | —                                                                                        | —                                                                                                                                                 |
| F3  | high     | a security record held until its fix lands                                                                                                                                                                   | —                                                                                        | —                                                                                                                                                 |
| F4  | medium   | The shared `/tmp/io.agentharbor` fallback directory of the control and ACP sockets is accepted when another local user owns it, and `ah acp` and other clients connect there without verifying the listener. | Latent: the socket path must be too long for `sun_path` (dev-mode worktrees, long homes) | `issues/2026-12-10-the-daemons-tmp-io-agentharbor-socket-fallback-is-shared-by-every-user-and-accepts-a-directory-another-user-owns-security.org` |
| F5  | low      | Any peer of the root snapshots daemon makes it reserve up to 4 GiB per connection before authentication. The reservation can abort the daemon or hold its memory.                                            | Live where the root daemon runs                                                          | `issues/2026-12-10-the-root-snapshots-daemon-allocates-a-peer-declared-frame-length-before-it-decodes-or-authorises-the-request-security.org`     |

Each finding was confirmed by a second, independent reader against the code
and the spec at the tip. Their corrections are in the issues; for F4, the
actual bind-time parent-directory helper (`lifecycle.rs`), and for F5, the
overcommit model.

## Duplicates found (not filed)

- Claimed by `tm-ah-sandbox`: a security record held until its fix lands.
  Our sweep reached the same defect independently.
- Claimed by `ah-sandboxing`: a security record held until its fix lands.
- Claimed by `ah-sandboxing`: a security record held until its fix lands.
- `/tmp/io.agentharbor` reachable from a sandbox when the private `/tmp` is off:
  an agent-harbor-pm issue of 2026-11-28, linked from
  `specs/Sandboxing/Local-Sandboxing-on-Linux.md` § 5.4.1. F4 is the
  other-user actor.
- The Windows listener cannot attest a sandboxed pipe client:
  `issues/2026-10-13-windows-cannot-attest-a-recorder-control-peer.org`.
- The loopback REST owner check (#127) is already routed and was not re-read.

## Deferred (ranked; not confirmed by a second reader, or below the issue cap)

1. **agentharborfs-daemon peer authorisation**: HELD, fix pending. <!-- 4b: neutralised -->
2. **agentharborfs-daemon endpoint directory**: HELD, fix pending. <!-- 4b: neutralised -->
3. **Desktop speech capture temporary files**: HELD, fix pending. <!-- 4b: neutralised -->
4. **The daemon's `ControlRequest::read_from` has no frame cap**
   (`crates/ah-core/src/control_plane_wire.rs` about 1213-1224), unlike the
   task-manager wire's 16 MiB. It is reachable only by unsandboxed same-uid
   callers, since the control socket is hidden from sandboxes, so it is
   informational. It is named in F5.
5. **Plain `ah_ipc::connect` to the daemon's control socket**, against the
   two-process model's "connect only to a listener that runs as their user":
   - `rpc/client.rs:1011`, `session_write.rs:409`, `queue_forwarder.rs:110`,
     `fleet/mod.rs:1873`, `browser_handoff.rs:506`, `breakage_reports_cmd.rs:235`,
     `manager_seeded_launch.rs:333`;
   - `ah acp` to the ACP socket, `acp.rs:1406`.

   On Linux and macOS this matters only when the socket's directory can be
   taken over (F4); a sandbox cannot bind there. It is folded into F4's fix.

6. **The session-fork endpoint has no connection cap** (`session_fork.rs` about
   684-707; low to medium). A sandboxed agent can exhaust the recorder's file
   descriptors. `line_endpoint.rs` caps at 16.
7. **Background-control socket directory**: HELD, fix pending. <!-- 4b: neutralised -->
8. **Enrollment router socket directory**: HELD, fix pending. <!-- 4b: neutralised -->
9. **Git-credential broker socket directory**: HELD, fix pending. <!-- 4b: neutralised -->
10. **Minor:**
    - sudo broker exit-status listener: HELD, fix pending; <!-- 4b: neutralised -->
    - static-inject notifier socket: HELD, fix pending; <!-- 4b: neutralised -->
    - key custody serves one connection at a time with no read timeout
      (`linux/broker.rs` about 195-202);
    - on macOS, the chroot-cleanup root is resolved through symlinks before
      root's `remove_dir_all`; only root or wheel can reach that socket.
11. **Control-socket peer gates on Windows**: HELD, fix pending. <!-- 4b: neutralised -->

## Checked and found sound

- `IpcListener::bind_owner_only` (staged `0700` directory, `0600` socket,
  `link(2)`) and `PeerProcess` attestation on Linux: an `SO_PEERPIDFD` / `NSpid`
  check, counted only while the pidfd's process lives.
- `connect_trusted` on Unix.
- The `run/task-manager/` leaf validation. `portable_socket_path_in`
  validates components, relocates to a per-uid fallback and fails closed.
- Session-socket roots (`ensure_local_session_socket_dir` refuses another
  account's directory).
- Recorder steering gates and control-socket request gates on Linux and macOS.
- In-place exec adopts a passed listener only where `getsockname` says it is
  bound. The exec request file is a private file of the user's, in the
  state directory the sandbox hides.
- The task-manager frame cap (16 MiB).
- The snapshot-daemon client's `validate_trusted_unix_socket`.
- Sudo broker socket: a fresh random `0700` directory.
- Owned ZFS clone root: `O_NOFOLLOW`.
- Key custody per-message `SCM_CREDENTIALS`.
- tmux `-L`.
- The remote-session-daemon, substrate-runner, command-relay, line-endpoint
  and guest-runner sockets: peer uid and/or private `0700` directories.
- `RequestOrigin::Local` in `session_identity.rs` is built only by tests. No
  production path yet takes a requester from the transport.

## Not checked

- Nothing was run. Windows behaviour is from platform documentation and
  library source, not observed on a host. Whether macOS enforces socket-file
  write permission on `connect(2)` is not settled (it does not affect F4).
- Most macOS variants, including Seatbelt reachability of the snapshots
  daemon (F5 on macOS).
- Whether a bare systemd install leaves `/run/agentharborfsd` traversable by the
  group without operator setup (`DirectoryMode=0750`, root:root). If it does
  not, group members, and so the sandbox, cannot reach the daemon at all.
- The C shims (`csrc/h3_backstop*`), the llm-api-proxy sockets (routed
  as #254-#256, #271 and #273) and the REST loopback (#127) beyond
  confirming they are routed.
- Part of one held finding was inferred from the code and the spec, not
  traced through a running program.
