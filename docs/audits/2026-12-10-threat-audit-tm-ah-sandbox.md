# Threat-model audit: Agent Harbor sandbox helpers, the privileged snapshots daemon and the sudo surface (tm-ah-sandbox, 2026-12-10)

<!-- cspell:ignore neutralised libslirp fspick kcmp renamable -->

Session `tm-ah-sandbox@audit-mgr`. This was a light-mode, code-reading
audit: no builds, tests, services or network probes. It ran at
**`agents` f358c1fb7f** (2026-12-10 16:59 +0200). Before filing, the issue
set at `origin/agents` b52caa772a was searched for duplicates. Every finding
below was confirmed by a second reader, an independent sub-agent that
re-read the code and the model text.

## Surfaces read

| Surface                         | Paths at f358c1fb7f                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| ------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Sandbox helper                  | `crates/sbx-helper/src/main.rs`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| Sandbox core                    | `crates/sandbox-core/src/{lib.rs, session.rs, orphans.rs, namespaces/}` and `process/{mod.rs, setup_helper.rs, fs_policy.rs, dns_filter.rs, hosts_only.rs, supervised.rs, pinned.rs, nested_cgroup.rs, workload_observation.rs}`                                                                                                                                                                                                                                                                                     |
| Filesystem policy               | `crates/sandbox-fs/src/{policy.rs, mount_api.rs, lib.rs}`                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| Seccomp                         | `crates/sandbox-seccomp/src/{filter.rs, deny_risky_filter.rs, notify.rs, path_resolver.rs, lib.rs}`                                                                                                                                                                                                                                                                                                                                                                                                                  |
| Landlock, cgroups, devices, net | `crates/sandbox-landlock/src/lib.rs`, `crates/sandbox-cgroups/src/{lib.rs, nested.rs}`, `crates/sandbox-devices/src/lib.rs`, `crates/sandbox-net/src/lib.rs`                                                                                                                                                                                                                                                                                                                                                         |
| Supervisor protocol             | `crates/ah-sandbox-supervisor-proto/src/lib.rs` (Windows-only protocol; nothing Linux-reachable)                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Privileged daemon               | `crates/ah-fs-snapshots-daemon/src/{server.rs (request dispatch, peer credentials), operations.rs, fuse_manager.rs, interpose_manager.rs, main.rs}`                                                                                                                                                                                                                                                                                                                                                                  |
| Sudo surface and test daemon    | `scripts/start-ah-fs-snapshots-daemon.sh`, `scripts/{stop,restart}-ah-fs-snapshots-daemon.sh`, `scripts/kill-worktree-ah-fs-snapshots-daemons.sh`, `scripts/manage-agent-iteration-sudoers.sh`, `scripts/manage-bpf-debug-sudoers.sh`, `scripts/dev/setup-daemon-dev-sudo.sh`, `scripts/create-test-filesystems.sh`, `scripts/cleanup-test-filesystems.sh`, the `Justfile` recipes `start-`/`stop-`/`clean-restart-ah-fs-snapshots-daemon`, `create-`/`cleanup-test-filesystems`, `enable-agent-iteration-on-daemon` |
| Callers, read for reachability  | `crates/ah-cli/src/{sandbox.rs (create_sandbox), agent/start.rs, agent/necessary_services.rs}`, `crates/ah-delegated-agent-session/src/sandbox.rs`, `crates/ah-config-types/src/sandbox.rs`, `nix/devshell.nix`                                                                                                                                                                                                                                                                                                      |

## Model sections checked

- `specs/Sandboxing/Local-Sandboxing-on-Linux.md`:
  - §1–§2 (goals, threat model);
  - §4 (namespaces);
  - §5.1–§5.5 (baseline, secrets, dynamic and static write policy, carried endpoints, discard branches);
  - §7 (networking: loopback, host loopback, necessary services, EX8/EX8b);
  - §10 (privilege model, deny-risky);
  - §11 (resource governance);
  - §18 (dynamic read allow-list);
  - §29 (session sandboxes);
  - §30 (setup helper).
- `specs/Sandboxing/Agent-Harbor-Sandboxing-Strategies.md`:
  - §2–§3.1;
  - the acceptance criteria.
- `specs/Sandboxing/Privileged-Daemon.md`:
  - § Requested identities (lines 72–92);
  - § allowlist scoping (lines 313–341);
  - per-request checks (lines 531–539).
- `specs/Privileged-Session-Prerequisites.md`, lines 440–497.
- `specs/Sandboxing/Egress-Broker.md`: scope and enforcement point.
- `specs/Sandboxing/Local-Sandboxing-on-macOS.md`, for a cross-platform statement. <!-- 4b: neutralised -->
- `specs/CLI/sandbox.md`, `--mode`, `--allow-*`.
- `docs/Security-Review-Threat-Model.md`, which barely covers the local sandbox; it lists actors and the sudo open question only.

## Findings filed (6, all `security: true`)

One critical and five high.

| #   | Issue                                      |
| --- | ------------------------------------------ |
| 1   | a security record held until its fix lands |
| 2   | a security record held until its fix lands |
| 3   | a security record held until its fix lands |
| 4   | a security record held until its fix lands |
| 5   | a security record held until its fix lands |
| 6   | a security record held until its fix lands |

All six were reported to audit-mgr when they were confirmed, as were the
deferred items D-1 to D-3 below.

Where each finding is live is held with the records. <!-- 4b: neutralised -->

## Deferred (ranked; confirmed unless marked otherwise)

- **D-1.** A deferred item held until its fix lands. <!-- 4b: neutralised -->
- **D-2.** A deferred item held until its fix lands. <!-- 4b: neutralised -->
- **D-3.** A deferred item held until its fix lands. <!-- 4b: neutralised -->
- **D-4. Session sandboxes attach no cgroup and no rlimits.** Low now; medium once delegated sessions are wired.
  - `SessionSandbox::process_manager` (`crates/sandbox-core/src/session.rs:435-531`) contradicts §11 (`:548-560`).
  - Today the only live caller is the project materializer, which runs trusted programs under a timeout. The delegated-session runtime is `None` (`ah-rest-server/src/dependencies.rs:6700-6707`).
  - Output is also buffered without limit (`process/supervised.rs:35-36`).
- **D-5.** A deferred item held until its fix lands. <!-- 4b: neutralised -->
- **D-6. `slirp4netns` runs on the host without `--enable-sandbox` / `--enable-seccomp`.** Low/medium; not independently confirmed.
  - See `crates/sandbox-core/src/process/mod.rs:4468-4471`.
  - Any libslirp memory-safety bug becomes host code execution from packets the workload sends.
- **D-7. The third-party Landlock profile would be escapable if it were ever wired.** Latent; not independently confirmed.
  - `sandbox-landlock/src/lib.rs:651-666` and `sandbox-third-party-profile`:
    - Landlock (ABI ≤6) does not govern `connect()` to pathname sockets, so `$XDG_RUNTIME_DIR/bus` (and through it `systemd-run --user`) is reachable;
    - `clone`/`clone3` with `CLONE_NEWUSER` is not denied;
    - there is no x32 check;
    - `restrict_self` is called with flags 0, so only the calling thread is confined.
  - Nothing calls it in production.
- **D-8. Gaps in the deny-risky filter.** Low.
  - `deny_risky_filter.rs:107-155` lacks `fspick`, `mount_setattr` and `open_tree_attr`, although spec `:527` says the filter covers the whole "mount family". It also lacks `syslog`, `pidfd_getfd` and `kcmp`.
  - Neutralized today: the workload has no capabilities and cannot create a user namespace.
- **D-9.** A deferred item held until its fix lands. <!-- 4b: neutralised -->
- **D-10. llm-api-proxy collection-mode Landlock is port-only.** Low; not independently confirmed.
  - `llm-api-proxy/src/collection_mode.rs:226-230`, whereas the comment at `:176-178` says "anything else is refused by the kernel".
- **Unconfirmed leads, for a follow-up reader:** held with the security records. <!-- 4b: neutralised -->

## New evidence for issues already filed or claimed (not refiled)

- **`issues/2026-12-09-ah-cli-never-compiles-its-seccomp-setup-so-debug-no-and-dynamic-mode-install-no-filter.org`.**
  - Fixing the `cfg` would still install nothing:
    - `Sandbox::with_seccomp` (`crates/sandbox-core/src/lib.rs:281-285`) only stores a manager;
    - the only consumer is `Sandbox::start` (`:434-528`), whose only caller is a test and which swallows every setup error;
    - `exec_process*` / `build_process_manager` (`:535-662`) never read it.
  - `SeccompManager::install_filters` would filter the launcher, not the workload.
  - The issue assumes `sbx-helper`'s `--seccomp` works. It is equally dead: it logs "enabled" (`sbx-helper/src/main.rs:291-292`), then calls `exec_process`.
  - libseccomp ≥2.5 also refuses the notify filter's allow rules under an allow default with `-EACCES` (`filter.rs:28,220-272`). Its tests treat `-13` as an environment restriction (`:343-351`). This point was not executed.
  - The supervisor would be unsafe even if wired:
    - it dereferences tracee pointers in its own address space (`notify.rs:599,694,739,781`);
    - it ignores `openat`'s dirfd;
    - it answers "allow" with a fake success and no `CONTINUE`;
    - it combines `RESOLVE_BENEATH` with `RESOLVE_IN_ROOT` (`path_resolver.rs:80`), which the kernel rejects with `EINVAL`.
- Further evidence for five other filed or claimed records is held with the
  security records. <!-- 4b: neutralised -->

## Checked and found sound

- **Setup helper** (`process/setup_helper.rs`):
  - the re-exec constructor refuses `AT_SECURE` images, requires a sealed memfd and its own supervisor as parent, and the root daemon does not link sandbox-core;
  - capability hardening empties the ambient and bounding sets, locks securebits and sets `NO_NEW_PRIVS`, failing closed;
  - the deny-risky filter is installed last and fails closed.
- **Namespaces and the mount tree:**
  - identity uid map with `setgroups` denied;
  - `/proc` is mounted fresh;
  - the root is recursive-private;
  - hidden paths are covered by tmpfs or `/dev/null`;
  - Agent Harbor's configuration is sealed, with its renamable ancestors pinned;
  - static mode seals the root and re-opens writable areas through verified pinned descriptors;
  - a nested user namespace receives locked mounts.
- **Resolver internals:**
  - the egress-broker control descriptor is close-on-exec in the helper;
  - the resolver's upstream socket is connected and marked;
  - the workload cannot `ptrace` the resolver.
- **deny-risky arguments:**
  - clone flags are masked per flag;
  - ioctl requests are masked to 32 bits;
  - socket families are covered;
  - `clone3` returns `ENOSYS`.
- **Cgroups:** fail closed on a missing controller, verify the attachment and use `cgroup.kill`.
- **Landlock crate:** handles the ABI and refuses when Landlock is unavailable.
- **Daemon:**
  - peer credentials and groups are read for every connection;
  - all five identity-bearing requests go through `authorize_requested_identity`;
  - `RunElevated` tokens are single-use and bound to the argv and identity;
  - legacy ZFS mutations are refused;
  - owned-ZFS name validation, argument injection and clone mount-root hardening (`operations.rs:40-108`) are sound;
  - the log writer refuses symlinks.
- **Socket permissions:** the packaged socket is `root:agent-harbor` 0660 in a 0750 directory; on macOS it is `root:wheel`.
- **Delegated session output:** delegated sessions do not run model-chosen commands through the unbounded-output path in production.

## Not checked

- Nothing was executed; every runtime claim above is unmeasured, including the libseccomp `-EACCES` point. <!-- 4b: neutralised -->
- The NixOS snapshot-daemon module, which lives in the external nixpkgs fork.
- The `.deb`/`.rpm` install path of `agentharborfs-fuse-host`.
- macOS `LaunchAgentHarborFsSandbox` internals.
- Windows sandbox surfaces (out of scope here; covered by the ah-sandboxing claims).
- The contents of routed #177 and #328, which are not in `issues/` at the tip; they are referenced by number only.
