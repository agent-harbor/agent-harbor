<!-- cspell:ignore RMODE autofs cifs configfs devtmpfs efivarfs fusectl glusterfs mqueue nsfs pstore securityfs unbranchable -->
<!-- cspell:words buildx Buildah conmon graphroot runroot moby runquota runquotad unadmitted vhost RUNQUOTA nsdelegate NEWCGROUP libslirp getifaddrs sendmmsg BINDTODEVICE SCTP MPTCP reass NCSI onlink -->

# Local Sandboxing on Linux

## Implementation Status

- Overall Status: In Progress (`🚧`)
- Native sandbox engine — namespaces, mount sealing, cgroups v2, seccomp: `✓` for static mode and session sandboxes; `🚧` for the interactive dynamic read allow‑list supervisor ([`crates/sandbox-core`](../../crates/sandbox-core), [`crates/sandbox-fs`](../../crates/sandbox-fs), [`crates/sandbox-seccomp`](../../crates/sandbox-seccomp), [`crates/sandbox-cgroups`](../../crates/sandbox-cgroups), [`crates/sandbox-net`](../../crates/sandbox-net))
- Session sandbox API for delegated agent sessions (`SessionSandbox`, §29): `✓` ([`crates/sandbox-core/src/session.rs`](../../crates/sandbox-core/src/session.rs), [`crates/sandbox-core/tests/session_sandbox_e2e.rs`](../../crates/sandbox-core/tests/session_sandbox_e2e.rs))
  - Hosts‑only DNS allowlist in an isolated network namespace: `✓` ([`crates/sandbox-core/src/process/hosts_only.rs`](../../crates/sandbox-core/src/process/hosts_only.rs))
  - Read‑only root with the `DEFAULT_SESSION_READABLE_PATHS` read view and a minimal `/dev`: `✓` ([`crates/sandbox-core/src/session.rs`](../../crates/sandbox-core/src/session.rs), [`crates/sandbox-core/src/process/fs_policy.rs`](../../crates/sandbox-core/src/process/fs_policy.rs))
  - Delegated‑agent provisioner (`LinuxSandboxProvisioner`): `✓` ([`crates/ah-delegated-agent-session/src/sandbox.rs`](../../crates/ah-delegated-agent-session/src/sandbox.rs), [`crates/ah-delegated-agent-session/tests/sandbox_boundary_integration.rs`](../../crates/ah-delegated-agent-session/tests/sandbox_boundary_integration.rs))
- Deny‑risky seccomp filter (`sandbox_seccomp::deny_risky_filter`, §10): `✓` ([`crates/sandbox-seccomp/src/deny_risky_filter.rs`](../../crates/sandbox-seccomp/src/deny_risky_filter.rs), [`crates/sandbox-seccomp/tests/deny_risky_filter_enforcement.rs`](../../crates/sandbox-seccomp/tests/deny_risky_filter_enforcement.rs))
- Fork‑safe launch through a freshly executed setup helper, setup‑log forwarding and fail‑closed privilege setup (§30): `✓` ([`crates/sandbox-core/src/process/setup_helper.rs`](../../crates/sandbox-core/src/process/setup_helper.rs), [`crates/sandbox-core/src/process/setup_log.rs`](../../crates/sandbox-core/src/process/setup_log.rs), [`crates/sandbox-core/tests/fork_safety_e2e.rs`](../../crates/sandbox-core/tests/fork_safety_e2e.rs))
- No external sandbox runtime: `✓` — every Linux sandbox runs on sandbox-core; no `bwrap`, `newuidmap` or other setuid helper is needed ([Bwrap-Retirement](../../milestones/2026-09-29-Bwrap-Retirement.milestones.org))
- Path policy compiler and classifier: `✓` ([`crates/ah-sandbox/src/path_policy_builder.rs`](../../crates/ah-sandbox/src/path_policy_builder.rs), [`crates/ah-sandbox/src/path_classifier.rs`](../../crates/ah-sandbox/src/path_classifier.rs))
- Nested sandboxes (`--allow-nested-sandbox`, §31): `✓` ([`crates/sandbox-cgroups/src/lib.rs`](../../crates/sandbox-cgroups/src/lib.rs), [`crates/sandbox-core/src/process/nested_cgroup.rs`](../../crates/sandbox-core/src/process/nested_cgroup.rs), [`crates/sandbox-cgroups/src/nested.rs`](../../crates/sandbox-cgroups/src/nested.rs), [`crates/ah-cli/tests/sandbox_nested_linux.rs`](../../crates/ah-cli/tests/sandbox_nested_linux.rs))
- CLI interface (`ah sandbox`): `✓` ([`crates/ah-cli/src/sandbox.rs`](../../crates/ah-cli/src/sandbox.rs), [`specs/CLI/sandbox.md`](../CLI/sandbox.md))

---

## 1) Scope & goals (Linux‑specific)

- Follow the approved sandbox principles, tool neutrality and "the sandbox
  never blocks development progress"
  ([Agent Harbor Sandboxing Strategies § Principles](Agent-Harbor-Sandboxing-Strategies.md#principles)).
  Where this document conflicts with them, the principles win, and this
  document changes.

- Provide a **developer‑illusion** environment: paths, tools, and configs appear in their familiar locations; host build caches are immediately usable under the same paths.

- Maintain a **hardened posture** with **no publicly known escape paths** (defense‑in‑depth across namespaces, mount policy, seccomp, cgroups). Kernel 0‑days are out of scope but we require a current, patched LTS.

- **Primary Architectural Standard**: Agent Harbor implements an in-house sandbox based on Linux namespaces (`clone3`/`unshare`), mount trees, cgroups v2 resource ceilings, and seccomp system call filtering ([`crates/sandbox-core`](../../crates/sandbox-core) and the `sandbox-*` crates it composes). It is the only Linux sandbox engine: `ah sandbox`, the agent launchers and delegated agent sessions (§29) all run on it, and it needs no external sandbox binary.

- **Dynamic read allow‑list** by default (block‑until‑approved); **static RO/overlay** mode as an opt‑in simplification.

- **Debugging enabled** for in‑sandbox processes; configuration allows disabling it.

- **Internet egress disabled** by default; opt‑in enablement; no inbound unless explicitly configured.

- Prefer **no‑sudo startup** via user namespaces; provide a minimal privileged fallback where required.

---

## 2) Security & threat model

- Threat: potentially hostile tooling/code (from an AI agent or dependencies) attempting to exfiltrate secrets, modify the host, or interfere with other tenants.

- Objective: prevent writes outside approved locations; prevent reads of sensitive data without explicit approval; prevent process and network visibility/collision with the host.

- Requirement: deploy on a **supported LTS kernel** with timely security fixes; enable distro settings needed for unprivileged user namespaces.

---

## 3) Kernel/OS prerequisites

- **User namespaces** enabled (for no‑sudo path): `kernel.unprivileged_userns_clone=1` or distro equivalent.

- **cgroup v2** available and mounted.

- **Seccomp** with user notifications supported.

- **`openat2(2)`** (for `RESOLVE_*` flags) available; recommend ≥ 5.11.

- **`mount_setattr(2)`, `open_tree(2)`, `move_mount(2)`** (Linux ≥ 5.12): required for static‑mode sealing (§5.4.1) and for carrying mounts across the private `/tmp`. A static‑mode launch on an older kernel fails closed.

- **Overlayfs** available for optional writable overlays.

- **slirp4netns** v1.0.0 or newer for unprivileged egress when enabled, supporting `--enable-sandbox` and `--enable-seccomp` and built with **libslirp 4.6.0 or newer** (§7, "slirp4netns is confined"). A launch that asks for internet access refuses an older one and one whose libslirp it cannot read.
  `ip` (iproute2) is needed for any private network namespace, and `nft` for a
  filtered one. All three must be reachable through root-controlled directory
  entries: an absolute `PATH` entry or a system directory, as
  [Egress-Broker](Egress-Broker.md) (EG4) describes. Sandbox-core never runs
  them by bare name, and a launch refuses one it cannot find that way.

- **Linux 5.6 or newer, and a Yama `ptrace_scope` of 0 or 1,** for internet access through slirp4netns (§7, _Within its host‑reach policy_). The launcher's broker needs seccomp user notification (5.0), `pidfd_open(2)` (5.3) and `pidfd_getfd(2)` (5.6), and ptrace‑attach rights over slirp4netns, which Yama's scope 2 grants only to a holder of `CAP_SYS_PTRACE` (a root launcher) and scope 3 to no process ([Yama](https://www.kernel.org/doc/html/latest/admin-guide/LSM/Yama.html)). A launch that asks for internet access where either is missing is refused, naming the cause; a launch without internet access does not need them.

---

## 4) Isolation requirements (namespaces)

- **PID namespace**: processes inside must only see/affect each other. A private `/proc` is mounted inside the PID ns; commands like `ps`, `kill` are scoped to the sandbox.

- **Network namespace**: sockets and ports belong to the sandbox only; binding `:PORT` cannot collide with host daemons; `ss/netstat` reflect only the sandbox stack.

- **Mount namespace**: a private VFS view; global tree presented mostly **read‑only** with explicit writable carve‑outs/overlays. Apply `nodev`, `nosuid`, `noexec` where appropriate.

- **UTS namespace**: custom hostname to signal session context.

- **IPC namespace**: isolate SysV IPC/POSIX MQ.

- **Time namespace** (optional): reproducible time per session.

- **devpts instance**: private ptys (`newinstance`).

---

## 5) Filesystem policy requirements

### 5.1 Baseline

- Present the host filesystem in its usual locations to preserve developer muscle memory.

- Flip the majority of the tree to **read‑only** (recursively) inside the mount namespace.

- Bind **explicit writable areas**:
  - The workspace defined by the repository boundary below.

  - Language/tool caches (e.g., `$CARGO_HOME`, `$GOCACHE`, `$PIP_CACHE_DIR`, `$HOME/.cache/sandbox/*`).

  - Additional team/project‑specific paths as required.

- **Enhanced snapshot provider integration**: Automatically detect and handle filesystem snapshot provider mounts (ZFS, Btrfs, Git, AgentHarborFS) via bind mounts to maintain path consistency. When the snapshot mount differs from the original workspace path, bind mount the snapshot to the original path for seamless developer experience. A ZFS snapshot is bound at its dataset root over the source dataset's mount point, not only at the launch directory. A repository whose git directory lies beside it (`.git -> ../.repo/projects/<repo>.git`) and its sibling repositories are then the snapshot's copies, never the live host's. Under the private `/tmp` they are never simply missing either. Host mounts below the dataset root, Agent Harbor's own state and the sandbox's `--mount-rw` paths are carried across the bind (they persist to the host, §5.4.1; one that contains the repository keeps the bind at the repository), and a mount inside the repository is refused. A sandbox started with a branch context (`AH_BRANCH_PATH`) checks by inode that it is inside that branch's view. If it is not, it binds the branch over its source itself. If it cannot tell, it refuses (see [CLI/snapshot.md](../CLI/snapshot.md) "Stacking").

- **Repository boundary**: use the workspace boundary defined in
  [Sandbox-Spec.md § Workspace write boundary](Sandbox-Spec.md#workspace-write-boundary).
  Capture the worktree and Git metadata in the same snapshot. Before any Git
  mutation, relocate absolute Git pointers into that snapshot; refuse metadata
  that escapes it. An unusable repository must still be refused by `ah review`.

- **Private `/tmp` without shadowing**: `/tmp` is always a private tmpfs (unless `--tmpfs-size 0` disables it). Mounts the sandbox itself placed under the host `/tmp` — the workspace bind mount, snapshot provider mounts such as `/tmp/ah_zfs_mount_*`, the AgentHarborFS branch view — are cloned (`open_tree(OPEN_TREE_CLONE | AT_RECURSIVE)`) before the tmpfs is mounted and re‑attached (`move_mount`) at the same path inside it. A workspace under `/tmp` therefore never costs the sandbox its private `/tmp`: the rest of the host `/tmp`, including the workspace's parent directories, is invisible.

- Optionally use **overlayfs** to make select paths appear writable while persisting to a per‑session upperdir.

- **Host view.** The sandbox spec's `host_view` ([Sandbox-Spec.md](Sandbox-Spec.md) § The type, § Backend admission) narrows what of the host tree is visible, in every posture: `system` keeps the system runtime read view (`sandbox_core::DEFAULT_SESSION_READABLE_PATHS`), `none` keeps only the program runtime (`/usr`, `/bin`, `/sbin`, `/lib`, `/lib64`, the Nix store and the system profile link). Every other host entry on the way is covered (`sandbox_core::hidden_outside_readable`), except the workspace, the writable, overlay and read-only paths, the endpoint directories the launch carries in, and the sandbox's own `/proc`, `/dev` and `/tmp`. `full` hides nothing beyond §5.2.

### 5.2 Secrets & sensitive paths

- Default‑deny access to known sensitive locations (e.g., `$HOME/.ssh`, `$HOME/.gnupg`, cloud credential directories, password/keyring stores). Access only via explicit approval.
- Agent Harbor's own sensitive state is hidden in every profile and cannot be un-hidden: the daemon and CLI databases (`daemon.sqlite`, `state.db` and their `-wal`/`-shm`/`-journal` files), the key files (`chat-history.master.key`, `sandbox-capability.key`), `recordings/`, the credential `vault/`, the connector proposal directory `connector-proposals/` (the approver credential), the credential registry's `credentials/keys/` and its login acquisition directory `credentials/temp/` (the throw-away HOMEs in which `ah credentials add` and `reauth` run an agent's login; an interrupted login leaves its token there), and the key store `keys/` (the remote-server API keys `ah server add` writes as `keys/<name>.apikey`) beside every user configuration file — in `$XDG_CONFIG_HOME/agent-harbor` (default `~/.config/agent-harbor`), the platform user configuration directory, `$AH_HOME` and the directory of the file `AH_USER_CONFIG_LOCATION` names ([Sensitive-Data-Sources.md § Session availability](../Sensitive-Data-Sources.md#session-availability-three-conditions-all-required); the path set is [`ah_domain_types::agent_harbor_state`](../../crates/ah-domain-types/src/agent_harbor_state.rs)). The set names entries, not Agent Harbor's directories, so the user `config.toml` and the registry's `accounts.toml` stay reachable. Since 2026-11-25 it also names the daemon's control socket (`daemon.sock`), ACP socket (`acp.sock`) and PID file (`server.pid`) in every state root, `$AH_HOME` included (§5.4.1, "The daemon's own endpoints are hidden"). No sandboxed workload needs a stored key: the daemon, which reads the server keys, and the launcher, which reads the registry and projects an account into the agent's environment or an AH-owned projection directory ([Credentials-Management.md](../Credentials-Management.md)), both run outside the sandbox, as do the login flows. A nested `ah` inside a session cannot use the user's stored server keys or registry accounts; the key of a remote launch travels with that launch. Not covered: the key store beside a user configuration file that only the system file's `user-config-location` key moves, and a credentials directory that only the `credentials.storage-path` setting moves (the set is resolved from the environment; [issue](../../issues/2026-11-13-a-sandboxed-agent-can-read-the-remote-server-api-keys-ah-stores-beside-the-user-config.org)). The user `config.toml` must stay readable, so an `api_key` written inline into it would be readable too; Agent Harbor never writes one, and moves one it finds into `keys/` when a command loads the server catalog ([Remote-Mode.md](../Remote-Mode.md) RMODE-AREQ1). An inline key in a configuration Agent Harbor may not rewrite (a dotfiles link into the Nix store) stays readable until the user removes it from the file's source, as the command's warning asks. A read-write carve-out nested strictly inside a hidden path (the session's own `recordings/<session>/artifacts`) stays reachable. On Linux sandbox-core covers each existing entry with an empty tmpfs (directories) or `/dev/null` (files) in every posture, carrying the sandbox's own mounts across, and a failure aborts the launch (`ProcessManager::hide_agent_harbor_state`). A mount can only cover an existing path, so since 2026-11-27 it first hides each state root itself behind an empty tmpfs: `$XDG_STATE_HOME/agent-harbor`, `$XDG_DATA_HOME/agent-harbor`, `$AH_HOME`, the directory the daemon's sockets fall back to when `XDG_RUNTIME_DIR` is unset (`$XDG_DATA_HOME/agentharbor`, default `~/.local/share/agentharbor`), and the directory of the launch's daemon when it is one of these or lies inside one (a development build's per-worktree directory). A daemon directory elsewhere (`AH_DAEMON_DB_PATH=$HOME/daemon.sqlite` puts it at `$HOME`) holds the user's other files: it is neither hidden whole nor created as a root, and keeps the entry-by-entry hiding of its sensitive entries. The launcher creates each missing root owner-only (0700), as the caller, before it forks (`ah_domain_types::agent_harbor_state::ensure_state_roots_exist`). It skips a root with a warning instead of creating it in two cases: when the root's nearest existing ancestor belongs to a user other than the launcher's effective UID (`sudo` with the user's `HOME`), and when the location is not writable to the launcher (`EACCES`/`EPERM`, `EROFS`, or a `HOME` that does not exist, such as `/homeless-shelter`). In the second case a daemon of the same user cannot create the root there either, so no endpoint can appear in it during the session, and refusing the launch would protect nothing. Any other failure refuses the launch. Roots, grants and carried paths are compared with their symbolic links resolved, so a root reached through a link (`~/.agent-harbor` pointing to `/data/ah`) is covered at its target, and a path inside it is carried whichever form the launch gives it in. Carried across the tmpfs is only what the launch hands the workload inside a root: the sandbox's own mounts (the AH-managed agent home under `$AH_HOME/agents/`, the session's `recordings/<session>/artifacts`, any `--mount-rw`/`--mount-ro` path), the Agent Harbor endpoint directories (`run/task-manager/`, §5.4.1), the planned read-only and writable areas, the working directory, the workload's `HOME` when it lies strictly inside a root, and the user configuration file `$AH_HOME/config.toml` (`ProcessManager::hide_state_roots_whole`). A carried directory comes with everything below it. An entry created in a hidden root after the sandbox started (a new `-wal` file, a daemon endpoint) is then covered too, and nothing else in a root is readable any more (logs, caches, PID and lock files, and under `$AH_HOME` the registry's `credentials/accounts.toml`). Four kinds of root keep the entry-by-entry hiding, and the launch logs a warning for each: `/`; a root the launch grants itself (`--mount-rw $AH_HOME`), by the caller's own choice; a root that is the user's `HOME` or an ancestor of it, which would hide the user's files; and an `AH_HOME` that is the workload's `HOME`. In static mode a writable area that contains a root (a workspace at `$HOME`) re-opens the root's tmpfs read-write along with the rest of the area; the tmpfs is private to the sandbox, so what the workload writes there never reaches the host. Not covered: an entry created after the sandbox started outside the state roots (for example a `keys/` directory a first `ah servers add --api-key` creates during a session beside the user configuration in `~/.config/agent-harbor`; [issue](https://github.com/agent-harbor/agent-harbor-pm/blob/latest/issues/2026-11-28-an-agent-harbor-entry-created-outside-the-state-roots-during-a-session-is-visible-to-its-linux-sandbox.md)); an entry created after the sandbox started in a root that is not hidden whole (one of the four kinds above, a root the launcher skipped or could not create, and a daemon directory outside every root; deliberate, [tracked](https://github.com/agent-harbor/agent-harbor-pm/blob/latest/issues/2026-11-28-three-cases-the-linux-sandbox-deliberately-leaves-to-entry-by-entry-hiding.md)); and a root the host renames or removes during the session (a restore, `rm -rf ~/.agent-harbor`): unlinking or renaming a mount point from another mount namespace detaches the sandbox's tmpfs (Linux 3.18 and later), and whatever the host then puts at the root's path is visible (deliberate, [tracked](https://github.com/agent-harbor/agent-harbor-pm/blob/latest/issues/2026-11-28-three-cases-the-linux-sandbox-deliberately-leaves-to-entry-by-entry-hiding.md)). Tests: `test_sandbox_hides_agent_harbor_state` and `test_sandbox_hides_stored_api_keys` in [`crates/sandbox-core/src/tests.rs`](../../crates/sandbox-core/src/tests.rs); they pass on Linux (`nixos-ci-bare-001`, 2026-11-18, `a997a163b39`), as do the other three `test_sandbox_hides_*` tests and the whole `sandbox-core` package (170 run: 162 exercised and passing, 8 returning early under the dev shell's `CI` marker, none of them a hiding test). The whole-root hiding of 2026-11-27 passes on Linux as well (`nixos-ci-bare-003`, 2026-11-28, `a6fef0a1e5e` with the change applied, landed as `7494772871f`): the whole `sandbox-core` package, 186 run, 186 passed, 1 skipped.
- The local stores of the mail and chat clients (the Slack, Discord, Telegram Desktop, Signal and WhatsApp desktop apps, Apple Messages and Apple Mail, Outlook, Thunderbird, Evolution and the other clients [`ah_domain_types::client_stores`](../../crates/ah-domain-types/src/client_stores.rs) lists) belong to the same set since SDS9 and are hidden the same way, so the history those clients hold reaches a session only through the daemon's history adapters ([Sensitive-Data-Sources.md § History adapters as implemented (SDS9)](../Sensitive-Data-Sources.md#history-adapters-as-implemented-sds9)).
- The person's **web browser profile directories** belong to the same set, on Linux, and are hidden the same way (each existing one whole, behind an empty tmpfs, failing the launch if it cannot be hidden), as `~/.ssh` is: a profile's cookie store holds the session cookies of every site the person is signed in to, the WebUI's `ah_ui_session` among them (Firefox keeps cookie values in plain text in `cookies.sqlite`; Chromium encrypts them with a key from the desktop keyring, or with a fixed key under its `basic` password store), next to saved logins and session storage. The list is [`ah_domain_types::browser_stores`](../../crates/ah-domain-types/src/browser_stores.rs): under `$HOME`, `.mozilla` (Firefox's and SeaMonkey's profiles), `.librewolf`, `.waterfox`, `.floorp` and `.zen`; under `$XDG_CONFIG_HOME` (default `~/.config`; both when the variable names another directory), `mozilla` (Firefox 147's XDG layout), `chromium`, `google-chrome` (with `-beta`, `-unstable`, `-canary` and `-for-testing`), `BraveSoftware`, `microsoft-edge` (with `-beta` and `-dev`), `vivaldi` (with `-snapshot`), `opera` (with `-beta` and `-developer`), `yandex-browser` (with `-beta`), `thorium` and `falkon`; under `$XDG_DATA_HOME` (default `~/.local/share`), `epiphany` (GNOME Web), `qutebrowser`, `konqueror` and `torbrowser`; and the same browsers' Flatpak homes (`~/.var/app/<app id>`: `org.mozilla.firefox`, `org.chromium.Chromium`, `com.google.Chrome`, `com.brave.Browser`, `com.microsoft.Edge`, `com.vivaldi.Vivaldi`, `com.opera.Opera`, `org.gnome.Epiphany` and the others the module lists) and Snap homes (`~/snap/firefox`, `chromium`, `brave`, `opera`, `opera-beta`, `vivaldi`). Nothing generic is hidden: the browsers' caches (`~/.cache/mozilla`, `~/.cache/chromium`) hold no cookies and stay, and so do the browsers automation tools download and run on throw-away profiles (Playwright's `~/.cache/ms-playwright`, Puppeteer's `~/.cache/puppeteer`). An agent can still run a browser, but not on the person's own profile; Agent Harbor's managed browser profiles live in its own directories and are unaffected. A profile at another path (a `--user-data-dir` the person chose, a portable install) is not covered. The macOS and Windows sandboxes do not hide browser profiles. Test: `test_sandbox_hides_browser_profiles` in [`crates/sandbox-core/src/tests.rs`](../../crates/sandbox-core/src/tests.rs), and `e2e_webui_decision_credentials_are_not_reachable_from_a_sandbox` (`crates/ah-cli/tests/daemon_rest.rs`), which plants a live WebUI cookie in a fixture home's Firefox, Chromium, Chrome, Snap Firefox and Flatpak Chrome stores and proves a real `ah sandbox` cannot read it. _(Operator decision of 2026-11-19, relayed by fm-mgr: "hide them in the sandbox", recorded in Department SaaS Connectors M6, which restores the premise of its decision Q. The masking is in sandbox-core and the shared `sensitive-data` set, which belong to the sandboxing and SDS owners; it was done from the Department SaaS Connectors plan, as the decision directed. Wording and the list agent-proposed, approval pending.)_
- Agent Harbor's configuration and step-up factors are read-only in every posture, because a workload that could write them could widen its own data-source access or enroll a step-up factor of its own on a later launch ([Sensitive-Data-Sources.md § Configuration](../Sensitive-Data-Sources.md#configuration); the path set is `AgentHarborProtectedConfig` in [`ah_domain_types::agent_harbor_state`](../../crates/ah-domain-types/src/agent_harbor_state.rs)). The user configuration directory (`$XDG_CONFIG_HOME/agent-harbor`, default `~/.config/agent-harbor`) is sealed read-only as a whole. A user configuration file elsewhere (`$AH_HOME/config.toml`, the `AH_USER_CONFIG_LOCATION` target, the system file's `user-config-location` target) is bound read-only onto itself. The step-up factor file of the daemon the launch talks to is covered by `/dev/null` like the other state above: the one beside that daemon's database. A launcher whose environment no longer names its daemon names the directory itself (`ProcessManager::with_agent_harbor_daemon_dir`): `ah agent start` resolves it before it removes `AH_HOME` and `AH_DAEMON_DB_PATH` from its environment, and a sandbox job's launcher, which runs with the REST caller's environment, takes it from the database the daemon passes it. Otherwise it is resolved from the launcher's environment in `Database::default_daemon_path`'s order (`AH_DAEMON_DB_PATH`'s directory, else `AH_HOME`, else `$XDG_DATA_HOME/agent-harbor`, default `~/.local/share/agent-harbor`, with a development build's worktree suffix). The other sensitive entries of that directory (its database, keys, recordings) are hidden too, whether or not the workload's environment names it. That daemon loads no other factor file, so no other is created. A missing directory or file of this set is created by the launcher before it forks (the factor file as an empty, valid store, which the daemon loads like a missing one; a configuration file empty, which loads as an empty layer), so the workload cannot create it. When the launch names a daemon directory, the launcher also creates that daemon's connector proposal directory, `connector-proposals/`, before it forks: empty and owner-only (0700), and the launch is refused if it cannot (`ah_domain_types::agent_harbor_state::ensure_connector_proposals_dir`). The directory is hidden like the other state above, and an entry created after the sandbox started would not be, so a workload that can write the daemon's directory could otherwise create the directory and plant an approver credential its owner would adopt. The directory's owner writes the credential inside it, where the sandbox cannot see. The `ah` launchers (`ah sandbox run`, `ah agent start`) go further and initialize the directory and its approver credential before they build any sandbox, refusing the launch if they cannot; this directory is the backstop for sandboxes built elsewhere ([Department-SaaS-Connectors.md § Approval Proposals](../Department-SaaS-Connectors.md#approval-proposals)). The launch creates nothing else: not in another checkout's per-worktree daemon directory, nor in a daemon directory other than its own. Every ancestor of the set that the workload could rename (`~/.config`, `~/.local/share`, `~/.local/share/agent-harbor`, …) is bound onto itself first: a mount point cannot be renamed or removed from its own mount namespace, so the workload cannot move a protected directory aside and put its own in its place. This sealing runs after the writable areas are re-opened, so a workspace at `$HOME` does not re-open it, and it fails closed (`ProcessManager::protect_agent_harbor_config`). Not covered: a protected path, or an ancestor the workload could rename, that is itself a symbolic link (the target is sealed, the link can be replaced; the launch logs a warning), and, in a development build, the daemon directories of other worktrees: an existing factor file there stays hidden, but the workload can create a missing one or move such a directory aside and recreate it, which that worktree's daemon would load when it next starts.

### 5.3 Dynamic read allow‑list (default mode)

- First access to a non‑allowed path **blocks**; the supervisor prompts the human to **approve/deny**.

- Approval takes effect **without restarting** the target process; the access unblocks and succeeds. Denial returns `EACCES/EPERM`.

- Approvals can be persisted to **user / project / organization** policy stores.

### 5.4 Static RO/overlay mode (opt‑in)

- Provide a **read‑only** view with a configurable **blacklist** of sensitive directories and a configurable set of **writable overlays**.

- No interactive gating; intended for trusted or non‑interactive sessions, and the mode used for CI jobs (`ah sandbox --mode static`, the REST direct‑launch `local-sandbox` substrate).

#### 5.4.1 Static‑mode write policy (default‑deny)

Static mode is **default‑deny for writes**: every mount in the sandbox's view is read‑only unless it is on the writable list below. The list is closed; nothing else is writable, including `$HOME`, the workspace's parent directories, `/srv`, `/nix/var`, `/var/tmp`, and any other host mount.

| Writable area                                             | Persists to the host?                                          | Where it comes from              |
| --------------------------------------------------------- | -------------------------------------------------------------- | -------------------------------- |
| The [workspace](Sandbox-Spec.md#workspace-write-boundary) | yes (or into the snapshot, when a snapshot provider is active) | the launch                       |
| `--mount-rw <PATH>` / `rw-paths`                          | **yes**                                                        | explicit operator opt‑in         |
| `/tmp`                                                    | no — private tmpfs, `--tmpfs-size`                             | always (unless `--tmpfs-size 0`) |
| `/dev/shm`                                                | no — private tmpfs, `--tmpfs-size`                             | always (unless `--tmpfs-size 0`) |
| `--overlay <PATH>` / `overlay-paths`                      | no — copy‑on‑write, upper layer discarded at exit              | explicit opt‑in                  |
| Default tool‑cache overlays (below)                       | no — copy‑on‑write, upper layer discarded at exit              | static‑mode default              |
| `/proc`                                                   | n/a — the sandbox's own procfs                                 | always                           |

`/sys` — including cgroupfs — is read‑only, with or without `--allow-containers`. The sandbox's delegated `sbx-*` cgroup directory is owned by the caller and holds the sandbox's own limits, so a writable cgroupfs would let the workload raise `memory.max`/`pids.max` or migrate itself out of its cgroup. A container runtime nested in a static‑mode sandbox must run without cgroup management (for example `podman --cgroups=disabled`). The one exception is opt‑in: a sandbox started with `--allow-nested-sandbox yes` gets a writable `cgroup2` mount at `/sys/fs/cgroup`, rooted in its own cgroup namespace at a delegated `job/` subtree below its limits, which is how a nested `ah sandbox` enforces its own (§31).

**Default tool‑cache overlays.** So that toolchains keep working without making the host's caches writable, static mode lays an ephemeral copy‑on‑write overlay over each of these directories that exists on the host (host contents readable at the usual paths; writes land in a per‑session tmpfs upper layer capped at `--tmpfs-size` and charged to the sandbox's memory cgroup; nothing reaches the host or another sandbox):

- `$XDG_CACHE_HOME` (default `~/.cache`)
- `$CARGO_HOME` (default `~/.cargo`) and `$RUSTUP_HOME` (default `~/.rustup`)
- `$GOPATH` (default `~/go`)
- `~/.npm`, `~/.yarn`, `~/.bun`, `~/.pnpm-store`
- `~/.gradle`, `~/.m2`

An overlay that would contain the workspace or a `--mount-rw` path is skipped (it would shadow that mount), as is one nested inside another overlay. Blacklisted and hidden paths are applied **after** the overlays, so an overlay never re‑exposes them. A path that cannot be overlaid (for example, an overlayfs‑incompatible lower filesystem) stays read‑only: failure is in the safe direction.

**Path classes nested in a hidden path.** A blacklisted path (`--blacklist`, `blacklist-paths`) is hidden by a mount: a directory is covered by an empty tmpfs, a file by `/dev/null`. The sandbox's own binds below it are carried across the cover and re‑attached inside it, each with its class, so a carve-out nested in a hidden directory stays reachable while everything else below that directory is not (`hide_carrying` in `sandbox-core`'s `fs_policy`):

| Below a hidden directory         | Inside the sandbox                                |
| -------------------------------- | ------------------------------------------------- |
| The workspace                    | readable; writable unless `--read-only-workspace` |
| `--mount-rw <PATH>` / `rw-paths` | readable and writable                             |
| `--mount-ro <PATH>` / `ro-paths` | readable, not writable                            |
| Anything else                    | absent: the directory shows only the carve-outs   |

`--mount-ro` binds a path read-only onto itself, sealed after the writable areas are re-opened, so a writable area containing it cannot re-open it; it works in either posture. This is how one session is shown its own directory of a root that holds every session's data: `--blacklist ROOT --mount-ro ROOT/<own>`. Only the static posture hides a blacklisted path, so `ah agent start --blacklist` and a REST task's `blacklist-paths` need it and are refused without it, as they are off the Linux sandbox and for an agent launched over ACP, rather than started without the hiding; each entry must be an absolute path without a `.` or `..` component (a `~` is not expanded: the sandbox's `HOME` is a managed directory). Test: `carve_outs_under_a_hidden_root_keep_their_class_and_hide_their_siblings` in [`crates/sandbox-core/tests/session_sandbox_e2e.rs`](../../crates/sandbox-core/tests/session_sandbox_e2e.rs), a real static sandbox, with a control that reads the hidden sibling when nothing is hidden.

**Host session IPC is hidden — in every posture.** A read‑only mount does not stop `connect(2)` on a Unix socket, and the network namespace does not cover filesystem sockets. Static **and dynamic** mode therefore mount an empty private tmpfs over the host user's runtime directory (`/run/user/<uid>`, and `$XDG_RUNTIME_DIR` when it differs) and over `/run/dbus`. Without this, `systemd-run --user` over the user bus starts processes on the host outside the sandbox — outside its PID namespace, which is what Agent Harbor's kernel attestation of an unsandboxed peer rests on — and `ssh-agent`, keyring, rootless Podman (`podman/podman.sock`), a user's `tmux` server and similar sockets are usable. In dynamic mode the tmpfs stays writable, so tools that keep runtime state under `$XDG_RUNTIME_DIR` get a private one. The sandbox's own endpoint under those directories — the AgentHarborFS interpose runtime directory — is carried across explicitly. The Nix daemon socket stays reachable (see §8/§22).

**The daemon's own endpoints are hidden — in every posture.** Hiding the runtime directory hides the daemon's control socket only where it lives there. A daemon with its own `AH_HOME` keeps its control socket (`daemon.sock`), ACP socket (`acp.sock`) and PID file (`server.pid`) in `$AH_HOME`, and an `AH_HOME` outside every hidden directory (`~/.agent-harbor`, unlike one under `/tmp`) is visible, read‑only, to the workload; a read‑only view does not stop `connect(2)`. Since 2026-11-25 these three are part of the hidden Agent Harbor state (§5.2) in every state root, and the root of the daemon the launch belongs to (`ProcessManager::with_agent_harbor_daemon_dir`) is covered even when the workload's environment no longer names it. The workload needs none of them: it is handed the task‑manager socket, which such a daemon binds in its `run/task-manager/` leaf, carried below ([Auto-Daemonization.md](../Auto-Daemonization.md) AD-AREQ10; [Sensitive-Data-Sources.md](../Sensitive-Data-Sources.md) SDS1, note of 2026-11-25). The control socket also refuses a sandboxed peer every request that steers a session or starts or reconfigures work ([Halt-Discovery.md § "Investigation of silent sessions"](../Halt-Discovery.md#investigation-of-silent-sessions)). Since 2026-11-27 the state root itself is hidden whole (§5.2), so an endpoint that does not exist when the sandbox starts is covered too: one bound by a daemon that starts during the session, also in a root that did not exist at launch (the launcher creates it first), and one a restarting daemon unlinks and binds again, or a PID file it renames over the old one (which would detach a cover made over the entry, Linux 3.18 and later). The same holds for the Background Process's `ah-background.sock` and `ah-background.lock` beside `server.pid`, which the hidden set also names since that date, and for the directory the control and ACP sockets fall back to when `XDG_RUNTIME_DIR` is unset (`~/.local/share/agentharbor`, §5.2). The transition path `$AH_HOME/task-manager.sock`, which older clients still use, is hidden with the root, except when the launch hands it to the workload as its task‑manager socket (an `AH_HOME` too long for the `run/task-manager/` socket path): then that one socket is carried across the root's tmpfs as a read‑only bind of the path, which the workload can connect to but not unlink, replace or bind over, and the rest of the root stays hidden. The bind is of the socket the daemon had bound at launch: a daemon that unlinks and binds it again during the session detaches the bind, and the new socket is not reachable from that sandbox, so such a session loses its task‑manager connection rather than the root's privacy. Not covered: a control or ACP socket, PID file, or Background Process socket or lock that an override moves out of the state roots (`AH_SOCKET_DIR`, `AH_DAEMON_CONTROL_SOCK`, the daemon's `--control-sock`, `AH_DAEMON_PID_FILE`, `AH_BACKGROUND_LAUNCHER_SOCK`, `AH_BACKGROUND_INSTANCE_LOCK`) into a directory no hidden path covers ([issue](https://github.com/agent-harbor/agent-harbor-pm/blob/latest/issues/2026-11-28-a-linux-sandbox-does-not-hide-daemon-endpoints-that-an-override-moves-out-of-the-state-roots.md)); the endpoints in a root that is not hidden whole (§5.2: a root the launch grants itself, the user's or the workload's `HOME`, a root the launcher skipped or could not create, a daemon directory outside every root), where only those that exist at launch are covered (deliberate, [tracked](https://github.com/agent-harbor/agent-harbor-pm/blob/latest/issues/2026-11-28-three-cases-the-linux-sandbox-deliberately-leaves-to-entry-by-entry-hiding.md)); the fallback directory `/tmp/io.agentharbor` (`/tmp/io.agentharbor/<worktree suffix>` in a development build), where the daemon binds its control and ACP sockets when the preferred path is too long for `sun_path` (`ah_server::paths::default_control_socket_path`, `ah_acp_bridge::default_uds_path`): the private `/tmp` (§5.1) hides the host's `/tmp` with everything in it, whenever it is created, but with `tmpfs_size = "0"` (or no `/tmp` on the host) the host's `/tmp` stays visible and no hidden path names that directory, so its sockets are reachable whenever they are bound ([issue](https://github.com/agent-harbor/agent-harbor-pm/blob/latest/issues/2026-11-28-with-the-private-tmp-disabled-a-linux-sandbox-can-reach-daemon-sockets-in-tmp-io-agentharbor.md)); a daemon directory inside a path carried across a root (another worktree's daemon directory as the working directory or a `--mount-rw` path), which comes with everything below it, its endpoints included: the launch logs a warning when a carried path, or a directory directly below it, holds `daemon.sqlite` or a daemon endpoint name, and does not refuse it (deliberate, [tracked](https://github.com/agent-harbor/agent-harbor-pm/blob/latest/issues/2026-11-28-three-cases-the-linux-sandbox-deliberately-leaves-to-entry-by-entry-hiding.md)); when an endpoint directory the launch carries is the root itself, a handed socket in it with a name other than `task-manager.sock`: sandbox-core is given the endpoint directories, not the socket paths, so only `task-manager.sock` is carried and another socket there is hidden with the root (the launch logs a warning when the root holds no `task-manager.sock`; [issue](https://github.com/agent-harbor/agent-harbor-pm/blob/latest/issues/2026-11-28-a-handed-task-manager-socket-not-named-task-manager-sock-is-hidden-with-its-state-root.md)); and a session's scoped endpoint directory created after the sandbox started in a carried `run/task-manager/`, which this sandbox sees ([issue](../../issues/2026-10-14-a-session-started-after-a-sandbox-shows-its-endpoint-directory-in-that-sandbox.org)). Tests: `test_sandbox_hides_the_daemon_endpoints_of_a_visible_state_root`, `test_sandbox_hides_daemon_endpoints_bound_after_it_starts`, `test_sandbox_hides_a_root_whose_transition_socket_it_carries`, `test_sandbox_hides_state_roots_absent_at_launch`, `test_sandbox_hides_a_symlinked_state_root_whole_and_carries_resolved_grants` and `test_sandbox_keeps_a_daemon_directory_outside_the_state_roots_visible` in [`crates/sandbox-core/src/tests.rs`](../../crates/sandbox-core/src/tests.rs), with the unit tests of `whole_root_hiding_blocker`, `ensure_state_roots_exist` and `linux_state_roots_to_hide`, and, through a real `ah agent start` under a real `AH_HOME` daemon, `test_a_sandboxed_launch_cannot_reach_the_endpoints_of_a_visible_ah_home_daemon` in [`tests/e2e-tests/launcher-commands/tests/launcher_acp_recorded_route.rs`](../../tests/e2e-tests/launcher-commands/tests/launcher_acp_recorded_route.rs). They pass on Linux (`nixos-ci-bare-003`, 2026-11-28, `a6fef0a1e5e` with the change applied, landed as `7494772871f`): each new test fails without the change it tests and passes with it, the whole `sandbox-core` package passes (186 run, 186 passed, 1 skipped), and so does the launcher test.

**Root‑run daemons are hidden — in every posture.** The workload keeps the caller's supplementary groups, so a socket the caller may use on the host it may use from inside: the root‑run Podman (`/run/podman/podman.sock`), Docker and containerd sockets, libvirt's (`/run/libvirt/libvirt-sock`), Incus's and LXD's (`/var/lib/incus/unix.socket`, `/var/lib/lxd/unix.socket`), systemd's `io.systemd.Manager` and `private` sockets. Each is a root‑equivalent way to start a process on the host, outside the sandbox. Every posture therefore hides the host's `/run` behind an empty private tmpfs — after the session runtime directory and `/run/dbus` below it, whose empty mounts it carries across — and the Incus and LXD directories outside it. Of the host's `/run` only these stay visible, as the host has them (a symlink stays a symlink), none of them a way to start a process: the NixOS system profile (`current-system`, `booted-system`), the setuid wrappers (`wrappers`, which `NO_NEW_PRIVS` runs unprivileged), the GPU driver libraries (`opengl-driver`, `opengl-driver-32`), the name‑service cache (`nscd`, which only answers lookups and which an isolated network hides), Container Device Interface specifications (`cdi`), and the file `/etc/resolv.conf` resolves to when it points into `/run`. The sandbox's own endpoints below `/run` (the endpoint directories above, the AgentHarborFS interpose runtime directory, the init files such as `/run/ah/sandbox-context`) are carried across too. This holds whatever `--allow-containers` and `--allow-kvm` say: a sandbox that allows containers or VMs gets rootless ones inside it (§9, §23), never the host's root daemon. The fs‑snapshots daemon socket (`/run/agentharborfsd`) is carried read‑only in the dynamic posture only — an agent's snapshot hooks run `ah agent fs snapshot` inside its sandbox, and the daemon authorizes each request itself; in static mode it is **not** carried, so `ah agent fs snapshot` is unavailable from inside the sandbox.

**Agent Harbor endpoint directories are read‑only — in every posture.** The directory of each Agent Harbor socket the workload is handed (the task manager's, the command‑trace server's, the recorder's session and snapshot‑notification sockets, the notification socket and the recorder's notification sink, the supervisor‑notification and session‑fork endpoints) is carried across the hidden runtime directory and the private `/tmp`, then sealed read‑only after everything else, so the workload can connect to those sockets but cannot bind, replace or unlink one: a sandboxed process must never be able to put a listener where an unsandboxed Agent Harbor client connects. A requested directory whose carrying would re‑expose something hidden or private (the runtime directory itself, `/tmp`, a blacklisted path) or seal the workspace is not carried, and its sockets are unreachable — the failure is in the safe direction. Agent Harbor therefore keeps each socket it hands a workload in a directory that can be carried: a daemon under `AH_HOME` binds its task‑manager socket in `$AH_HOME/run/task-manager/`, an owner‑only leaf that holds nothing else and is what is carried, because `$AH_HOME` itself contains the agents' writable managed homes and is not carried, and `$AH_HOME/run/` holds other runtime state (the crash‑recovery leases and the recorders' background‑process control sockets) ([Auto-Daemonization.md](../Auto-Daemonization.md) AD-AREQ10). Inside a carried endpoint directory only this launch's own endpoint directories stay: every other subdirectory present at launch is hidden behind an empty tmpfs, so the task‑manager socket's directory, which holds every session's scoped endpoint directories (`rec-*`, `trace-*`, `fork-*`, `notify-*`, `sink-*`, `sup-*`), shows a sandbox only its own. A component that must deliver data from inside the sandbox to an Agent Harbor listener therefore connects out to a listener the unsandboxed side bound, rather than binding one for it to connect to: the request capture's notifications reach the recorder this way ([LLM-Request-Capture.md](../LLM-Request-Capture.md) § "The notification sink"). Clients additionally verify the listener ([Auto-Daemonization.md](../Auto-Daemonization.md) § "The two-process model").

**Blacklist.** Each `--blacklist <PATH>` is hidden: a directory gets an empty tmpfs, a file is covered by `/dev/null`.

**Read‑only binds.** Each `--ro-bind <SRC> <DEST>` / `readonly-bind-mounts` entry replaces what the workload sees at `DEST` with `SRC`, like `bwrap --ro-bind`. The clone is made read‑only (`mount_setattr(MOUNT_ATTR_RDONLY)`) **before** it is attached, so the new mount is never writable, not even briefly, and it is sealed again after the writable areas are re‑opened, so a `DEST` inside the workspace stays read‑only too. `DEST` must already exist and be its own canonical path: the sandbox never creates a mountpoint on the host filesystem for it, and never lets `mount(2)` follow a symbolic link to a file other than the one named. This is not a writable carve‑out and does not appear in the table above. It **fails closed** in both postures — a non‑canonical, missing or type‑mismatched `DEST`, a missing `SRC`, or a configuration without a mount namespace aborts the launch rather than running the workload with the original file still in place. [Agent-Safety-Prompts.md](../Agent-Safety-Prompts.md) § Testing uses it for defence layer 4: recording stubs bound over `/usr/bin/rm` and friends make an absolute `/bin/rm -rf /` as inert as a `PATH` lookup.

**Sealing and its guarantees.** Sealing is one `mount_setattr(2)` call on `/` with `AT_RECURSIVE` and `MOUNT_ATTR_RDONLY`, after every other mount is in place. The writable areas are then made read‑write again, each as its own mount (bind‑mounted onto itself first, so clearing the flag never widens to the containing filesystem). The workload runs with an empty capability bounding set and `NO_NEW_PRIVS`, so it cannot remount. A nested user namespace it creates receives the mounts **locked** (`MNT_LOCK_READONLY`, `MNT_LOCKED`), so it cannot remount them read‑write or unmount a hiding tmpfs. Sealing, the private `/tmp` and the IPC hiding **fail closed**: the launch aborts instead of running a partially sealed workload. This requires Linux ≥ 5.12 (`mount_setattr`).

Dynamic mode keeps the host view writable where DAC allows (interactive agent sessions write their own state under `$HOME`), applies `readonly-paths` (by default `/etc`, `/usr`, `/bin`, `/sbin`, `/lib`, `/lib64`), and leaves write gating to the supervisor (§5.3). It hides host session IPC and the root‑run daemons and seals Agent Harbor's endpoint directories exactly as static mode does (above).

#### 5.4.2 Host endpoints carried into a sandbox `[status:approved]`

> Approved, 2026-12-06, by the operator, Zahary Karadjov (relayed by
> rq-reform-mgr). Proposed 2026-12-01, restated 2026-12-04 as a generic
> mechanism. Verified by experiment on 2026-12-01 with an identity-mapped user
> namespace, a private `/run` and the `runquota` preset's settings
> (runquota 0.1.3). A client inside the namespace leased through the carried
> socket, and the daemon recorded `foreign_pid_namespace = true` with the
> host-translated pid. The socket could not be unlinked from inside.

Every posture hides the host's `/run` (§5.4.1), so a host service's socket is
invisible in a sandbox unless the sandbox carries it in. A host opts in by
configuring a host integration
([Configuration § Sandbox host integrations](../Configuration.md#sandbox-host-integrations)).
For each integration of the launch, the setup helper carries **that socket
and nothing else**:

1. **Where it appears.** It creates the integration's `directory` in the
   sandbox's private `/run` (or the private tmpfs that holds it). The
   directory is mode `0750`, owned by the workload's uid and primary gid as
   the identity map shows them inside.
2. **How the socket gets there.** It binds the configured socket's **inode**
   onto `<directory>/<socket-name>`. The source is the configured socket,
   never its directory, so nothing else in the host's rendezvous directory
   becomes visible.
3. **Sealing.** It seals the directory read-only with the other endpoint
   directories. The workload can `connect(2)` but cannot unlink, rename or
   bind over the socket.
4. **The client's environment.** It sets the integration's `env`, with the
   placeholders filled. `{uid}` and `{gid}` are the workload's own ids **as
   numbers**. A client that checks the directory it connects through against
   an expected owner can be given these: inside a user namespace, the host
   service's own account and group show as the overflow ids, so a check
   against the host's names would refuse a correctly carried socket. Naming
   the workload's own ids does not weaken such a check: the directory was
   made by the setup helper in a tmpfs only this sandbox sees, and it is
   sealed.

Why a carried inode and not a forwarding proxy:

- The workload keeps the caller's supplementary groups. The kernel's
  permission check at `connect(2)` is therefore exactly the host's: a socket
  whose group admits only certain accounts admits the workload only if the
  caller is a member.
- The service sees the client itself as the peer. It can judge the client's
  pid and user namespaces from `/proc` and its peer credentials, and watch the
  real process, with no proxy process in between.

The integrations are **host configuration only**. They are read from the
system and managed layers, like the other daemon-wide keys
([Configuration § Key scopes](../Configuration.md#key-scopes-daemon-wide-and-task-scoped-keys)).
Neither a workspace file nor an environment variable nor a REST request can
name one, so no caller can point a sandbox at another socket. A configured
socket that is missing at launch is reported and not carried, and the launch
proceeds without it unless the integration is `required`. A sandbox with no
integration runs exactly as before.

The `runquota` preset
([Configuration § The `runquota` preset](../Configuration.md#the-runquota-preset))
is one such integration. It fills these settings for RunQuota's client,
whose directory check reads `RUNQUOTA_ENDPOINT_OWNER_UID` and
`RUNQUOTA_ENDPOINT_GROUP`.

---

### 5.5 Discard branches: writes the host would allow `[status:approved]`

> Approved, 2026-12-06, by the operator, Zahary Karadjov (relayed by
> rq-reform-mgr). Proposed 2026-12-04. Realizes
> [Agent Harbor Sandboxing Strategies §3.1](Agent-Harbor-Sandboxing-Strategies.md#31-the-sandbox-never-blocks-development-progress-statusapproved)
> on Linux.

Every posture applies it: static mode, dynamic mode and the REST
`local-sandbox` jobs. §5.4.1's writable list and its default‑deny stay, but
"read‑only" in them changes meaning for user‑writable paths, as listed under
"What changes in this document" below.

**Discovery.** Before it builds the mount namespace, the launcher, running as
the launching user, reads its own `/proc/self/mountinfo` and keeps each mount
that is:

- mounted read‑write (no `ro` in the mount or superblock options);
- not under a path the sandbox already handles: the workspace, a designated
  writable host directory, `/tmp`, `/dev/shm`, a hidden path (§5.2, §5.4.1)
  or an Agent Harbor endpoint directory;
- of a local, disk‑backed filesystem type. Excluded: `proc`, `sysfs`,
  `cgroup2`, `devtmpfs`, `devpts`, `mqueue`, `tracefs`, `debugfs`,
  `securityfs`, `bpf`, `pstore`, `efivarfs`, `fusectl`, `configfs`,
  `binfmt_misc`, `autofs`, `tmpfs` and `ramfs` (a host tmpfs other than
  those the sandbox replaces is covered by an overlay on a private tmpfs,
  below, not branched), `overlay` (already a copy‑on‑write view, covered by
  an overlay), `nsfs`, and the network filesystems (`nfs`, `nfs4`, `cifs`,
  `smb3`, `9p`, `ceph`, `glusterfs`, `fuse.sshfs`, `afs`), whose writes the
  sandbox cannot branch and which get the overlay fallback;
- **writable by the launching user**: the user can write the mount's root,
  or the user owns it, or a bounded probe finds a directory in it that the
  user can write. The probe is `faccessat(…, W_OK, AT_EACCESS)` as the
  launching user on the mount root, on the user's own directories that lie
  in the mount (`$HOME`, the XDG base directories, `$TMPDIR`), and on each
  directory down to a fixed depth below the mount root (default 2), stopping
  at mount boundaries. The first writable directory found is the mount's
  **witness**. A mount with no witness is left as the host has it: the user
  cannot write its top levels on the host either.

The probe's depth is configuration (`sandbox.discard.probe-depth`). A
user‑writable directory deeper than the probe in a mount with no witness
higher up is the residue: it stays read‑only, and the launch log names the
mount so the operator can raise the depth or designate the directory.

**Branching.** For each discovered mount, the launcher picks the first
mechanism that applies:

1. **ZFS**, when the ZFS snapshot provider is in use and the mount is a ZFS
   dataset: the privileged daemon snapshots the dataset and clones it as a
   discard branch, for this sandbox, after checking that the launching user
   may branch it (Privileged Daemon, "Discard branches of writable
   datasets"). All of a launch's datasets are snapshotted in one atomic
   `zfs snapshot` so they share one point in time.
2. **Btrfs**, when the Btrfs provider is in use and the mount is a Btrfs
   subvolume: a writable snapshot of the subvolume, through the same daemon
   and the same check.
3. **Overlay** for every other discovered mount: an overlayfs whose lower
   layer is the host mount and whose upper and work directories are in the
   sandbox's private state (a tmpfs capped at `--tmpfs-size` for small
   mounts, or the session state directory on disk when
   `sandbox.discard.overlay-upper = "disk"`). This generalizes the default
   tool‑cache overlays of §5.4.1, which become this rule's instances.
4. **AgentHarborFS** where overlayfs cannot stack on the lower filesystem.
5. **None**: the mount stays read‑only, and the launch reports it
   (Strategies §3.1).

The branch (or overlay) is bound over the original mount point in the
sandbox's mount namespace, before sealing, with `nosuid` and `nodev`, so
paths stay where the developer expects them. Mounts nested inside a branched
mount are re‑attached on top of it, each with its own treatment. Hidden paths
and sealed endpoint directories are applied after the branches, so a branch
never re‑exposes them, as §5.4.1 already requires for overlays.

**Bounds.** `sandbox.discard.max-branched-datasets` caps the datasets and
subvolumes one launch branches (default 16). Branching time and teardown grow
linearly with the count; on a file‑backed test pool each clone and its
teardown take a large fraction of a second. Past the cap, the remaining
discovered mounts get the overlay. The daemon applies its own per‑principal
cap on live discard branches (Privileged Daemon). A mount that holds many
child datasets is branched per mounted child, never with `zfs snapshot -r`
over children that are not mounted in the sandbox's view.

**Space.** A clone costs nothing until written. Its snapshot pins the blocks
that the host later frees on the source dataset while the sandbox lives, so
a long session on a busy dataset holds space. The status of a sandbox shows
the space each discard branch's snapshot holds (`used` of the snapshot plus
the clone's `written`).

**Teardown.** The sandbox's teardown destroys each clone, then its snapshot,
through the daemon, after the mount namespace is gone. Destroy failures are
retried by the orphan reclaim, never left to accumulate silently.

**What changes in this document.** These earlier statements are superseded as follows:

- §5.1 "Flip the majority of the tree to read‑only": the tree is sealed
  read‑only, and every discovered user‑writable mount is then re‑opened
  writable on its discard branch. Paths the user cannot write stay
  read‑only.
- §5.1 "Optionally use overlayfs…": overlays become one realization of
  discard branches, not an option.
- §5.4 "Provide a read‑only view…": a copy‑on‑write view of what the user can
  write, and a read‑only view of the rest.
- §5.4.1 "default‑deny for writes… nothing else is writable, including
  `$HOME`, the workspace's parent directories, `/srv`, `/nix/var`,
  `/var/tmp`": default‑deny now means nothing else **reaches the host**.
  Those paths, where the user can write them on the host, are writable on a
  discard branch. `/nix/var` is not user‑writable on a multi‑user Nix
  install, so it stays read‑only there.
- §5.4.1's writable‑areas table gains a row: "Any other path the launching
  user can write — no, discard branch (§5.5) — always".
- §5.4.1 "Default tool‑cache overlays": kept as the overlay rule's
  instances; a tool cache on a branched dataset is covered by the branch.
- §5.4.1 "A path that cannot be overlaid … stays read‑only: failure is in the
  safe direction": unchanged in effect, but reported (§5.5, case 5).
- §5.4.1 "Host session IPC is hidden": unchanged, except that the private
  tmpfs over the runtime directory is writable in static mode too.
- §5.4.1 "Root‑run daemons are hidden", "The daemon's own endpoints are
  hidden", "Agent Harbor endpoint directories are read‑only", the blacklist,
  read‑only binds and sealing: unchanged; they are the security floor of
  Strategies §3.1.
- §5.2 Agent Harbor's protected configuration: unchanged, read‑only.
- §29 session sandboxes: their read view (`DEFAULT_SESSION_READABLE_PATHS`)
  shows only system paths that a user cannot write, so nothing in it is
  branched. Their boundary is a hidden read view, not a writable illusion, and
  that stays.
- Dynamic mode (§5.4.1, last paragraph): it already leaves user‑writable host
  paths writable **on the host**. Under §5.5 those writes go to discard
  branches instead, except under the workspace and designated directories.
  This changes what an interactive agent session keeps: its own state under
  `$HOME` no longer persists unless that directory is designated, so Agent
  Harbor designates the directories its agents need to keep (open question).

**Open questions.**

- **Decision needed (operator).** Dynamic mode today writes `$HOME` on the
  host. Under §5.5: (a) Agent Harbor designates each agent's own state
  directories (for example its configuration and session history under
  `$HOME`) as writable host directories, and everything else is discarded
  [recommended]; (b) dynamic mode keeps writing the host, and §5.5 applies to
  static mode only.
- **Decision needed (developer).** The probe depth default (2) and the
  branch cap default (16): confirm, or set them from measurements on the
  target hosts.

**Tests that gate it.** Each fails on the current tree, where the write
fails with `EROFS`, and passes after.

- `t_static_sandbox_write_to_user_writable_home_lands_in_discard_branch`
  (`crates/ah-cli/tests/`): a static sandbox writes a new file in `$HOME`
  outside every designated directory. The write succeeds and the file is
  readable inside. After exit the host has no such file. Negative controls:
  a write to the workspace persists; a write to `/etc`, which the user
  cannot write on the host, fails as on the host; `~/.ssh` stays hidden;
  Agent Harbor's protected configuration stays read‑only.
- `t_zfs_writable_dataset_is_branched_at_startup_and_destroyed_at_exit`, on
  the ZFS test dataset only: the test creates a child dataset owned by the
  user and mounts it, launches the sandbox, and writes in it. Inside, the
  write succeeds. On the host, the dataset is unchanged and one clone and
  one snapshot of it exist while the sandbox lives. After exit, neither
  exists. Negative control: a sibling child dataset owned by an unused uid
  with mode `0700` is not branched, and a write to it fails as on the host.
- `t_branch_cap_falls_back_to_overlay`: with
  `sandbox.discard.max-branched-datasets = 1` and two writable child
  datasets, one is branched and the other overlaid; both accept writes and
  neither reaches the host.
- `t_rest_job_discard_branches_destroyed_on_delete`: a `local-sandbox` job
  writes under `/var/tmp`, and after `DELETE` no branch or overlay state of
  the job remains.
- `t_unbranchable_user_writable_path_is_reported`: a user‑writable mount on a
  filesystem no mechanism can cover stays read‑only, and the launch log and
  the sandbox status name it.

## 6) Process & debugging requirements

- **Debugging enabled by default**; must be confined to **in‑sandbox processes only**.

- Support `ptrace`/debuggers under constraints:
  - PID + user namespaces scope tracing to the sandbox.

  - Host `yama` setting respected (e.g., `ptrace_scope=1`); `PR_SET_PTRACER` used as needed.

  - Option to disable debugging globally (`--no-debug`) or per session.
    No Linux launch path denies `ptrace`, so `debug = false`
    (`--debug no`) is refused before launch with exit code `2`
    (`sandbox_field_not_enforced`), naming `process.debug`, rather than
    accepted and ignored
    ([Sandbox-Spec § Backend admission](Sandbox-Spec.md#backend-admission)).
    So is a `mmap-exec` policy other than `allow`, or an allowlist, which no
    Linux launcher reads (`process.mmap_exec`).

- Prevent tracing/inspection of the supervisor/helper (they run outside and are non‑dumpable).

- **A sandbox dies with the launcher that asked for it.** The workload's PID‑namespace init is the launcher's _grandchild_, behind the setup helper (`agent-harbor-sandbox-setup`, which stays outside the namespace and waits for the init), so killing the launcher alone tears nothing down: the setup helper is reparented and the workload runs on. A launcher that requests the launcher lifecycle (`Sandbox::with_launcher_lifecycle`; the supervised lifecycle does the same) gets `PR_SET_PDEATHSIG(SIGKILL)` on the setup helper and on the namespace init, each re‑armed after the credential changes that clear it, so a `SIGKILL`ed launcher takes the whole namespace down with it. `sbx-helper`, `ah branch exec` and `ah sandbox` request it; `ah agent start`, which handles its own signals, requests only the death half (`Sandbox::dying_with_launcher`). An `ah` that relaunched itself into a delegated cgroup scope arms the same death signal on the relaunched `ah`, so a `SIGKILL`ed outer `ah` ends the chain too. A setup helper found reparented to init or to the user's `systemd` (its launcher died without these guarantees) is an orphan: the leak GC and the start of every `ah sandbox` run end it, namespace init first ([Task-Resource-Management.md § Owner death and the leak GC](../Task-Resource-Management.md#owner-death-and-the-leak-gc)).

---

## 7) Networking requirements

- **Default:** loopback only; **no egress** and **no inbound**.

- **Opt‑in egress:** provide NAT via **slirp4netns** (no‑sudo) or veth/bridge (privileged setup); still no inbound by default.

- **slirp4netns is confined.** slirp4netns is a process on the host that parses every packet the sandbox sends, so a memory‑safety bug in libslirp runs code on the host: as slirp4netns's uid (the launcher's, or nobody's for a root launcher; see _Never root_ below), in the host's network namespace, where slirp4netns opens its connections. A launch that asks for internet access therefore runs it as follows, and refuses the launch (as agent-harbor#647 refuses a network setup it cannot honour) when it cannot:
  - _By absolute path, through root‑controlled entries._ It is found as every network helper a launch runs is (`ip`, `nft`; §3, `sandbox-core` `process::network_helpers`): over the absolute entries of the launcher's `PATH`, then the system directories, a candidate counting only when root controls every entry on the way to it (each directory, each symbolic link and the file). A relative entry (`bin`, `.`, the empty entry), which resolves against a working directory the workload may write, never counts, and neither does a directory another user can write. The launch probes and executes the file it found by that path, with a fixed environment; nothing is run by bare name.
  - _With its own confinement._ Its `--help` must list `--enable-sandbox` and `--enable-seccomp` (slirp4netns v0.4.0+), and it runs with both: a mount namespace of its own whose root is an empty read‑only tmpfs holding `/etc` and `/run` read‑only, its capabilities dropped but `CAP_NET_BIND_SERVICE`, and a seccomp filter that kills `execve`, `ptrace`, `process_vm_*`, `mount`, `setns`, `unshare` and the rest of its list. All of this is in place before it reads a packet; it reports ready (`--ready-fd`, within 15 s) only after. It runs in PID mode on an anchor process in the sandbox's network namespace, whose user namespace (nested in the sandbox's for a non‑root launcher) maps slirp4netns's ids to root, which slirp4netns's sandbox step needs. It has no API socket and no port forwards.
  - _Never root_ (SEC-561). slirp4netns's sandbox step drops its capabilities but not its uid, so a root slirp4netns would stay root on what its sandbox leaves it (`/etc`, `/run`) and could signal every root process. A root launcher therefore runs it as nobody (uid and gid 65534, no supplementary group). (The launch's `--help` and `--version` probes of the binary run as the launcher before it: they read their arguments only, never a packet.) Before its exec it keeps `CAP_SYS_ADMIN` and `CAP_SYS_PTRACE` in its ambient set: its tap helper needs the first to enter the sandbox's user namespace, which root owns (where it then holds `CAP_NET_ADMIN` to create `tap0`), and both its processes need the second to open the anchor's `/proc/<pid>/ns` entries (the anchor is a copy of the launcher, not dumpable). Both are gone when its main process enters the anchor's user namespace, before its sandbox step and before it reads a packet: entering a user namespace leaves capabilities in that namespace only and clears the ambient set. That user namespace is a child of the launcher's that nobody owns: the anchor, root until then, makes itself not dumpable and takes nobody's uid as its effective one (keeping root as its real and saved uids and `CAP_SYS_ADMIN`, so the creation needs no unprivileged user namespaces) before it creates it, and the launcher maps nobody to root in it (`0 65534 1`, `setgroups` denied). nobody owns it because a process that enters a user namespace another uid owns loses its parent‑death signal, and slirp4netns must die with its launcher. A root launcher whose user namespace does not map nobody (or maps it to its parent's root) is refused internet access rather than running slirp4netns as root. The root of a user namespace whose root is a user of its parent's (`unshare --map-root-user` run by a user) runs slirp4netns as that root, as before: it is that user outside. Non‑root launchers are unchanged. The decision reads only the launcher's own `uid_map`: a parent namespace that maps a non‑root id to the host's root is not seen. All root launches of slirp4netns share nobody's uid, so a compromised one may signal another launch's slirp4netns, or any process of nobody's, and be signalled by them. Once in its user namespace, which nobody owns, it may also be traced by any process of nobody's where the Yama ptrace scope allows it (0), as a non‑root launcher's may be by the launcher's other processes; before that its capabilities refuse it. A uid of their own per launch would close both. _(Agent-proposed amendment for SEC-561; approval pending.)_
  - _Under the launch's socket filter_ (SEC-464). slirp4netns's own filter is a denylist that allows `socket` and `connect`, and a read‑only `/run` does not stop `connect` on a Unix socket there. The launch therefore installs a seccomp filter of its own on slirp4netns before it execs (`sandbox-core` `process::slirp4netns_confinement`), stacked with slirp4netns's own; the kernel takes the stricter answer. `socket` creates `AF_INET` sockets only, and every other family fails with `EAFNOSUPPORT`, `AF_INET6` among them: slirp4netns runs without `--enable-ipv6`, so the guest has no IPv6, libslirp drops the guest's IPv6 frames and forwards its DNS to an IPv4 nameserver of the host's, and an IPv6 socket could only be a compromised slirp4netns's way to the host's IPv6 LAN or to `fd00:ec2::254`. The `IPPROTO_IPV6` socket options are refused with it. `socketpair` creates only the `AF_UNIX` `SOCK_STREAM` pair slirp4netns hands its tap helper, since a datagram pair could be sent to any Unix datagram path. `io_uring_*` (which opens and connects sockets of its own), the keyring calls and the calls that reach into another process (`pidfd_open`, `pidfd_getfd`, `ptrace`, `process_vm_*`: a non‑root launcher runs slirp4netns as its own uid, so these would reach the launcher's descriptors) fail with `EPERM`. A system call of another ABI (x32, i386 `int 0x80`, whose `socketcall` hides its arguments) kills it. Families and types are compared on the low 32 bits, as the kernel reads them. No Unix socket of the host is within its reach, by path or abstract: the session and system buses (`StartTransientUnit` runs commands outside every sandbox), the Docker socket, agent sockets. Nor is netlink or vsock.
  - _Within its host‑reach policy_ (SEC-464). The socket filter also sends slirp4netns's `connect`, its `sendto` that names a destination and its `sendmsg` to a broker thread of the launcher (`SECCOMP_RET_USER_NOTIF`, `sandbox-core` `process::slirp4netns_host_reach`). The broker copies the address (and the datagram) out of slirp4netns, checks that the call is still pending, decides on its own copy, and makes the call itself on slirp4netns's socket (`pidfd_getfd`) with that copy, so slirp4netns cannot change the address between the check and the call; it never lets such a call go on in slirp4netns (`SECCOMP_USER_NOTIF_FLAG_CONTINUE`, which `seccomp_unotify(2)` warns cannot carry a security policy). It refuses, with `EACCES`, the host's loopback (`127.0.0.0/8`, `::1`) and unspecified addresses, every address the host's interfaces hold at launch, link‑local addresses and the cloud metadata services (`169.254.0.0/16`, `fe80::/10`, `169.254.169.254`, `169.254.170.2`, `fd00:ec2::254`, `100.100.100.200`, `168.63.129.16`), the host's LAN (every prefix on‑link at one of its interfaces, each address's prefix in public space as in private, and the far end of each point‑to‑point link with the prefix around it), the LAN ranges (RFC 1918, `100.64.0.0/10`, `fc00::/7`), multicast, broadcast and the reserved ranges; an IPv4‑mapped or NAT64 address is judged by the IPv4 address it carries. The host's addresses and prefixes are read when the launch starts (`getifaddrs(3)`), and a host whose interfaces cannot be listed is refused internet access, since an empty list would leave its public addresses and its LAN open. It allows three kinds of host destination: port 53 of the nameservers of the host's `/etc/resolv.conf` (TCP and UDP; `127.0.0.1` and `::1` when it lists none, as libslirp then uses), the launch's DNS upstream (the address and port the in‑netns filtering resolver of EX8b forwards to), and TCP to `127.0.0.1` on the host loopback ports the launch names. An address or range the launch admits by name stays reachable when it is private, on the host's LAN or one of the host's own addresses: the egress allowlist's addresses and networks, which admit the workload too; the ranges a launch admits slirp4netns alone to (`ProcessManager::with_host_reach_admissions`), which install no allowlist; and the private destinations below. No admission opens the host's loopback, an unspecified or link‑local address or a metadata service: these are refused before any admission is read, so an IP literal in an allowlist (an Extra that declares `http://169.254.169.254/`) cannot open the metadata service. The first `sendmsg` of slirp4netns's tap helper (handing `tap0` to the main process, before any packet is read) goes on; every other `sendmsg` and every `sendmmsg` fails. `setsockopt` sets only the options libslirp sets (no source route, `SO_BINDTODEVICE` or `SO_MARK`), and `socket` creates stream and datagram sockets of TCP, UDP and ICMP echo only (no raw, SCTP or MPTCP socket). A `sendto` to `AF_UNSPEC`, which an IPv4 UDP socket reads as `AF_INET`, is refused. A kernel without seccomp user notification and `pidfd_getfd` (Linux 5.6) refuses the launch; if the broker is gone, the calls it serves fail with `ENOSYS`, and no later filter can take them over: under the socket filter `seccomp` makes no listener (`SECCOMP_FILTER_FLAG_NEW_LISTENER` fails with `EPERM`), and the broker's listener cannot be taken from the launcher. Each brokered datagram costs a round trip through the launcher, which is the price of UDP (DNS, QUIC) through slirp4netns. _(Agent-proposed amendment for SEC-464; approval pending.)_
  - _Private destinations: interim, pending the owner's ruling (operator item 173)._ Refusing the host's LAN and the private ranges refuses them to the workload as well, since slirp4netns's host‑side sockets are the workload's connections: a model server on the LAN, a VPN or Tailscale address, an intranet gateway or proxy. Two decisions are the owner's: the default (keep refusing the routed private ranges, or refuse only the loopback, the host's addresses and on‑link prefixes, link‑local and metadata, and leave private ranges to the egress allowlist) and whether a host may let sandboxes reach its cloud metadata service (no setting does: the metadata services are never admitted, so a root‑owned `allow-cloud-metadata` of the cloud‑metadata guard does not reach the broker). Until then a launch also admits the private destinations named for it. The user lists them in `sandbox-private-destinations.toml` in their Agent Harbor configuration directory, which every sandbox seals read‑only (§5.2), so a workload cannot widen a later launch's reach: `destinations = ["192.168.1.7:11434", "10.20.0.0/16", "llm.lan:11434"]`, each a CIDR block (every port), an address, an address at a port, or a host name at a port (resolved when the launch starts). The file is read only when it is a regular file that the user or root owns, that neither its group nor others can write, of at most 64 KiB, and TOML with that one key; otherwise the launch is refused, naming the file. A launcher adds its own (`Sandbox::with_private_destinations`); `ah agent start` is to add the agent's own LLM endpoint, each URL it resolves for the egress allowlist at its port (`PrivateDestination::from_endpoint_url`) or the remote LLM proxy's address and port. That is a fleet half, not yet built: `fleet/ah-cli-private-allowlist.patch`. An entry naming the host's loopback, an unspecified, link‑local or metadata address, or `/0` is refused as such, and a name that resolves to one admits nothing there. Like the host's addresses, the list is read once, at launch. _(Agent-proposed amendment for SEC-464; approval pending, operator item 173.)_
  - _With nothing it does not need._ It inherits the standard streams, the sandbox's user‑namespace descriptor and the ready pipe, and no other descriptor of the launcher.
  - _Over a libslirp with the known holes fixed_ (SEC-465). `slirp4netns --version` reports its libslirp (`libslirp: X.Y.Z`, slirp4netns v1.0.0+). One older than **4.6.0**, or one it does not report, is refused. 4.6.0 fixed CVE‑2021‑3592, CVE‑2021‑3593, CVE‑2021‑3594 and CVE‑2021‑3595; older releases also lack the fixes for CVE‑2020‑29129 (4.4.0), CVE‑2020‑10756 (4.3.1) and CVE‑2020‑1983 (4.3.0, a use‑after‑free in `ip_reass`), and before 4.1.0 libslirp ran `tcp_emu`, the source of several more, by default (libslirp's `CHANGELOG.md`). Later releases fix guest‑reachable holes too: CVE‑2026‑9539 (4.9.2, TCP urgent data) and CVE‑2026‑95507 (4.9.5, NCSI OEM commands; CVE‑2026‑95508 in the same release needs IPv6, which slirp4netns leaves off). The floor stays at 4.6.0, below those, for two reasons: this repository's pinned nixpkgs ships libslirp 4.9.1, and a floor above it would refuse internet access to every Nix‑packaged install; and a compromised slirp4netns is confined (the socket filter and the host‑reach broker above, nobody's uid for a root launcher), so a hole in libslirp runs code inside that confinement, not with the reach of the launcher. Raising it to 4.9.5 follows a bump of that pin ([issue](../../issues/2026-12-12-raise-the-libslirp-floor-to-4-9-5-once-the-pinned-nixpkgs-ships-it.org)). A distribution that backports the fixes without changing the version is accepted by the host's own file alone: `accept-libslirp-versions = ["4.4.0"]` in `/etc/agent-harbor/slirp4netns.toml`, naming exact version strings as `--version` prints them. The file is honoured only when root owns it and its directory, neither group nor others can write either, and it is not a symlink. Like the cloud‑metadata opt‑out, it is not a layer of the configuration: no task, project, repository or user layer, variable or flag can set it. A launch that relies on it logs a warning naming the version and the file.
  - _Within bounded probes._ `--help` and `--version` each get 10 s; one that hangs is stopped and refused.

- **What slirp4netns's confinement does not stop.** These are known residuals; each is a follow‑up:
  - _What the host‑reach policy leaves open._ A compromised slirp4netns can still `bind` and `listen` on the host's ports (taking one a host service has not bound yet), fork a process that outlives the launch (which stops slirp4netns's main process only; that process keeps the confinement, and once the broker is gone its brokered calls fail with `ENOSYS`), connect a socket it left blocking so that the broker waits out the connection attempt (stalling its own traffic only), reach the host's public address through a router that hairpins it (as any host on the Internet can), and reach what the launch admits by name. The host's addresses, its on‑link prefixes, its nameservers and the user's private destinations are read once, at launch: an address or prefix an interface gains later (a laptop that roams onto another LAN) is judged by its range alone, and the sandbox's DNS fails once the host's `/etc/resolv.conf` names another nameserver directly. A prefix that is on‑link only through a route, not through an interface address (a device route to another prefix, or a `/32` with an `onlink` gateway route and no peer), is not refused: its neighbors are judged by their range. The broker's listener is close‑on‑exec, so only a process forked from the launcher without an exec can hold it: slirp4netns's anchor, which may inherit another concurrent launch's listener from its fork until it closes its descriptors after setting up, runs the launcher's code, is not dumpable, and slirp4netns cannot reach another process's descriptors (`pidfd_getfd`, `ptrace`); the in‑netns filtering resolver is forked in the exec'd setup helper, which inherits none. An address the in‑netns filtering resolver (EX8b) admits for an allowlisted host name is not admitted by name, so such a name that resolves to a private, link‑local, metadata or host address is not reachable through slirp4netns: an allowlisted name cannot be pointed at the metadata service or the LAN by whoever answers for it. _(Agent-proposed amendment for SEC-464; approval pending.)_
  - _Reading `/etc` and `/run`._ Its sandbox keeps both readable (it reads `/etc/resolv.conf`, which often links into `/run`), so it can read whatever its uid can read there: the launcher's, or nobody's for a root launcher (SEC-561), which reads what any user may.
  - _Signals._ It can signal the processes of its uid: the launcher's, or nobody's for a root launcher (SEC-561).
  - _A workload without a PID namespace._ A non‑root launcher's anchor nests its user namespace in the sandbox's, so a workload that runs as the launcher's uid there owns that namespace and holds every capability in it, `CAP_SYS_PTRACE` included, with none granted to it: it can `ptrace` slirp4netns past Yama whenever it can see it (a root launcher's anchor's namespace is nobody's, in the launcher's, SEC-561). Launches through `exec_as_pid1` run the workload as PID 1 of a PID namespace of its own, where slirp4netns is not visible; `sbx-helper --no-pid-ns --allow-network` still runs one without. Refusing internet access without a PID namespace is a follow‑up.

- **Egress is not the host's loopback.** slirp4netns forwards its host address (`10.0.2.2`) to the host's `127.0.0.1` unless told otherwise, and local services there — the Agent Harbor REST server among them, which serves every session of the user without authentication — are not the sandbox's to reach. slirp4netns therefore always runs with `--disable-host-loopback`. The one exception is explicit and narrow: a launch may name host loopback TCP ports (`Sandbox::with_host_loopback_ports`); slirp4netns then keeps the host loopback, and an nftables rule in the sandbox's network namespace drops every packet to `10.0.2.2` but those to the named ports (failing the launch closed if it cannot be installed). `ah agent start` names exactly the port of the agent's own LLM endpoint when that endpoint is `10.0.2.2` (a local LLM proxy on the host), resolved as for the egress allowlist. When the sandbox's egress is restricted (the deny-by-default allowlist chain, EX8 or EX8b), that chain admits `10.0.2.2` whole whenever ports are named, because every `output` base chain judges a packet and the narrowing rule alone cannot let it past the allowlist's `policy drop`; the narrowing rule still drops every other port of the address. Before this (found by Department SaaS Connectors M7d), a named port was unreachable from every restricted sandbox. _(Agent-proposed amendment from Department SaaS Connectors M7d; approved 2026-11-21 by operator, relayed by fm-mgr.)_ The only other ports a launch names this way are those of the session's necessary services (next item: its capture routes' upstreams and the daemon's token-only session listener), the SDS10 endpoint brokers, the capture wrapper's limit-ingest listener and the session's connector egress broker ([Department-SaaS-Connectors.md](../Department-SaaS-Connectors.md) § "Delivered by M2, and what is not", item 2).
- **Necessary services.** A session's upstream LLM and the Agent Harbor REST server are necessary services of the session: every sandboxed session can reach them, and the sandbox arranges it itself, with no per-launch opt-in. Each is reachable as exactly that service, never by opening the host's loopback in general:
  - _The upstream LLM._ The agent's own LLM endpoint, as above, and, when the launch is captured, every upstream and custom backend of the capture wrapper's routes (`HOST=URL[,backend=URL]`): the wrapper runs inside the sandbox and connects to them itself. A route target on the host's loopback (a local LLM proxy, a test's scenario server) would be the sandbox's own empty loopback there, so `ah agent start` rewrites it to the slirp host address and names its port as a host-loopback exception (`sandbox_capture_route_access`). A target elsewhere is ordinary egress under the sandbox's network policy and is left as it is. A loopback `https` target is dialled at the slirp host address, so its certificate must hold for that address.
  - _The REST server._ The session reaches the server only through the daemon's token-only session listener, which serves the same application and admits nothing but a session capability token or an SDK token: every call from inside is authenticated as the session, and an unauthenticated call is refused (`401`). The listener's port is named as a host-loopback exception (`sandbox_daemon_session_access`); the main REST port never is, because its other routes serve a caller without authentication. The session is given the listener's address as `AH_DAEMON_SESSION_URL` and as its `AH_SDK_BASE_URL` (`sandbox_sdk_base_url`); a launch's `AH_SDK_BASE_URL` on the host's loopback names this host's server and is replaced, and one naming another server is left as it is. The session's capability token (`AH_SESSION_TOKEN`) crosses the environment allowlist; a launch's own SDK token (`AH_SDK_TOKEN`) does not yet, so a session presents one only when it obtains it inside the sandbox.

  Both reach the host through the slirp uplink, which every launch with an egress allowlist has (EG3); a launch with no uplink reaches neither. Nothing else on the host's loopback is opened for them.
  approval: pending (operator decision 2026-12-04, relayed by fm-mgr: the upstream LLM and the REST server are necessary services of a sandboxed session)

  _Telemetry is not a necessary service._ The configured OTLP collector is never reachable from the sandbox. Its port is never named as a host-loopback exception, and a remote collector is never added to the egress allowlist. Telemetry from inside the sandbox leaves only through the session listener, authenticated as the session, and the daemon exports it to the session's own collector ([OpenTelemetry-Observability-Export.md](../OpenTelemetry-Observability-Export.md) § "Exporter Lifecycle", "Telemetry from inside a sandbox"). For a launch whose sandbox reaches the session listener, `ah agent start` sets `AH_TELEMETRY_RELAY` to the listener's telemetry ingest, `…/api/v1/telemetry/otel/ingest` at the address the sandbox reaches it (`sandbox_telemetry_relay`). It also carries the session's `[telemetry.otel]` table (`AH_TELEMETRY_OTEL`) and trace context (`AH_TRACEPARENT`, `AH_TRACESTATE`) across the environment allowlist, which otherwise drops them (`carry_session_telemetry`). None of these holds a secret, and the telemetry vendors' credentials still do not cross. An exporting process inside, the request-capture wrapper, sends OTLP/HTTP to the relay with the session's `AH_SESSION_TOKEN`. An unauthenticated call there is refused (`401`). A launch whose sandbox reaches no session listener carries none of these variables, and nothing inside exports.
  approval: pending (operator decision 2026-12-04, relayed by fm-mgr: sandboxed capture spans reach the collector through the session listener)

- **A remote LLM proxy is admitted at the address the host resolves.** In remote mode the device relay runs in the sandbox, and its one destination is the proxy. `ah` resolves the proxy's host with the host's own name service before the sandbox starts, because the sandbox's filtering resolver and slirp's DNS forwarder do not see names the host resolves otherwise (mDNS `.local`, `/etc/hosts` through `nscd`), and a name resolved without the filtering resolver never enters the allowlist. The relay dials that address (`--remote-proxy-dial`; a loopback address becomes `10.0.2.2` and the proxy's one host-loopback port), and the allowlist admits it, together with the name so the filtering resolver stays in place. The allowlist admits an address whole, so the address is narrowed to the proxy's port (`Sandbox::with_egress_port_restrictions`: an nftables `output` chain of its own that drops every other packet to it, failing the launch closed if it cannot be installed); the proxy host's other services stay out of reach. The uplink is IPv4 only, so an IPv6-only proxy fails the launch, and the address is resolved once per launch. No blanket loopback or outbound access is opened (decision Q93, [Remote-LLM-Proxy-Launch.md § The default Linux sandbox](../Remote-LLM-Proxy-Launch.md#the-default-linux-sandbox-decision-q93)).

- Policy must allow per‑session enabling/disabling and optional egress filtering (domain/IP allow‑lists).

- **Internal answers are refused (DNS rebinding).** The filtering resolver (EX8b) admits the addresses an allowed name resolves to, and many allowed names are declared by third-party Extensions, whose publishers control those names' DNS. So it judges every A and AAAA record of a reply before anything is admitted, and refuses an **internal** one: an address in
  - a range the IANA IPv4 and IPv6 Special-Purpose Address Registries do not mark globally reachable (RFC 1918, loopback, link-local with the cloud metadata service `169.254.169.254`, shared address space, `fc00::/7`, `fe80::/10`, `::1`, the documentation ranges, and the like), multicast, or IPv6 outside `2000::/3`. An IPv6 address that embeds an IPv4 one (IPv4-mapped `::ffff:a.b.c.d`, IPv4-compatible, the NAT64 prefix `64:ff9b::/96`, 6to4) is judged by the embedded address. The classifier is the one the server's outbound fetches use (`ah-outbound-address`);
  - a network of one of the host's own interfaces, with the far end of a point-to-point link: the host's LAN, a VPN, a container bridge. slirp4netns's traffic leaves from those interfaces, and the sandbox's network namespace cannot see them, so the launcher lists them from the host's network namespace before it forks, and a failure to list them fails the launch closed;
  - slirp4netns's own network `10.0.2.0/24`: its gateway `10.0.2.2` is the host's loopback, and its resolver `10.0.2.3` forwards to the host's resolver, so admitting it would reopen unfiltered DNS.

  A refused record is dropped from the reply the guest receives and never enters the nftables sets. When no address of the answer is left, the lookup is answered `REFUSED`, so it fails rather than resolving internally. A reply with nothing refused is relayed unchanged. A reply that lost a record is rebuilt. If its answer section lost one, that section keeps only its CNAME/DNAME chain and the addresses that passed. The authority section and every additional record but the OPT pseudo-record of RFC 6891 are dropped, and the AD bit is cleared. A reply the resolver cannot read whole is answered `REFUSED`, and admits nothing. Each refusal is logged as a warning naming the name, the address and the range.

  Two cases pass an internal answer:
  - _The static allowlist already admits the address_: the launch's CIDRs (`Sandbox::with_egress_allowlist_networks`) and pre-resolved addresses (`ProcessConfig::egress_allowlist_ips`). The answer widens nothing. `ah` also puts there every IP literal an Extension declares, internal or not, which the filter cannot judge: an open gap ([issue](../../issues/2026-12-12-sandbox-internal-answer-allowlist-config.org)).
  - _A private destination of the launch names it_, the one list slirp4netns's host-reach policy also admits (above: the user's `sandbox-private-destinations.toml`, `Sandbox::with_private_destinations`, and the launcher's host-reach admissions). A host name at a port excepts the answers for that name, matched against the name the workload asked for (never a CNAME target), whatever internal address it resolves to. An address, or a service at an address, excepts that address. A CIDR block excepts its range. The launcher derives the list before it forks; an entry that is a wildcard or `/0`, or that names a loopback, unspecified, link-local or metadata address, fails the launch. The resolver logs the list at start, and each answer it passes through it.

  Neither case admits slirp4netns's network, nor a loopback, unspecified or link-local address or a cloud metadata service, in any spelling: slirp4netns's host-reach policy never opens those either.

  The exceptions are the user's and the launcher's. Nothing a session or an Extension supplies reaches them: an Extension's declared hosts, the agent, the spec's `allowlist` patterns and egress-broker grants (including the `*` grant) widen only the set of names the resolver forwards. `ah agent start` is to add the agent's own LLM endpoint to the private destinations (the fleet half above). Until it does, an LLM endpoint whose name resolves to an internal address (a LAN model server, a corporate proxy, a Tailscale name, a VPC endpoint's private DNS) resolves only when the user's file names it ([issue](../../issues/2026-12-12-sandbox-internal-answer-allowlist-config.org)).

  Residuals: the host's networks are its interfaces' prefixes and point-to-point peers, listed once at launch. A public range reached only through a VPN route, the host's public address behind a 1:1 NAT, and an interface that comes up later are not internal to the filter; slirp4netns's host-reach policy covers the on-link ones host-side. The address hints of service-binding records ([RFC 9460](https://www.rfc-editor.org/rfc/rfc9460), the `HTTPS` record among them) are relayed without being judged; they open nothing, since only A and AAAA answers enter the nftables sets.

  Only the resolver's marked sockets reach the upstream resolver's DNS port. Any other packet to it is dropped, even when an admitted range covers the upstream's address.

- **The spec's network.** The sandbox spec's `network` ([Sandbox-Spec.md](Sandbox-Spec.md) § Backend admission) lowers onto these mechanisms: `none` is loopback only, plus the necessary services above; `host` is the unrestricted slirp4netns uplink; `allowlist` is the uplink behind the deny-by-default egress chain, its host patterns admitted through the in-netns filtering resolver (EX8b) and its CIDRs admitted whole (`Sandbox::with_egress_allowlist_networks`, in both the static and the dynamic chain); `brokered` has no direct egress: every launch of a brokered spec runs the egress broker ([Egress-Broker.md](Egress-Broker.md)), and a host becomes reachable only by a grant of that broker over the resolver control channel; its domain requests go to the session's approval queue, or to the terminal of a standalone `ah sandbox`, and a launch with neither is refused, naming `network`. An `allowlist` launch whose third-party Extensions restrict egress too keeps only the Extension hosts an allowlist pattern covers.

---

## 8) Nix & package manager integration

- In **multi‑user Nix** setups, bind `/nix/store` **read‑only** and the nix‑daemon socket into the sandbox; allow egress to substituters when egress is enabled. Installing additional packages during a session **must not** risk store integrity.

- Similar principle for other daemon‑mediated content‑addressed stores (e.g., Spack with a shared cache): allow only the safe daemon pathways.

---

## 9) Nested virtualization (optional capability)

- **Containers inside** the sandbox (rootless runtimes): allowed by default and can be disabled per session; must **not** reach the host Docker socket or any other root‑run container or VM daemon (§5.4.1, "Root‑run daemons are hidden"). Provide `/dev/fuse`, delegate a cgroup v2 subtree, and pre‑allow storage directories.

- **VMs inside** the sandbox: allowed by default and can be disabled per session; prefer QEMU user‑mode networking. If exposing `/dev/kvm`, call out the increased kernel attack surface; keep other devices blocked.

- **Disabling them is refused.** `containers = false`
  (`--allow-containers no`) hides `/dev/fuse` under `ah sandbox` but does not
  stop the workload from creating user namespaces, and `vms = false`
  (`--allow-vms no`) is read by no launcher, so on both `ah sandbox` and
  `ah agent start` each is refused before launch with exit code `2`
  (`sandbox_field_not_enforced`), naming `nesting.containers` or
  `nesting.vms` ([Sandbox-Spec § Backend admission](Sandbox-Spec.md#backend-admission)).
  `--allow-kvm yes` is admitted.

- `[status:approved]` **A static‑mode sandbox delegates no cgroup subtree to
  its container runtime.** (A nested `ah sandbox` is served by the opt‑in
  delegation of §31, not by this.)
  - Its nested containers run without cgroup management (§5.4.1) and stay in
    the workload's cgroup, unless a configured admission program places them
    (§23.1).
  - It serves a Docker‑compatible API only when asked (§23.1).
  - `/dev/kvm` is reachable only with `--allow-kvm yes`, and hidden
    otherwise (§23.2).

---

## 10) Privilege model & hardening

- **No‑sudo path** preferred: perform namespace/mount setup inside a user namespace; install seccomp with `NO_NEW_PRIVS`.

- **Fallback:** a minimal setuid or one‑shot `sudo` helper may be used when userns is unavailable or for veth/advanced mount APIs; must drop privileges immediately after setup.

- **Seccomp policy (allow‑list):**
  - Permit common dev syscalls; **deny/notify** risky ones (e.g., module load, kexec, `bpf`, raw mount APIs, `open_by_handle_at`, namespace creation beyond initial setup, `process_vm_*` except in debug mode).

  - **Supervisor‑less sandboxes** (session sandboxes, §29) install the standalone **deny‑risky** program of [`sandbox_seccomp::deny_risky_filter`](../../crates/sandbox-seccomp/src/deny_risky_filter.rs): default‑allow, compiled with libseccomp into classic BPF before the launch and installed right before the workload's `execve`, after privileges are dropped (`ProcessManager::with_risky_syscalls_denied`). It denies with `EPERM` the kernel keyring calls, `bpf`, `userfaultfd`, `io_uring_*`, `ptrace` and `process_vm_*`, `open_by_handle_at`/`name_to_handle_at`, the module, kexec and mount families (including `pivot_root` and `chroot`), `perf_event_open`, `personality`, swap, `acct` and `quotactl`, and `unshare`/`setns` outright (`DENIED_SYSCALLS`). Three syscalls are denied by argument, following Flatpak's filter:
    - `clone` with any `CLONE_NEW*` flag fails with `EPERM`, and every `clone3` with `ENOSYS`, since its flags sit in user memory the filter cannot read; glibc falls back to `clone` on `ENOSYS`, so threads, `fork` and `posix_spawn` keep working (CVE‑2021‑41133).
    - `ioctl(TIOCSTI)` and `ioctl(TIOCLINUX)` fail with `EPERM`, comparing the low 32 bits of the request only (CVE‑2019‑10063): no terminal input injection.
    - `socket` is limited to `AF_UNSPEC`, `AF_UNIX`, `AF_INET`, `AF_INET6` and `AF_NETLINK` (`EAFNOSUPPORT` otherwise): `AF_VSOCK` would bypass the network namespace, and the other families are kernel attack surface.

    The rules are native‑architecture only; the x32 and i386 entry points are killed, so `socketcall` and the x32 syscall numbers cannot bypass them. A session whose sandbox-core was built without the `seccomp` feature fails to launch rather than running unfiltered.

  - **slirp4netns** (§7) runs under its own seccomp layer (`--enable-seccomp`) and under the launch's socket filter, both native‑architecture only. A launch that cannot give it either, because it lacks the option, the libslirp is below the floor, or the launcher has no filter for its architecture, refuses internet access rather than running slirp4netns unconfined.

- **Capabilities:** drop to minimal or empty set for workloads after setup; clear ambient.

- **Devcontainer‑style user identity**: Prefer `newuidmap/newgidmap` with `/etc/subuid` + `/etc/subgid` to map namespace UID 0 → subordinate UID while mapping the **real UID/GID → themselves**. After mount setup, drop from UID 0 to the real UID/GID so `id -u`, `getpwuid(getuid())`, and tools that validate identity all see the host user. If subordinate ranges are unavailable or helper binaries are missing, fall back to single‑UID mapping (process may appear as UID 0 inside but maps to the unprivileged host user).

- **User identity plumbing**: Bind‑mount `/etc/passwd`, `/etc/group`, and `/etc/nsswitch.conf` read‑only into the sandbox so libc name lookups keep working with the mapped UID/GID. Propagate `USER`, `LOGNAME`, and `HOME` from the host; set `container=agent-harbor-sandbox` to signal the contained context. `SUDO_*` indirection is not required when the real UID is mapped directly.

- **/sys** and `/proc/sys`: not mounted or mounted RO; kernel tunables not writable from inside.

- **/dev**: minimal nodes only; mount flags `nodev,nosuid,noexec` widely. Session sandboxes (§29) get a fresh tmpfs `/dev` holding `null`, `zero`, `full`, `random`, `urandom`, `tty`, the standard descriptor links, a private `devpts` instance (`pts`, `ptmx`) and a private `shm`; no host terminal and no host device such as `/dev/kvm` is reachable.

---

## 11) Resource governance & quotas

- Place sandbox processes in a **dedicated cgroup v2** subtree with limits:
  - `pids.max` to prevent fork bombs.

  - `memory.max`/`memory.high` to contain runaway builds. Unset limits take the [host-relative resource defaults](../Configuration.md#host-relative-resource-defaults) on every launch path (`memory.max` = 80% of host memory, no `memory.high`; a bounded fallback when host capacity is unknown, never unlimited).

  - Optional `cpu.max` and IO throttling. CPU fairness between sessions comes from the proportional `cpu.weight` of each sandbox's scope, which is work-conserving; there is no default `cpu.max` quota, so an agent's build can use every idle core, as the developer's would (§1, the developer illusion).

- A local unprivileged launch obtains a fresh writable delegation from the
  user's systemd manager (`Delegate=yes`). AH fails closed before starting the
  workload when delegation or any requested controller is unavailable; it
  never falls back to an unconstrained process. When a memory boundary is
  configured, set `memory.swap.max=0` so swapping cannot bypass it. Until
  `io.max` wiring is implemented, an explicit I/O limit is rejected.

- A launch inside a sandbox that allows nesting uses the delegated subtree it
  is already in instead of the user manager, and its limits stay within the
  outer sandbox's (§31.3, §31.4).

- Expose session metrics to the supervisor for observability.

---

## 12) Policy, supervisor & audit

- **Supervisor** (outside the sandbox) mediates approvals, maintains policy files, and writes an **append‑only audit log** (who/what/when/decision).

- Policy stores: per‑user, per‑project, and organization scopes with predictable merge order.

- Provide import/export and dry‑run modes for policy changes.

---

## 13) CLI & configuration defaults (Linux)

- **Defaults:**
  - Mode = **Secure‑Dynamic** (interactive read allow‑list).

  - Debugging = **enabled** (scoped to sandbox).

  - Internet egress = **disabled**.

  - Containers/VMs = **enabled**.

- **Toggles:** `--no-debug`, `--allow-network`, `--allow-containers <yes|no>`, `--allow-kvm <yes|no>`, `--allow-nested-sandbox <yes|no>` (default `no`, §31), `--static` (enables RO/overlay mode), `--rw <path>`, `--overlay <path>`, `--blacklist <path>`, `--ro-bind <src> <dest>`, `--tmpfs-size <SIZE>`, `--memory-max <SIZE>`, `--memory-high <SIZE>`.

- **Refused toggles.** A value no Linux launch path enforces is refused
  before launch with exit code `2` (`sandbox_field_not_enforced`), naming the
  field and the value, never ignored: `--debug no`, `--allow-containers no`,
  `--allow-vms no`, a `--mmap-exec-policy` other than `allow` and
  `--mmap-exec-allow` on every launch path, and `--tmpfs-size` (other than
  its default) on `ah agent start`, whose `/tmp` keeps a fixed size;
  `ah sandbox` applies `--tmpfs-size`. The same values are refused from
  `AH_SANDBOX_*` variables, configuration keys and profiles
  ([CLI/sandbox.md](../CLI/sandbox.md),
  [Sandbox-Spec § Backend admission](Sandbox-Spec.md#backend-admission)).

- Config files: user‑level, project‑level (checked into repo as needed), org‑level baseline.

---

## 14) Acceptance criteria (Linux)

- Process isolation verified: host PIDs invisible/inaccessible; signals confined.

- Network isolation verified: same‑port binds possible without conflict; `ss` shows only sandbox sockets; egress/inbound toggles behave as configured.

- Filesystem policy verified: writes outside approved areas fail; secrets unreadable without approval; dynamic gating blocks/unblocks correctly; static mode honors blacklists/overlays. For static mode this means: `$HOME`, the workspace's parent, host `/tmp` (also with the workspace under `/tmp`) and every other host path reject writes; overlays and the private `/tmp` discard writes at exit; a nested user namespace cannot remount the tree read‑write; host session sockets (user bus, ssh‑agent) are unreachable — in dynamic mode too — and Agent Harbor endpoint directories are connectable but not writable in either mode.

- Debugging verified: `ptrace` works **only** in‑sandbox; supervisor non‑attachable.

- Nix integration verified: installing packages does not modify `/nix/store` directly and does not require writable system paths; daemon mediation works when egress enabled.

- Containers/VMs (if enabled) verified: storage devices limited; no host control sockets; resource limits enforced.

---

## 15) Design & Mechanics — Architecture

**Components**

- **Rust helper (launcher):** Creates namespaces, mounts, cgroups; installs seccomp; starts the target (or shell) as PID 1 of the sandbox; proxies dynamic file approvals.

- **Supervisor (Ruby UI/daemon):** Presents interactive prompts; persists policy (user/project/org scopes); emits audit logs; can attach/inspect running sessions.

- **Target workload:** AI agent tools and developer shells; confined to the sandbox.

**High‑level flow**

1. `sandbox run` parses config (defaults + project overrides).

2. Helper unshares namespaces and sets up mounts/devices/cgroups.

3. Helper installs seccomp filters and opens the **user‑notif** listener.

4. Helper execs the target entrypoint; supervisor listens for events and mediates approvals.

---

## 16) Namespace bootstrap (step‑by‑step)

**Note:** User namespaces are created first and enable unprivileged processes to become "root" within the namespace, allowing subsequent privileged operations (mounts, etc.) without requiring CAP_SYS_ADMIN in the parent namespace.

1. **Userns**: `clone3(CLONE_NEWUSER)` → write UID/GID maps (using `newuidmap/newgidmap` if required). Set `no_new_privs` early. **The process now has root privileges within this namespace.**

2. **Mount ns**: `unshare(CLONE_NEWNS)` → mark `/` **private** (no propagation).

3. **PID ns**: `unshare(CLONE_NEWPID)` → Execute fork(). The child process becomes **PID 1** inside the user namespace; Parent remains as orchestrator until hand‑off.

4. **UTS/IPC/Time**: `unshare(CLONE_NEWUTS|CLONE_NEWIPC|CLONE_NEWTIME)`; set hostname; optionally skew time.

5. **Net ns**: `unshare(CLONE_NEWNET)`; bring up `lo`. If `--allow-network`, start **slirp4netns**, confined as §7 requires, in PID mode on an anchor process in the sandbox's network namespace: `--configure --mtu 1500 --enable-sandbox --enable-seccomp --disable-host-loopback --userns-path <sandbox userns> --ready-fd <fd> <anchor pid> tap0`, by absolute path and under the launch's socket filter. There is no API socket and no port forward. The launch waits for the ready report and fails closed without it.

6. **/proc**: mount a **new procfs** inside the child (which still holds CAP_SYS_ADMIN as PID 1 in the user namespace). This is needed for correct `ps/kill`. Use `hidepid=2,subset=pid` if supported.

7. **devpts & /dev**: Similarly, mount **devpts** in the child (`newinstance,gid=tty,mode=0620,ptmxmode=0666`); mount a minimal **/dev** (tmpfs) and populate required nodes (`null,zero,urandom,tty,ptmx,pts/*`).

8. **tmpfs** (in child): mount tmpfs for `/tmp` and `/run` (per‑session private state). Use configured `--tmpfs-size` for `/tmp` capacity (default: half of the resolved `memory.max`, see [host-relative resource defaults](../Configuration.md#host-relative-resource-defaults)).

9. **Filesystem sealing** (executed within user namespace context):
   - Static mode: make the whole mount tree **read‑only** with one `mount_setattr(AT_RECURSIVE, MOUNT_ATTR_RDONLY)` on `/`, after overlays, hidden paths and IPC hiding are in place, then re‑enable exactly the writable areas of §5.4.1. Fails closed (no bind‑remount fallback).
   - Dynamic mode: make each `readonly-paths` entry read‑only the same way (recursively, so submounts such as the identity‑file binds under `/etc` stay visible).

   - Apply `nodev,nosuid,noexec` broadly (except where toolchains require exec).

10. **Writable carve‑outs** (executed within user namespace context): bind‑mount project dirs and caches **read‑write**; create optional **overlayfs** upperdirs for paths that need in‑place writes (e.g., `/usr/local`, `~/.local/share`).

11. **Cgroup v2** (prepared by the host supervisor before namespace creation): enter a fresh delegated user-systemd scope, move only the current AH supervisor out of the otherwise-empty unit root, create a distinct `sbx-<id>` child, set and read back `pids.max`, `memory.max`, `memory.swap.max`, and — when configured — `memory.high` and `cpu.max`, then attach the supervisor so every forked workload descendant inherits the boundary. Any setup or verification failure aborts the launch.

12. **Drop privileges**: clear ambient caps; tighten bounding set; set securebits (keep caps off across exec); remain root‑in‑ns only if needed.

13. **Exec entrypoint**: replace PID 1 with the target or a login shell.

---

## 17) Filesystem plan — algorithm

- **Inputs**: list of RW paths, overlay paths, blacklist (static mode), secrets list (default‑deny), policy store(s).

- **RO sealing**: compute mount graph; flip to RO with a single recursive call when possible.

- **RW binds**: for each RW path, create directories, ensure ownership (ID‑mapped mounts optional), then `--bind` and remount `rw`.

- **Overlays**: for each overlay path, build `upper,work` dirs under the session state; mount overlay with lowerdir=host path.

- **Secrets**: ensure blacklists/hidden paths are not reachable via alternate bind points (defend against path aliases); avoid `/proc/self/mounts` remount tricks by keeping the mount ns sealed.

---

## 18) Dynamic read allow‑list — implementation

**Intercepted syscalls (notify)**: `open, openat, openat2, stat, statx, fstatat, access, faccessat2, execve, execveat` (plus optional `linkat/renameat` when reads imply metadata traversals).

**Event handling**

1. When a gated syscall fires, the kernel **blocks the calling thread** and delivers a message to the helper’s seccomp listener.

2. Helper resolves a **canonical path** relative to the sandbox root using `openat2()` on `/proc/<pid>/cwd` with `RESOLVE_BENEATH|RESOLVE_NO_MAGICLINKS|RESOLVE_IN_ROOT`.

3. Helper consults merged policy (org → project → user) and an in‑memory **LRU cache** of recent decisions.

4. If unknown, helper sends `{pid, exe, cwd, op, path}` to the supervisor and **waits**.

5. **Approve**:
   - For `open*`: perform **proxy open** using `openat2()` with the same flags against the sandbox root; inject the FD into the blocked task via `SECCOMP_IOCTL_NOTIF_ADDFD` (with `SEND` if supported) so the original syscall returns success with that FD.

   - For `stat*/access/execve*`: reply **allow**; kernel replays and completes the syscall.

6. **Deny**: reply with `errno=EACCES` (or `EPERM`).

7. **Persist** (optional): supervisor writes the rule to the chosen scope.

**Performance controls**

- Coalesce prompts at **directory granularity** when appropriate (approve `/opt/sdk/include/**`).

- Pre‑seed allow‑lists for language runtimes (e.g., `/usr/lib`, dynamic linker, compiler toolchains).

- Exempt high‑churn dirs (e.g., `/proc`, `/sys`, caches) from gating.

**Correctness notes**

- Avoid trusting user pointers or string paths from the tracee; always resolve via `openat2()` anchored at the tracee’s root/cwd.

- Handle **shebang** and dynamic loader: ensure `execve*` gating looks up the interpreter path and loader reads.

- Once an FD is granted, subsequent `read()`/`mmap()` on that FD are not re‑gated (by design); policy must be enforced at **open time**.

---

## 19) Debugging mechanics

- **Default**: ptrace allowed **within** the sandbox. Enforce with PID + user namespaces; mount `/proc` inside; host processes remain invisible.

- **Yama**: keep `ptrace_scope=1`; when attaching to non‑children, require the tracee to set `PR_SET_PTRACER`.

- **Seccomp toggles**:
  - Normal: deny `ptrace`, `process_vm_*`.

  - Debug mode: allow `ptrace` (and optionally `process_vm_*`) for the session; keep other risky syscalls denied.

- **Supervisor/launcher**: outside the sandbox and **non‑dumpable** to prevent attachment.

---

## 20) Networking mechanics

- **Default**: only `lo` is up; no routes except local.

- **Egress (no‑sudo)**: spawn slirp4netns as §16 step 5 and §7 describe; set DNS (e.g., bind‑mount `/etc/resolv.conf` into the netns) and optional per‑session egress allow‑list enforced by slirp or by in‑ns nftables rules.

- **Filtered DNS (EX8b)**: the in-netns filtering resolver forwards only allowed names. It drops every internal answer for them before it admits an address to the nftables sets (§7, "Internal answers are refused"). It receives from the launcher the host's networks and the launch's private destinations, which the launcher lists and reads in the host's namespace before it forks.

- **Egress (privileged option)**: set up `veth` → bridge → NAT on host; keep firewall rules scoped to the netns; optionally expose specific inbound ports via DNAT.

- **Observability**: `ss`, `/proc/net/*`, and `iptables` inside the ns reflect only session sockets/routes.

---

## 21) Cgroups v2 layout

- Create a fresh `ah-sandbox-<pid>-<uuid>.scope` through the user systemd
  manager with `Delegate=yes`. The unit root must contain only the current AH
  process before AH moves that one process into `ah-supervisor/`; a populated
  pre-existing scope is rejected without migrating any member.

- Retain the original CLI process as a minimal relaunch supervisor so command
  arguments, environment, working directory, standard streams, exit status,
  and terminal signals retain their normal semantics across `systemd-run`.
  On a terminating signal, forward that exact signal to the delegated unit,
  bound graceful shutdown, kill only the remaining unit members, verify unit
  collection, and reproduce the original signal status for the caller.

- Enable the required controllers at the now-empty unit root and create one
  distinct direct `sbx-<uuid>/` child. Set and verify `pids.max`,
  `memory.max`, `memory.swap.max`, and — when configured — `memory.high` and
  `cpu.max` on this child.
  Limits or counters from the outer systemd scope are not AH enforcement
  evidence.

- Attach the AH supervisor before it forks the namespace workload. On normal
  teardown restore only that explicitly attached supervisor to
  `ah-supervisor/`, use recursive `cgroup.kill` for any remaining workload
  descendants, wait for `populated 0`, remove descendant cgroups and the AH
  child, and let systemd collect the transient scope.

- With nesting allowed (§31.2), the AH child is split: limits stay on
  `sbx-<uuid>/`, which then holds no process and distributes its controllers,
  and the workload runs in `sbx-<uuid>/job/workload/` under a cgroup
  namespace rooted at `job/`. The supervisor is not attached to the AH child;
  the setup helper places itself before it unshares.

- Inside a sandbox that allows nesting, the root comes from the in-place
  acquisition of §31.3 instead of a transient scope: the cgroup namespace root
  `ah` already runs below, shared by concurrent inner launches, each with its
  own `sbx-<uuid>/`.

- Expose usage metrics via procfs/cgroupfs to the supervisor for live charts
  and kill thresholds. Explicit `io.max` policy currently fails closed until
  its production wiring is implemented.

- **With a delegated cgroup subtree (§5.4.2)** `[status:approved]`. A host
  integration that sets `delegate-cgroup = "<name>"` gives its service's
  clients a subtree in which they size work themselves, for example a
  resource governor that grants a tree a CPU width. A tree placed there must
  run at the size its service grants, which the sandbox's own limits must not
  cap. The `sbx-<uuid>/` child is therefore split:

  ```
  sbx-<uuid>/        pids.max; memory.max = host-relative memory-max; NO cpu.max
    job/             cpu.max = cpu-max; memory.max = memory-max (when set);
                     memory.swap.max = 0. The workload starts here.
    <name>/          empty. The delegated subtree.
  ```

  - **The namespace.** The workload gets a cgroup namespace rooted at
    `sbx-<uuid>/`, and its own cgroupfs mount at `/sys/fs/cgroup`. The mount
    is sealed read-only like every other mount, except `<name>/`, which is
    re-opened writable.
  - **What the workload can and cannot write.** It cannot raise `job/`'s
    bounds or `sbx-<uuid>/`'s, because those files are on a read-only mount.
    It can create cgroups under `<name>/`, set their controllers' limits, and
    move its own processes into them: cgroup v2's delegation rule for a move
    checks the common ancestor's `cgroup.procs`, whose permission is the
    owner's and not the mount's.
  - **The client's settings.** `{cgroup}` in the integration's `env` is
    `/sys/fs/cgroup/<name>`, so the service's client knows where to place
    work. Agent Harbor sets nothing else for it.
  - **The result.** Work the service's client places in `<name>/` runs at the
    limits the client sets there. A process left in `job/` stays inside `job/`'s
    `cpu-max` and `memory-max`, which are now bounds on work that does not
    cooperate with the service, sized by the caller. All of it stays under
    `sbx-<uuid>/`'s `memory.max` and `pids.max`.
  - **Without a delegated subtree,** the layout is unchanged: one
    `sbx-<uuid>/` that holds the workload and every limit.
  - **Tests.** In `crates/ah-cli/tests/sandbox_integrations_linux.rs`, each
    failing before the change. The generic tests place a busy-loop consumer
    themselves and need no resource governor:
    - `t_ah_sandbox_delegated_subtree_runs_at_its_own_cpu_max`: for each N in
      1..cores, the test creates `<name>/w`, writes `cpu.max` = N CPUs, moves
      N busy loops there, and measures about N CPUs of CPU time per second of
      wall time, with `cpu-max` below N.
    - `t_ah_sandbox_work_left_in_job_stays_within_cpu_max`: busy loops on every
      core that stay in `job/` are throttled to `cpu-max`.
    - `t_ah_sandbox_cannot_raise_its_own_bounds`: writes to `cpu.max` and
      `memory.max` of `job/` and `sbx-<uuid>/` fail with `EROFS` inside.
    - Negative control, `t_ah_sandbox_without_delegation_keeps_one_cgroup`:
      with no `delegate-cgroup`, the workload's cgroup is `sbx-<uuid>/` and
      holds every limit.
    - Preset, against a test-owned `runquotad`:
      `t_ah_sandbox_runquota_preset_leased_step_runs_at_granted_width`.
  - **Verification.** Verified by experiment on 2026-12-01, on Linux 6.18
    with a delegated user scope, with the `runquota` preset's settings
    (`<name>` = `runquota`). The setup matched this section: a cgroup
    namespace rooted at `sbx/`, a read-only cgroupfs except `runquota/`, the
    workload stripped of every capability, `job/` `cpu.max` = one CPU, and
    RunQuota's client given `RUNQUOTA_CGROUP_ROOT` and
    `RUNQUOTA_AGENT_SESSION_SCOPE=job`. Results:
    - writing `job/cpu.max` from inside failed with `EROFS`;
    - four busy processes with no lease ran at 1.00 CPU;
    - steps leased at widths 2, 4 and 6 were placed in
      `runquota/group-<session>/cap-*` with `cpu.max` = the grant, and ran at
      1.97, 3.98 and 5.95 CPUs.

---

## 22) Nix integration details

- Bind `/nix/store` **read‑only**; bind the nix‑daemon socket inside the sandbox.

- When egress is enabled, allow connections to substituters/cache endpoints.

- Ensure builds don’t require global writable paths; point `$XDG_CACHE_HOME` and tool caches to RW carve‑outs.

---

## 23) Containers & VMs inside the sandbox — mechanics

**Containers mode**

- Use rootless Podman/Docker; require `/dev/fuse`, delegated cgroup subtree, pre‑allowed storage dirs (`$XDG_DATA_HOME/containers` or rootless Docker dirs`).

- Whitelist runtime binaries and their storage paths to minimize gating noise; still prohibit host control sockets.

**VM mode**

- QEMU with `-netdev user` by default; optional pass‑through of `/dev/kvm` when `--allow-kvm` is set; never expose arbitrary devices.

- Pre‑allow VM images dir; throttle via cgroups; keep snapshots in RW area.

### 23.1 A Docker-compatible API in a static-mode sandbox `[status:approved]`

> Approved, 2026-12-04, by the operator, Zahary Karadjov (relayed by rq-reform-mgr), with per-container leasing opt-in. Proposed 2026-12-01, for the
> deliverable that makes every Linux CI runner a sandbox job
> ([Direct-Sandbox-Launch § Docker and KVM in a job](../REST-Service/Direct-Sandbox-Launch.md#docker-and-kvm-in-a-job-statusapproved)).
> Nothing here is implemented, and the experiments it names have not run.
> The operator's answers:
>
> 1. **Runtime:** `podman system service` (option (a) below).
> 2. **Subordinate ids:** a per-job slice of the service user's
>    `/etc/subuid` and `/etc/subgid` ranges, which the host's provisioning
>    supplies.
> 3. **buildx:** the `docker-container` driver only.
> 4. **A container without `--memory`:** measured, not capped, when a
>    resource governor admits containers (the `runquota` preset); with no
>    admission program it stays within the job's bounds.

CI jobs call the `docker` CLI: `docker pull` and `docker run`,
`docker buildx build`, `docker compose`, sometimes `--privileged` with
`/dev/fuse`. GitHub's runner also uses it for a job's `container:` and
`services:`. Today such a job has nothing to talk to. The host's root‑run
daemons are hidden (§5.4.1), as they must stay, and nothing in the sandbox
serves the Docker API.

**What exists today, and why it is not enough.**

- `--allow-containers` only stops hiding `/dev/fuse`. `sandbox-devices`
  logs what it would set up and changes nothing else.
- M8's busybox test runs `podman run` through `sbx-helper`, not through the
  static‑mode `ah sandbox` that jobs use. Nothing shows podman working in a
  job.
- In a job, podman's default storage (`$XDG_DATA_HOME/containers`) and
  `/var/tmp` are read‑only (§5.4.1).
- `ah sandbox` maps one id, the caller's uid to itself (`create_sandbox`), and
  the workload runs with `NO_NEW_PRIVS`. So a nested runtime can map only that
  one uid. It cannot gain a subordinate range either, because setuid
  `newuidmap` does not elevate under `NO_NEW_PRIVS`.
- Rootless podman's single‑mapping fallback, with containers-storage
  `ignore_chown_errors`, runs images whose files are all root's. It cannot run
  an image whose entrypoint drops to another uid: `setuid(999)` to an unmapped
  id fails with `EINVAL`. The official `postgres`, `redis` and `nginx` images
  do that, so the most common GitHub `services:` would fail.

**Options compared.** The two options share every sandbox requirement except
the cgroup and process model, so the comparison turns on those and on API
compatibility.

| Concern                                                | (a) `podman system service` in the sandbox                                                                                                                                                                                                                                                                                                                                                                                                                                      | (b) rootless `dockerd` in the sandbox                                                                                                                                                                                                                                                                                                                                    |
| ------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| API                                                    | Podman's Docker‑compatible ("compat") REST API on a Unix socket ([podman-system-service(1)](https://docs.podman.io/en/latest/markdown/podman-system-service.1.html)). It is a reimplementation, with documented gaps.                                                                                                                                                                                                                                                           | The reference Docker Engine API ([Engine API](https://docs.docker.com/reference/api/engine/)).                                                                                                                                                                                                                                                                           |
| `docker buildx`                                        | Podman does not serve BuildKit's session API, so buildx's default `docker` driver does not build against it. The `docker-container` driver works: it runs `moby/buildkit` in a `--privileged` container ([docker-container driver](https://docs.docker.com/build/builders/drivers/docker-container/)). That is the driver [`docker/setup-buildx-action`](https://github.com/docker/setup-buildx-action) creates by default. `docker build` without buildx goes through Buildah. | BuildKit is built in, so every driver works.                                                                                                                                                                                                                                                                                                                             |
| `docker compose`                                       | Compose v2 runs against the socket. Podman documents this pairing ([podman-compose(1)](https://docs.podman.io/en/latest/markdown/podman-compose.1.html)).                                                                                                                                                                                                                                                                                                                       | Native.                                                                                                                                                                                                                                                                                                                                                                  |
| Health checks (GitHub `services:` with `--health-cmd`) | Podman runs periodic checks from transient systemd timers ([podman-run(1) `--health-interval`](https://docs.podman.io/en/latest/markdown/podman-run.1.html#health-interval-interval)). The user's systemd is hidden in a sandbox (§5.4.1). **Unverified**: whether checks run there at all.                                                                                                                                                                                     | dockerd runs the checks itself.                                                                                                                                                                                                                                                                                                                                          |
| User namespace                                         | It needs a subordinate range. Rootless podman gets one through setuid `newuidmap` ([rootless tutorial](https://github.com/containers/podman/blob/main/docs/tutorials/rootless_tutorial.md)), which `NO_NEW_PRIVS` defeats. The launcher must provision the namespace (below).                                                                                                                                                                                                   | Same need. [RootlessKit](https://github.com/rootless-containers/rootlesskit) calls `newuidmap` and also builds its own network namespace and port driver, which the sandbox already provides ([rootless Docker prerequisites](https://docs.docker.com/engine/security/rootless/#prerequisites)). Bypassing RootlessKit means running dockerd outside its supported mode. |
| cgroups                                                | `cgroups = "disabled"` is a supported mode ([containers.conf(5)](https://github.com/containers/common/blob/main/docs/containers.conf.5.md)): containers stay in the service's cgroup. That matches the read‑only cgroupfs of §5.4.1 and the proposed `job/` subtree of §21.                                                                                                                                                                                                     | Rootless Docker limits resources only with cgroup v2 under a systemd user manager. Otherwise it runs with cgroup driver `none` ([rootless Docker: limiting resources](https://docs.docker.com/engine/security/rootless/#limiting-resources)).                                                                                                                            |
| Processes                                              | One service; a `conmon` per container; `pasta` or `slirp4netns` for networking.                                                                                                                                                                                                                                                                                                                                                                                                 | `dockerd`, `containerd`, a shim per container, and RootlessKit with its network driver.                                                                                                                                                                                                                                                                                  |
| State                                                  | `graphroot`, `runroot`, `volume_path` and `image_copy_tmp_dir` can each be relocated ([containers-storage.conf(5)](https://github.com/containers/storage/blob/main/docs/containers-storage.conf.5.md)).                                                                                                                                                                                                                                                                         | `--data-root`, `--exec-root`, and containerd's root and state.                                                                                                                                                                                                                                                                                                           |
| In this repository today                               | In the dev shell; M8's tests use it.                                                                                                                                                                                                                                                                                                                                                                                                                                            | Absent.                                                                                                                                                                                                                                                                                                                                                                  |

**Decision: (a), `podman system service`, with one reversal condition.** The
reasons:

- It runs without cgroup management in a supported mode. Static mode
  requires this (§5.4.1), and it leaves the §21 cgroup layout untouched.
- It brings no second network stack.
- Its state relocates fully into the job.
- It is the runtime M8 already ships.

Two gaps are accepted:

- **buildx** works with the `docker-container` driver only. That is the
  driver setup-buildx-action creates; a job that runs `docker buildx build` on
  the default `docker` driver is not supported.
- **The compat API's other gaps** are covered by the tests below, not
  promised away.

**Reversal condition.** If `t_ah_sandbox_job_docker_healthcheck_turns_healthy`
cannot be made to pass with podman, the GitHub `services:` that most CI uses
cannot run. Then this decision returns to a human with option (b) and the
evidence. Agent Harbor does not schedule health checks for podman.

**The service's user namespace.** This applies only when the Docker API is
requested.

1. **Subordinate slice.** The launcher takes a 65536‑id slice of the service
   user's `/etc/subuid` and `/etc/subgid` ranges. A daemon gives each running
   job its own slice and records it in the job's ledger entry and
   `cleanupToken`. A slice is not reused until the teardown that frees it has
   finished.
2. **Sandbox namespace.** The launcher still runs outside the sandbox, without
   `NO_NEW_PRIVS`. It writes the sandbox user namespace's maps with
   `newuidmap` and `newgidmap`
   ([newuidmap(1)](https://man7.org/linux/man-pages/man1/newuidmap.1.html)).
   The caller's uid stays mapped to itself, so the workload's identity and DAC
   are unchanged. The slice is added at inside ids `100000–165535`, which no
   workload process uses. sandbox-core already writes such maps from the
   parent (`ProcessManager`'s subordinate path).
3. **Service namespace.** The setup helper creates a child user namespace and
   a mount namespace for the service. In it, `0` maps to the caller's uid and
   `1–65535` map to the slice. It starts the service in that namespace, which
   is how podman's own rootless re‑exec places itself
   ([`pkg/rootless`](https://github.com/containers/podman/blob/main/pkg/rootless/rootless_linux.go)),
   so podman calls no setuid helper itself. To verify by experiment: that
   podman 5 accepts a namespace provisioned this way.
4. **What the service can do.** It holds capabilities only in its own user
   namespace. The sandbox's mounts reach its mount namespace **locked**
   (`MNT_LOCK_READONLY`, `MNT_LOCKED`;
   [mount_namespaces(7)](https://man7.org/linux/man-pages/man7/mount_namespaces.7.html)),
   so it cannot unseal a read‑only path or uncover a hidden one. The workload
   keeps the caller's uid with no capabilities.
5. **Hosts without the prerequisites.** A host with no subordinate range for
   the service user, no `newuidmap`/`newgidmap`, or no podman does not offer
   the Docker API. The capability manifest says so, and a request for it is
   refused (Direct-Sandbox-Launch). Agent Harbor never falls back to single
   mapping.

**The socket and the environment.**

- The service listens on `/run/docker.sock` in the sandbox's private `/run`.
  On the host, `/var/run` is a symlink to `/run`, so `/var/run/docker.sock`
  inside the sandbox is the same socket.
- The host's `/run/docker.sock` is hidden as before: it is never mounted, and
  the private `/run` replaces the host's.
- The workload gets `DOCKER_HOST=unix:///run/docker.sock` and
  `CONTAINER_HOST` set to the same value.
- It gets `DOCKER_CONFIG=<container state>/docker-config`, because
  `docker buildx create` and `docker login` write there and `$HOME` is
  read‑only. CLI plugins (`buildx`, `compose`) must therefore be installed
  system‑wide, not under `~/.docker`.
- The variables are set before the caller's `env` is applied, so a job may
  point them elsewhere. The boundary is what is reachable, not the variable.
- Tools that hard‑code `/var/run/docker.sock`, including the GitHub runner's
  bind of it into a `container:` job, reach the job's own service.

**Storage and residue.** Everything the service and its containers write is
kept in one per‑launch **container state directory**:

- Its location:
  - For a sandbox job: `<job directory>/containers/`, in the daemon's ledger
    directory beside the job's logs.
  - For an in‑process `ah sandbox`: a fresh directory under
    `$XDG_STATE_HOME/agent-harbor/sandbox-containers/`.
- It is carried into the sandbox read‑write, like a `--mount-rw` path, even
  where its parent is a hidden state root (§5.4.1).
- Its layout:
  - `storage/`: `graphroot`, which holds image layers and volumes.
  - `run/`: `runroot`.
  - `tmp/`: `image_copy_tmp_dir`.
  - `docker-config/`
- The service gets a generated `containers.conf` and `storage.conf` that point
  only there (`CONTAINERS_CONF`, `CONTAINERS_STORAGE_CONF`), with
  `cgroups = "disabled"`.
- The storage driver is `overlay`: native overlayfs in the user namespace,
  where the kernel and the directory's filesystem allow it. Otherwise it is
  `fuse-overlayfs` (`mount_program`), which needs `/dev/fuse`.
- Nothing is written to `~/.local/share/containers`, `/var/tmp`, `/tmp` or
  any other host path.

Teardown removes the directory before the job is reported `destroyed`. It is
not left to tombstone expiry, which keeps only the logs. Most of its files are
owned by the slice's host ids, which the daemon's own uid cannot unlink. So the
daemon removes them from a short‑lived helper in a user namespace that maps
the slice (the equivalent of `podman unshare rm -rf`). The `cleanupToken` and
orphan reapers do the same from the slice recorded in the token. The service's
overlay mounts live in its mount namespace and end with it.

**Lifetime.**

- The setup helper starts the service inside the sandbox's PID, network and
  IPC namespaces before it executes the workload. It runs as
  `podman system service --time=0 unix:///run/docker.sock`.
- The launcher waits until the service answers `GET /_ping` before it starts
  the workload. A service that does not answer within 30 s fails the launch
  closed. The service's stderr goes to the job's stderr log.
- It is a process of the sandbox, so it ends with it. Teardown's recursive
  `cgroup.kill` (§21) ends it, every `conmon` and every container. No
  container outlives its job.

**cgroups.**

- With `cgroups = "disabled"`, the service, every `conmon` and every
  container stay in the cgroup the service was started in. That is the
  workload's cgroup: `sbx-<uuid>/` today, or `sbx-<uuid>/job/` under the
  proposed §21 split.
- The job's `pids.max`, `memory.max` and `cpu.max` therefore bound all its
  containers together.
- **Containers are admitted one by one only when the job's configuration
  says so** (opt-in, restated 2026‑12‑04). By default nothing admits a
  container: every container runs in the service's own cgroup inside the
  job, under the job's bounds, as above. A host opts in through the job's
  host integration
  ([Configuration § Sandbox host integrations](../Configuration.md#sandbox-host-integrations)):
  an integration in `[sandbox-jobs.integrations]` that delegates a cgroup
  subtree (§21) may also name a `container-admission` program. Podman keeps
  `cgroups = "disabled"`, so it creates no cgroups of its own. The service's
  OCI runtime is Agent Harbor's wrapper around `crun`
  (`runtime = "ah-oci-runtime"` in the generated `containers.conf`). With an
  admission program configured, the wrapper hands each container to it:
  1. **Create.** `crun create` makes the container's init process, stopped
     before its program runs. The wrapper then starts the admission program
     for that container, as the workload, inside the sandbox. Its
     environment names the container:
     - `AH_CONTAINER_PID`: the init process, as the sandbox's pid namespace
       sees it;
     - `AH_CONTAINER_IMAGE`: the image reference;
     - `AH_CONTAINER_CPUS` and `AH_CONTAINER_MEMORY` (bytes): the container's
       `--cpus` and `--memory`, when given;
     - `AH_SANDBOX_JOB_ID`;
     - `AH_CONTAINER_CGROUP_ROOT`: the delegated subtree's path inside
       (the integration's `{cgroup}`);
     - the integration's own `env`.
  2. **Admission.** The program decides how the container runs. It may wait
     as long as it needs, for example in a resource governor's queue. When it
     has placed the init process in a cgroup under the delegated subtree, it
     writes the line `admitted` to its standard output. The wrapper then runs
     `crun start`. The container and everything it starts run at the limits
     the program set on that cgroup.
  3. **Holding.** The program stays running while the container runs, and
     exits when the init process exits; it may watch the process through a
     pidfd. `crun delete` closes the program's standard input and, after a
     grace period, ends it. Teardown's recursive `cgroup.kill` ends what is
     left.
  4. **Refusal.** The program may write `refused <reason>`, exit, or fail to
     start. The container then runs **unadmitted**, in the service's own
     cgroup inside `job/`, under `job/`'s bounds. The wrapper writes one
     notice line to the container's log and to the job's standard error,
     naming the reason. A container is never failed for want of admission.
  5. **What the program cannot do.** It runs as the workload, so it can write
     only inside the delegated subtree (§21). It cannot raise `job/`'s or the
     job's own bounds, whatever it places.

  **The `runquota` preset** names Agent Harbor's built-in RunQuota holder,
  `ah-oci-runtime runquota-hold`, as the program (decision of 2026‑12‑01 by
  the CI campaign's owner that each container is a leased tree, applied only
  where the preset is configured). The holder is a RunQuota client of the
  job's carried endpoint (§5.4.2). It asks for one lease:
  - width `1:<cores>`, or `1:N` when the container was started with
    `--cpus N`;
  - the container's `--memory` as the lease's memory, when given;
  - stats key `ci/container/<image reference>`;
  - session `ci/job/<AH_SANDBOX_JOB_ID>/containers`. This is the job's own
    session group for its containers. The service starts before any step has
    named its session, and session groups rank requests only within the job's
    owner, so the step's session is not needed.

  The request waits in admission as a leased step does. **A container
  started without `--memory`** asks for the learned peak of its stats key
  (RunQuota's measured command shape). With no history yet, it asks for the
  client's default request. Its leaf's memory cap then **measures without
  enforcing** (`memory.max = max`, the client's advisory cap), so the
  container is not OOM-killed by a guess. A leased container's leaf sits
  under `runquota/`, not under `job/`, so `job/`'s `memory.max` (the bound on
  unleased work) does not apply to it either. What bounds it is the job's
  `sbx-<uuid>/` ceiling (the host-relative `memory-max`) and RunQuota's
  memory-pressure gate on later grants. Its measured peak is recorded under
  the stats key, so the next start of the same image asks for that. With
  `--memory M`, the lease asks for `M` and the cap is enforced at `M`, as
  Docker's flag promises. On the grant the holder creates the placement leaf
  that RunQuota's client creates for a capped tree
  (`runquota/group-<session>/cap-<…>/`, with `cpu.max` = the grant and
  `memory.max` = the lease's memory), moves the init process there and writes
  `admitted`. It releases the lease when the init process exits; if the holder
  itself dies, the daemon reclaims the lease as it does for any lost
  supervisor. A refused lease, or an unreachable endpoint, is a refusal
  (step 4).

  Tests. The generic ones use an admission program the test writes, a shell
  script that creates a cgroup under the delegated subtree, sets its
  `cpu.max`, moves `AH_CONTAINER_PID` there and writes `admitted`. They need
  no RunQuota:
  - `t_ah_sandbox_job_container_runs_where_its_admission_program_placed_it`:
    `docker run` of a busy loop runs at the test program's `cpu.max`, above
    `job/`'s `cpu.max`, and the program saw the container's variables.
  - `t_ah_sandbox_job_container_runs_unadmitted_when_refused`: a program that
    writes `refused test` gives a container that still runs, within `job/`'s
    `cpu.max`, with the notice line.
  - `t_ah_sandbox_job_admission_program_ends_with_its_container`.
  - Negative control, `t_ah_sandbox_job_without_admission_runs_containers_in_job`:
    with no `container-admission`, no program runs and a busy container stays
    within `job/`'s `cpu.max`.
  - Preset, against a test-owned `runquotad`:
    `t_ah_sandbox_job_container_holds_a_lease` (a lease in session
    `ci/job/<id>/containers` in `leases --json`, and the container runs at the
    granted width above `job/`'s `cpu.max`) and
    `t_ah_sandbox_job_container_releases_its_lease_on_exit`.

- Per‑container `--cpus` and `--memory` bound a container only as its
  admission program applies them (with the `runquota` preset, above).
  `--pids-limit`, and both flags for an unadmitted container, are not
  enforced in this phase; the job's limits bound them. Test
  `t_ah_sandbox_job_docker_resource_flags_are_bounded_by_the_job` pins what the
  CLI reports.

**What `--privileged` maps to.** It grants nothing beyond the job.

- A privileged container gets every capability, **in a user namespace that is
  a child of the service's**. It runs without seccomp or AppArmor confinement
  of its own. It sees the devices the sandbox has, so `/dev/fuse`, and
  `/dev/kvm` only with `--allow-kvm`.
- Its "host" namespaces are the service's: `--pid=host`, `--net=host` and
  `-v /:/host` give the sandbox's PID namespace, network and sealed view, with
  hidden paths still hidden.
- It cannot raise the job's cgroup limits: cgroupfs stays read‑only.
- It cannot reach a host daemon, because none is visible.
- Its uid 0 is a host subordinate id of the job's slice, not host root.

**Devices.** With `--allow-containers`, `/dev/fuse` and `/dev/net/tun` are
reachable. `pasta` and `slirp4netns` need `/dev/net/tun` for container
networking. Everything else follows §23.2.

### 23.2 `/dev/kvm` in a static-mode sandbox `[status:approved]`

> Approved, 2026-12-04, by the operator, Zahary Karadjov (relayed by rq-reform-mgr). Proposed 2026-12-01. **Precondition:** `--allow-kvm` and a job's
> `allowKvm` are not offered until the host-`/dev` exposure is fixed
> ([issue](../../issues/2026-12-01-ah-sandbox-keeps-the-hosts-dev-so-kvm-tun-vsock-gpu-and-the-callers-terminals-are-reachable.org)): until then a sandbox reaches `/dev/kvm`, and
> other devices, whatever the flag says, so the flag would promise a
> boundary that does not exist.

**Today.** `ah sandbox` keeps the host's `/dev`. It hides only `/dev/mem`,
`/dev/kmem`, `/dev/port` and, without `--allow-containers`, `/dev/fuse`.
`--allow-kvm` changes nothing in sandbox-core: `sandbox-devices` only logs. So
`/dev/kvm` is reachable whenever the host's mode and group allow it, even with
`--allow-kvm no`. NixOS creates it `0666`. M8's `kvm_device_tester` passes
whether the device is reachable or not
([issue](../../issues/2026-12-01-ah-sandbox-keeps-the-hosts-dev-so-kvm-tun-vsock-gpu-and-the-callers-terminals-are-reachable.org)).

**Amended behavior.**

- `--allow-kvm yes` makes `/dev/kvm` reachable in the sandbox: the host's
  node, with the host's mode.
- `--allow-kvm no` hides it, as `/dev/mem` is hidden: a covering bind, so
  opening it fails. The hiding fails closed, like the other hiding in §5.4.1.
- Neither value exposes `/dev/vhost-net`, `/dev/vhost-vsock` or `/dev/vsock`.
  vsock would bypass the network namespace (§10, the `AF_VSOCK` rule). A VM in
  the sandbox uses QEMU user‑mode networking (`-netdev user`).
- KVM exposes more kernel attack surface (§9). Hosts that serve untrusted jobs
  grant it per job, not by default (Direct-Sandbox-Launch).

---

## 24) Privilege & capability management

- After setup, drop all capabilities from the target’s bounding set (or to a minimal set if tools require specific caps in‑ns).

- Set securebits to prevent cap regain across exec; keep `no_new_privs` set.

- Keep the helper small; any privileged code path must drop to unprivileged immediately after completing its work.

---

## 25) Supervisor protocol (wire format)

**Transport**: UNIX domain socket; newline‑delimited JSON.

**Messages**

- `event.fs_request { id, pid, exe, cwd, op, path, flags }`

- `cmd.approve { id, scope: "file"|"dir", persist: bool }`

- `cmd.deny { id }`

- `event.audit { id, decision, scope, ts }`

- `cmd.policy.save { scope: user|project|org }`

**State machine**

- Requests are **exclusive** (one decision unblocks one thread). Timeouts → default‑deny (configurable) with a clear UI.

---

## 26) CLI Interface

Under the **CLI Specifications vs. Domain Specifications Principle**, the CLI command syntax, flags, exit codes, and environment variables are formally specified in [`specs/CLI/sandbox.md`](../CLI/sandbox.md).

Primary command synopsis:

```shell
ah sandbox [OPTIONS] [--] <COMMAND> [ARGS...]
```

---

## 27) Logging & telemetry

- Structured logs (JSON) for helper and supervisor; include session id, pid, op, path, decision, latency.

- Metrics: cgroup CPU/mem/IO usage, seccomp decision rates, prompt counts; expose via socket or files.

---

## 28) Test harness (mechanics‑focused)

- **Mount plan**: verify RO sealing and RW carve‑outs; overlays behave correctly.

- **Seccomp**: unit tests for `openat2` resolution and ADDFD injection; race/TOCTOU cases.

- **Ptrace**: ensure attach limited to in‑ns; supervisor non‑attachable.

- **Network**: same‑port bind tests; egress toggle; DNS resolution inside ns.

- **Cgroups**: limits enforced; OOM behavior graceful; fork‑bomb contained.

- **Nix/containers/VMs**: end‑to‑end scenarios respecting toggles and restrictions.

---

## 29) Session sandboxes (delegated agent sessions)

`✓` Delegated agent sessions ([Delegated Agent Layer](../Delegated-Agent-Layer.md#local-linux-sandbox-realization)) run each command in a fresh, non‑interactive sandbox built by [`sandbox_core::SessionSandbox`](../../crates/sandbox-core/src/session.rs) from a `SessionSandboxConfig`. There is no supervisor and no dynamic gating: the boundary is fixed when the session is provisioned.

- **Filesystem.** The host tree is sealed read‑only (static mode, §5.4.1); a write anywhere but `writable_paths` fails with `EROFS`. Each writable path (for a delegated agent, only the session workspace) is bind‑mounted onto itself read‑write, so it is shared with the host.
- **Workspace pinning.** `SessionSandbox::new` opens each writable path once, with `openat2(O_PATH, RESOLVE_NO_SYMLINKS)` on its canonical form, and keeps the descriptor ([`PinnedDirectory`](../../crates/sandbox-core/src/process/pinned.rs)); the open descriptor fixes the directory's device and inode numbers. No launch resolves the path blindly again. The descriptor crosses into the setup helper (close‑on‑exec cleared for the helper only, set again on entry, and closed once the mount tree is final, so it never reaches the workload). Inside the sandbox's mount namespace the helper walks the path with `RESOLVE_NO_SYMLINKS`, requires the directory reached to have the pinned device and inode, and then binds it onto itself, re‑opens it writable after sealing (`open_tree(OPEN_TREE_CLONE)` + `mount_setattr` + `move_mount` on that verified descriptor) and enters it (`fchdir`) through that descriptor. It checks the identity once more right before `execve`. A workspace renamed away and replaced (by a symlink or another directory) after validation therefore fails the launch closed and is never written. Mounting directly from the supervisor's descriptor is not possible: `open_tree(2)` and a `/proc/self/fd/N` bind clone only mounts of the caller's own mount namespace (`EINVAL` on Linux 6.12).
- **Read view.** Only `readable_paths` of the read‑only tree are visible. The default, `DEFAULT_SESSION_READABLE_PATHS`, is `/nix`, `/run/current-system`, `/run/wrappers`, `/usr`, `/lib`, `/lib64`, `/bin`, `/sbin` and `/etc`, so `/home`, `/root`, `/var`, `/srv`, `/sys` and the rest of `/run` are hidden. Read visibility is part of the boundary: a read‑only mount does not stop `connect(2)` to a Unix socket, and a visible `/run` would expose host daemons such as rootful Podman or libvirt. `readable_paths = ["/"]` is an explicit opt‑in to the whole tree and is never used for delegated agents. `/tmp` and `/dev/shm` are private tmpfs mounts, `/dev` is minimal (§10), credential directories and host session IPC directories (§5.4.1) are hidden.
- **Network.** `SessionNetwork::Isolated` gives the sandbox a private network namespace with only loopback. Name resolution is restricted to a **hosts‑only allowlist** ([`process/hosts_only.rs`](../../crates/sandbox-core/src/process/hosts_only.rs)): `/etc/hosts` maps each allowlisted name to `127.0.0.1`, `/etc/resolv.conf` is empty, the `hosts:` line of `/etc/nsswitch.conf` is `files`, all three as read‑only binds, and the host `nscd` socket is hidden. Names are validated as RFC 1123 host names (no wildcards). The mode is refused unless the sandbox has a private network namespace without internet access, so neither `sandbox-net` nor slirp4netns is involved. Real allowlisted egress is the slirp4netns path of §20 with sandbox-core's filtering resolver ([`process/dns_filter.rs`](../../crates/sandbox-core/src/process/dns_filter.rs)), not this mode.
- **Identity and privileges.** An unprivileged user namespace maps the caller's UID and GID to themselves, written directly to `/proc/<pid>/{uid,gid}_map` (no `newuidmap`). The workload has empty capability sets, `NO_NEW_PRIVS`, and the deny‑risky seccomp filter (§10). It cannot create namespaces.
- **Process.** PID, UTS and IPC namespaces; a new session with no controlling terminal; the sandbox dies with its supervisor. The workload holds only its standard streams (inherited descriptors are marked close‑on‑exec before `execve`). A command without a working directory starts in the workspace, never in the supervisor's directory. The environment is cleared to the caller's explicit variables, plus `container=agent-harbor-sandbox` and, when the caller sets no `PATH`, a default one (`DEFAULT_SESSION_PATH`).
- **Lifecycle.** `SessionSandbox::spawn` returns a `SandboxedChild` with captured output, timeouts and kill‑on‑drop; a kill reaches every process of the sandbox. No user namespace means no sandbox: the launch fails closed.

The delegated‑agent provisioner [`LinuxSandboxProvisioner`](../../crates/ah-delegated-agent-session/src/sandbox.rs) maps each Wave F profile to `SessionSandboxConfig::isolated(workspace, hosts)`: `default-tight` resolves no name, `mastodon-egress` resolves only `mastodon.social`. Both are resolution‑only allowlists inside an isolated network namespace, not real egress.

Tests: [`crates/sandbox-core/tests/session_sandbox_e2e.rs`](../../crates/sandbox-core/tests/session_sandbox_e2e.rs) (read‑only root, hidden host files and daemon sockets, minimal `/dev`, hosts‑only resolution, unprivileged identity, seccomp denials, teardown, a workspace swapped after validation), [`crates/ah-delegated-agent-session/tests/sandbox_boundary_integration.rs`](../../crates/ah-delegated-agent-session/tests/sandbox_boundary_integration.rs) (the Delegated Agent Layer filesystem and egress verification points).

---

## 30) Launch mechanics: the setup helper

`✓` The sandbox is set up in a **freshly executed, single‑threaded process**, never in a forked copy of the supervisor. Bubblewrap has this property by being a separately executed program, and sandbox-core keeps it without one. Supervisors (`ah`, a delegated-agent session manager, `sbx-helper`) are multithreaded; a lock another thread holds at `fork` time stays held in the child forever, and the setup (mounts, network helpers, logging, allocation) is far from async‑signal‑safe.

- **Fresh exec.** Before forking, `ProcessManager::launch` serializes the whole launch (configuration, prepared hosts file, compiled seccomp program, host identity, pipe numbers) into a sealed memfd and builds the `execve` arguments. The forked child only rearranges descriptors and executes `/proc/self/exe` as `agent-harbor-sandbox-setup` with `AH_SANDBOX_CORE_SETUP_FD=<fd>` ([`process/setup_helper.rs`](../../crates/sandbox-core/src/process/setup_helper.rs)). It allocates nothing and reports its own failures with a raw `write` and `_exit`.
- **Every binary is its own helper.** An `.init_array` constructor in sandbox-core recognises the variable before `main`, removes it from the environment, and runs the setup; parent and helper are always the same build, and no separate helper binary is packaged. The helper re‑marks every inherited descriptor close‑on‑exec, refuses a descriptor that is not a sealed memfd, a parent that is not the named supervisor, and an `AT_SECURE` image (set‑ID or file capabilities). A malformed request exits with status 1 and one stderr line before `main`.
- **The helper runs unbound.** A launcher bound to an AgentHarborFS interpose branch (an `ah sandbox` inside [`ah branch exec`](../CLI/snapshot.md#branches-isolated-by-process-interposition)) carries the interpose shim in `LD_PRELOAD`. The helper is started without the shim (the other preloaded libraries stay, and the forked child issues the `execve` system call directly so the shim's exec hook cannot put it back), because the shim would make the helper's mount‑tree construction operations of the branch rather than of the namespace being built. The workload is executed with the caller's whole `LD_PRELOAD` again, so it and everything it starts stay bound to the branch, and the directory holding the branch's daemon endpoint is carried across like the sandbox's own interpose runtime directory.
- **Setup‑failure reporting.** Every setup failure writes one `agent-harbor sandbox: <message>` line to the sandbox's stderr (formatted into a fixed buffer, control characters replaced), then exits with status 1. A caller without a tracing subscriber still sees why the command did not run.
- **Setup‑log forwarding.** The helper's tracing events travel over a close‑on‑exec log pipe, one line per event, and a forwarder thread in the supervisor re‑emits them under the target `sandbox_core::setup` with `origin` and `sandbox_pid` fields ([`process/setup_log.rs`](../../crates/sandbox-core/src/process/setup_log.rs)). The supervisor waits (bounded) for the pipe to drain, so the diagnostics precede the reported outcome.
- **Security‑relevant setup is fatal.** Clearing the ambient capability set, emptying the bounding set and locking the securebits (when the helper holds `CAP_SETPCAP`), `setgroups` (unless the namespace denies it), `setresgid`, `setresuid`, `NO_NEW_PRIVS` and sealing a configured read‑only path all abort the launch on failure instead of logging a warning.

Tests: [`crates/sandbox-core/tests/fork_safety_e2e.rs`](../../crates/sandbox-core/tests/fork_safety_e2e.rs) (launches while another thread holds the tracing subscriber's lock, concurrent launches under a slow subscriber, the fresh‑exec helper, log forwarding, no setup descriptor reaching the workload, stray setup requests refused before `main`).

---

## 31) Nested sandboxes `[status:proposed]`

> Requested by the operator on 2026-12-05. The design below is
> agent-proposed and awaits review; it is implemented as described.

An `ah sandbox` can run inside another `ah sandbox` when the **outer**
sandbox's creator allows it. The case it serves: a CI runner that is itself a
sandbox job, running a CI job that starts its own sandbox (a gate that runs an
agent in a sandbox, or a test suite of Agent Harbor itself).

Without the opt-in, an inner launch fails at the first step of §21. The outer
sandbox hides the user bus (§5.4.1, "Host session IPC is hidden"), so the
inner `ah` cannot ask the user manager for a scope. Its cgroupfs is read-only,
so it could not create one either. Both refusals stay the default.

### 31.1 The opt-in

- **Who opts in.** The creator of the outer sandbox, per launch:
  `ah sandbox --allow-nested-sandbox yes`, or
  `"allowNestedSandbox": true` in the `sandbox` object of a sandbox job's
  request
  ([Direct-Sandbox-Launch](../REST-Service/Direct-Sandbox-Launch.md#launch)).
  The default is `no`. There is no configuration-file key and no environment
  variable for it, so nesting is never switched on for every sandbox at once.
- **Never the inner workload.** Nothing the workload sets, writes or runs can
  create the delegation. It exists only if the outer launcher built it
  before the workload started (§31.2). An inner `ah` only detects it (§31.3).
- **Linux only.** On macOS and Windows `--allow-nested-sandbox yes` is
  refused before anything starts.
- **Incompatible launches are refused.** The opt-in needs the full sandbox
  mount tree with a mount, user and PID namespace (every `ah sandbox`
  launch has them). It is refused, before anything starts, together with:
  - the deny-risky seccomp filter (§10), which denies `unshare` and so every
    nested namespace;
  - the minimal `/dev` of session sandboxes (§29), which has no
    `/dev/net/tun`;
  - a host whose cgroup v2 hierarchy is not mounted with `nsdelegate`
    (§31.6 explains why it is required).

### 31.2 What the outer sandbox delegates

**A cgroup subtree with its own cgroup namespace.** The outer launcher builds
this layout below its delegated root (§21):

```text
<delegated root>/
  ah-supervisor/            the outer ah (never in the subtree below)
  sbx-<uuid>/               the outer limits: pids.max, memory.max, …
    job/                    the delegated subtree; the cgroup-namespace root
      workload/             where the outer workload starts
```

- `sbx-<uuid>/` holds the outer sandbox's limits, set and verified exactly as
  in §21. The workload can neither see nor write it. With nesting allowed it
  also enables the `cpu`, `memory` and `pids` controllers the host offers in
  its `cgroup.subtree_control`, so a nested sandbox can enforce the same
  kinds of limits. It holds no process. The outer launcher does not attach
  itself to it, because a cgroup that distributes controllers cannot hold
  processes; it stays in `ah-supervisor/`.
- `job/` is the delegated subtree. The launcher creates it and caps
  `cgroup.max.descendants` (`512`) and `cgroup.max.depth` (`16`) on it,
  which bounds the kernel memory the workload can spend on cgroups. It marks
  `job/` as delegated with the extended attribute `user.delegate=1`. That is
  the marker systemd puts on a cgroup it delegates to a user, so the inner
  side needs no Agent Harbor-specific signal. `job/` holds no process.
- `job/workload/` is where the workload starts.
- **Order.** The setup helper (§30) moves itself into `job/` before it
  unshares its namespaces. It adds `CLONE_NEWCGROUP` to the unshare, so the
  new cgroup namespace is rooted at `job/` and owned by the sandbox's user
  namespace. It then moves itself into `job/workload/`, before it forks the
  namespace init, so every workload process starts there.
- **The mount.** After the tree is sealed (§5.4.1), the sandbox init mounts a
  fresh `cgroup2` at `/sys/fs/cgroup` (`nosuid,nodev,noexec`). Its root is the
  namespace root, `job/`. It is the one writable mount of `/sys`. The host's
  cgroupfs below it stays read-only and locked. A failure at any of these
  steps aborts the launch.

Inside the outer sandbox, `/proc/self/cgroup` reads `0::/workload`, and
`/sys/fs/cgroup` shows `job/`'s files and `workload/`.

**Locked mounts inside a writable area.** A launcher hides its own state
directories (§5.2) behind read-only mounts. When its `HOME` lies inside the
workspace it hands to a sandbox, those mounts are inside that workspace. A
mount namespace copied into a less privileged user namespace receives every
read-only mount locked (`MNT_LOCK_READONLY`, mount_namespaces(7)). So a
sandbox started one level further down finds locked read-only mounts inside
its workspace, and the single recursive `mount_setattr` that re-opens a
writable area (§5.4.1, "Sealing") fails as a whole with `EPERM`. A writable
area is therefore re-opened like this (`mount_api::reopen_writable`):

- the recursive call first;
- on `EPERM`, each mount listed at or below the area on its own, reached by
  descriptor: opened with `openat2` and `RESOLVE_NO_SYMLINKS`, so no symbolic
  link is followed in any component, and changed through that descriptor
  only if `statx` reports the listed mount's id. A process sharing the area
  therefore cannot redirect the change by swapping a directory for a link.
  A listed mount not reachable that way (a link at or above its mount point,
  a mount covered by a later one, a vanished mount point) is skipped.

A mount the kernel still refuses stays read-only. That is the safe direction,
and such a mount is never the area's content: it is an enclosing level's
hiding of its own state, which stays hidden. The area's own mount must
become writable, or the launch fails. A top-level sandbox never meets a
locked mount, so for it nothing changes. Measured 2026-12-05: before this,
a third level whose launchers kept `HOME` inside the workspace failed with
`mount_setattr(clear RDONLY) … Operation not permitted`; the test of §31.8
covers it.

**`/dev/net/tun`.** It stays reachable when nesting is allowed, so the inner
sandbox can run slirp4netns (§20). `ah sandbox` keeps the host's `/dev` today
([issue](../../issues/2026-12-01-ah-sandbox-keeps-the-hosts-dev-so-kvm-tun-vsock-gpu-and-the-callers-terminals-are-reachable.org)).
When that is narrowed, a sandbox that allows nesting keeps `/dev/net/tun`.

**User namespaces and procfs.** Nothing more is needed:

- The outer workload already creates user, mount, PID and network
  namespaces (§5.4.1, "Sealing"). Its mounts arrive locked in them.
- It can mount a fresh procfs in a nested PID namespace, because the outer
  `/proc` is fully visible.
- A nested `sysfs` mount is refused by the kernel ("mount too revealing").
  The inner sandbox does not mount one.

These were measured on Linux 7.2.8 inside a static-mode `ah sandbox` on
2026-12-05.

### 31.3 How an inner `ah` uses it

`ah` acquires its delegated root (§21) in one of three ways, chosen in this
order:

1. **Relaunched.** `ah` already runs in a scope of its own, carrying the
   private relaunch marker. This is unchanged.
2. **In place.** `ah` uses the delegated subtree it is already in, when all of
   these hold:
   - `/sys/fs/cgroup` is a cgroup v2 mount;
   - its root carries `user.delegate=1`;
   - `/proc/self/cgroup` names a cgroup strictly below that root, which
     exists under `/sys/fs/cgroup`. So the mount's root is the cgroup
     namespace root;
   - the mount is writable, and `ah` may write the root's directory,
     `cgroup.procs` and `cgroup.subtree_control`.

   The root itself is the delegated root, and nothing is created between
   them. `ah` enables the controllers its limits need in the root's
   `cgroup.subtree_control`, which is delegatable. It creates its own
   `sbx-<uuid>/` there, beside `workload/`, and moves itself in before it
   forks. At teardown it moves itself back to the cgroup it came from and
   removes `sbx-<uuid>/` (§21). Concurrent inner sandboxes share the root,
   each with its own `sbx-<uuid>/`. The in-place mode keeps no state, so a
   launch that re-runs itself (a branch view) detects it again. No
   `systemd-run` is involved.

3. **Through the user manager.** `ah` asks for a fresh scope over the user
   bus. This is unchanged.

Detection fails closed:

- If the marker is present but any other condition fails, the launch is
  refused, naming the condition. A read-only mount with the marker is what a
  sandbox that does not allow nesting shows when it runs inside one that
  does (the outer delegation, sealed). Its refusal also carries the message
  below, which names the flag. A read-only mount, a cgroup outside the
  mount's root and an unwritable `cgroup.subtree_control` are examples. `ah`
  does not fall back to the user manager.
- If there is no marker, `container=agent-harbor-sandbox` is set and
  `/sys/fs/cgroup` is not writable, the process runs in an Agent Harbor
  sandbox that does not allow nesting. The launch is refused with this
  message (one line):

  ```text
  this process runs inside an Agent Harbor sandbox that does not allow
  nested sandboxes: its cgroup filesystem is read-only and its user bus is
  hidden, so a nested sandbox could not enforce its resource limits; start
  the outer sandbox with --allow-nested-sandbox yes (sandbox jobs:
  sandbox.allowNestedSandbox)
  ```

- Otherwise the user-manager path runs as before, with its own error when no
  manager answers.

The in-place mode also serves a runner that gives a job a delegated subtree
in its own cgroup namespace, marked `user.delegate=1`, and no user bus.

An inner `ah` that itself allows nesting builds §31.2 again inside its own
`sbx-<uuid>/`. Nesting therefore recurses, up to the kernel's limit of 32
nested user namespaces and `job/`'s `cgroup.max.depth`.

### 31.4 Resource limits

cgroup v2 limits are hierarchical: a process is held to the tightest limit
of every ancestor of its cgroup. An inner sandbox's `sbx-<uuid>/` lies below
the outer's `sbx-<uuid>/job/`, so the outer `memory.max`, `pids.max` and
`cpu.max` bound the inner workload whatever the inner launch asks for. A
larger inner request is accepted, verified on the inner cgroup (§21) and
ineffective beyond the outer bound. The inner defaults are computed from the
host's capacity, as on the host
([host-relative resource defaults](../Configuration.md#host-relative-resource-defaults)),
and are capped the same way. A smaller inner limit is enforced on the inner
workload alone. The outer launcher, in `ah-supervisor/`, is outside both.

### 31.5 Network

The inner sandbox's namespaces are created inside the outer's network
namespace:

- **Isolated inner (the default).** It has only its own loopback.
- **`--allow-network yes`.** The inner slirp4netns runs in the outer sandbox
  and attaches to the outer's network namespace. The inner egress is
  therefore at most the outer's: none when the outer is isolated. When the
  outer's egress is filtered, the outer's filter applies to the inner too.
- **`10.0.2.2`.** The inner slirp4netns keeps `--disable-host-loopback`
  (§7). Its `10.0.2.2` would forward to the outer namespace's loopback, never
  to the host's.
- **nftables.** The inner rules (§7, §20) are installed in the inner
  namespace, by the inner setup, which holds `CAP_NET_ADMIN` there. They
  cannot change the outer's rules.

### 31.6 Threat model

The inner workload, and the outer workload that started it, are untrusted.
The delegation gives them a writable cgroup filesystem, which §5.4.1
otherwise forbids, because the caller owns the sandbox's own `sbx-<uuid>/`.
What they can and cannot reach:

- **They can** create cgroups below `job/`, up to its descendant and depth
  caps. They can move their own processes among those cgroups, set limits on
  them, and freeze or kill them. They can enable delegatable controllers and
  read the counters of the subtree. None of this reaches outside `job/`.
- **They cannot raise or remove the outer limits.** Those are on
  `sbx-<uuid>/`, above the namespace root, which is not visible in the
  workload's `cgroup2` mount: a mount in a cgroup namespace shows only that
  namespace's root and below. The host's cgroupfs under it is read-only and
  locked. A fresh `cgroup2` mount the workload makes in a namespace of its own
  is rooted at its own cgroup, which lies inside `job/`. That mount needs a
  user namespace that owns the cgroup namespace, so without a new cgroup
  namespace it is refused.
- **They cannot write `job/`'s own limits.** With `nsdelegate`, only
  `cgroup.procs`, `cgroup.threads` and `cgroup.subtree_control` of a cgroup
  namespace root can be written from inside the namespace. Every other file
  answers `EPERM`, `memory.max`, `cgroup.max.descendants` and
  `cgroup.max.depth` among them. Measured on 2026-12-05.
- **They cannot migrate out.** With `nsdelegate`, a migration must have both
  its source and its destination inside the writer's cgroup namespace, so no
  process leaves `job/`. Processes outside the outer sandbox, the outer
  launcher in `ah-supervisor/` included, are also absent from its PID
  namespace and cannot be named.
- **Why `nsdelegate` is required.** Without it, the namespace root is no
  delegation boundary: an unprivileged process could write the files of
  `job/` and migrate processes across the root. The launch refuses rather
  than run on such a host.
- **Why `job/`, and not `sbx-<uuid>/` itself.** With `nsdelegate` alone,
  delegating `sbx-<uuid>/` would already make its limits unwritable. Putting
  the namespace root one level lower keeps the outer limits out of the
  workload's view entirely. They then stay protected by visibility, not only
  by the write rule, and the workload's `memory.max` at its root reads
  `max`. The test of §31.8 checks that.
- **Not new.** User, mount, PID and network namespaces were already open to a
  static-mode workload. The delegation adds the cgroup filesystem and its
  kernel interface to the attack surface. Kernel defects in them are out of
  scope, as everywhere in this document (§1).

### 31.7 Non-goals

- **Agent launches.** Nesting below `ah agent start`, the REST task
  substrates or session sandboxes (§29) is not offered. They keep their
  read-only cgroupfs. Session sandboxes cannot create namespaces at all.
- **The user bus.** An inner `systemd-run --user` stays impossible: the bus
  stays hidden in every posture (§5.4.1).
- **Containers.** A nested container runtime still runs without cgroup
  management (§9, §23.1). The delegated subtree serves a nested `ah`.
  Pointing a container runtime at it is not specified.
- **Hiding the inner sandbox from the outer.** The outer workload, which
  created the inner sandbox, can see its processes, cgroups and files.
  Nesting isolates the inner workload from the outer one, not the reverse.
- **Snapshot providers inside.** A nested `ah` reaches no host snapshot daemon
  ([issue](../../issues/2026-10-12-a-nested-sandbox-cannot-use-the-root-owned-snapshots-daemon-because-its-owner-maps-to-overflow-uid.org)).
  Inner launches use `--fs-snapshots disable` or a provider they can run
  themselves.
- **Escaping the workspace owner worker from the scope.** On the host, a
  workspace's owner-liveness worker is started outside the delegated scope
  (`escape_delegated_scope_prefix`). In place there is no manager to start it
  elsewhere, so it runs in the inner `ah`'s own cgroup.

### 31.8 Tests

All of them run the real `ah` binary inside a real outer `ah sandbox`
([`crates/ah-cli/tests/sandbox_nested_linux.rs`](../../crates/ah-cli/tests/sandbox_nested_linux.rs)):

- **The command runs.** An inner sandbox runs a command, and its status
  reaches the caller.
- **Limits stack.** An inner workload allocating more than the outer
  `memory.max` is killed although the inner limit is larger. A second inner
  workload, under the outer bound but over a smaller inner limit, is killed
  too. A control under both limits completes.
- **The view and its limits.** Inside the outer sandbox:
  - `/proc/self/cgroup` is `0::/workload`;
  - `memory.max` at the namespace root reads `max`;
  - writing it fails;
  - a mount of a fresh `cgroup2` in a nested user namespace without its own
    cgroup namespace fails.
- **Inner network isolation.** The inner sandbox sees only its own loopback.
  It binds a port the outer workload is already listening on, so its network
  namespace is not the outer's. With egress allowed, its slirp4netns starts
  inside the outer sandbox and gives it a `tap0`.
- **Negative: no opt-in.** An inner launch in an outer sandbox without the
  opt-in fails with the §31.3 message.
- **Three levels.** An inner sandbox inside a middle one inside the outer,
  both allowing nesting. The inner command's status comes back through both
  levels. A fill over the outer `memory.max` is killed although the middle
  and inner limits are larger. A fill over the middle's `memory.max` is
  killed although the inner limit is larger. A control under all three
  completes. A middle level without the opt-in refuses the inner launch with
  the §31.3 message, although the outer allows nesting.
- **Launchers' homes inside the workspace.** Three levels whose middle and
  innermost launchers keep `HOME` inside the shared workspace. The innermost
  command writes to the workspace, and the host sees the file. The middle
  launcher's hidden state stays hidden: nothing of it is listed, and nothing
  written there reaches the host.
- **Negative: the inner sandbox is confined.** From the inner workload,
  writing `cgroup.procs` or `cgroup.subtree_control` under `/sys/fs/cgroup`
  fails.

Mutation checks run against the same tests:

- delegating `sbx-<uuid>/` instead of `job/`;
- dropping `CLONE_NEWCGROUP`;
- starting the workload in `job/` instead of `job/workload/`;
- accepting a delegated root without the marker;
- an `ah` inside a sandbox ignoring its own `--allow-nested-sandbox yes`,
  so the opt-in does not propagate below the first level;
- re-opening a writable area with the single recursive call only, so a
  locked mount inside it fails the launch.

Each must fail at least one test.

## Rationale

### Why binding the host Docker socket is dangerous

Binding `\/var\/run\/docker.sock` into the sandbox hands the sandboxed process **full, host‑level control** of the Docker daemon, which typically runs as **root**. Through the Docker API, a sandboxed process can:

- **Launch privileged containers** (`--privileged`, `--cap-add=ALL`), bypassing your sandbox’s seccomp/capability limits.

- **Mount the host filesystem** into a container (`-v /:/host`), read/write arbitrary host files, and exfiltrate secrets.

- **Join host namespaces** (`--pid=host`, `--net=host`) to inspect/affect host processes and networking, defeating PID/net isolation.

- **Access devices and kernel interfaces** (e.g., `--device`, `--security-opt`), potentially escalating to kernel compromise.

- **Bypass your gating logic:** all sensitive operations are performed by the **daemon outside the sandbox**; your in‑sandbox seccomp/fanotify policies do not apply to the daemon’s actions.

**Safer alternatives:** run **rootless containers** (Podman or Docker‑rootless) _inside_ the sandbox; or use a **policy‑enforced remote builder** with strict authentication and no privileged flags.

---

## Implementation

- [`crates/ah-sandbox`](../../crates/ah-sandbox): Cross-platform path classification, policy builder, and provider traits.
- [`crates/sandbox-core`](../../crates/sandbox-core): The native Linux sandbox: namespaces, the launcher and its setup helper ([`src/process/setup_helper.rs`](../../crates/sandbox-core/src/process/setup_helper.rs), [`src/process/setup_log.rs`](../../crates/sandbox-core/src/process/setup_log.rs)), the hosts-only resolver ([`src/process/hosts_only.rs`](../../crates/sandbox-core/src/process/hosts_only.rs)) and the session API ([`src/session.rs`](../../crates/sandbox-core/src/session.rs)).
- [`crates/sandbox-fs`](../../crates/sandbox-fs): Mount planning, read-only sealing and overlays.
- [`crates/sandbox-seccomp`](../../crates/sandbox-seccomp): Seccomp BPF filter compiler, user-notification supervisor and the deny-risky program ([`src/deny_risky_filter.rs`](../../crates/sandbox-seccomp/src/deny_risky_filter.rs)).
- [`crates/sandbox-cgroups`](../../crates/sandbox-cgroups): Cgroups v2 subtree resource limits management.
- [`crates/sandbox-net`](../../crates/sandbox-net): Network namespace and unprivileged slirp4netns integration.
- [`crates/ah-cli/src/sandbox.rs`](../../crates/ah-cli/src/sandbox.rs): CLI entry point for `ah sandbox`.
- [`crates/ah-delegated-agent-session/src/sandbox.rs`](../../crates/ah-delegated-agent-session/src/sandbox.rs): `LinuxSandboxProvisioner`, the delegated-agent session provisioner over `SessionSandbox`.

## Key Integration Tests

- [`crates/ah-cli/tests/sandbox_path_classes.rs`](../../crates/ah-cli/tests/sandbox_path_classes.rs): Asserts §5.2 path classification invariants end-to-end (workspace CoW, overlay caches, read-only passthrough, blacklisted paths, drive-wide default-deny).
- [`crates/ah-cli/tests/sandbox_workspace_agentharborfs.rs`](../../crates/ah-cli/tests/sandbox_workspace_agentharborfs.rs): Tests `ah sandbox` with AgentHarborFS copy-on-write workspace isolation and disable fallback.
- [`tests/cgroup-enforcement/src/test_orchestrator_unix.rs`](../../tests/cgroup-enforcement/src/test_orchestrator_unix.rs): Tests cgroups v2 resource ceilings (`pids.max`, `memory.max`, `cpu.max`) under memory and fork pressure.
- [`crates/sandbox-core/tests/session_sandbox_e2e.rs`](../../crates/sandbox-core/tests/session_sandbox_e2e.rs): Session sandbox boundary (§29): read-only root, hidden host files and daemon sockets, minimal `/dev`, hosts-only resolution, unprivileged identity, seccomp denials, teardown.
- [`crates/sandbox-core/tests/fork_safety_e2e.rs`](../../crates/sandbox-core/tests/fork_safety_e2e.rs): Fork safety, setup helper and setup-log forwarding (§30).
- [`crates/ah-cli/tests/sandbox_nested_linux.rs`](../../crates/ah-cli/tests/sandbox_nested_linux.rs): Nested sandboxes (§31): an inner `ah sandbox` in a real outer one, the delegated view, stacked memory limits, the inner network, and the refusals without the opt-in and outside the delegated subtree.
- [`crates/sandbox-core/tests/slirp4netns_hardening_e2e.rs`](../../crates/sandbox-core/tests/slirp4netns_hardening_e2e.rs): slirp4netns's confinement (§7). It is probed and run with `--enable-sandbox --enable-seccomp`, by absolute path, never through a relative `PATH` entry. One without either option, or with a libslirp below 4.6.0 or unreported, is refused. From inside its confinement a host Unix socket (path and abstract) and a datagram pair are refused, and a leaked inheritable socket is not inherited. With the real slirp4netns, two stacked filters run on it, and the workload's TCP connection reaches the host through it.
- [`crates/sandbox-seccomp/tests/deny_risky_filter_enforcement.rs`](../../crates/sandbox-seccomp/tests/deny_risky_filter_enforcement.rs): Each deny-risky rule enforced in a real process, with process, thread, Node.js and Tokio creation still working (§10).
- [`crates/ah-delegated-agent-session/tests/sandbox_boundary_integration.rs`](../../crates/ah-delegated-agent-session/tests/sandbox_boundary_integration.rs): Delegated-agent filesystem isolation and egress allowlist through `LinuxSandboxProvisioner`.
- [`crates/ah-cli/tests/sandbox_necessary_services.rs`](../../crates/ah-cli/tests/sandbox_necessary_services.rs): The necessary services (§7): from inside a sandbox restricted to an egress allowlist, a capture route's host-loopback upstream is reachable, the REST server is reachable as its session listener and refuses an unauthenticated call while answering the session's token, and the main REST port and an unrelated host-loopback port are not. A second cell checks telemetry: the capture wrapper's exporter, installed inside the sandbox, gets its LLM span to the session's collector on the host's loopback through the session listener's telemetry ingest. The span keeps the session's trace context and carries the session's `ah.session_id`. The ingest refuses an unauthenticated call, and the collector's port stays unreachable.
- [`tests/fs-snapshots-test-harness/tests/smoke.rs`](../../tests/fs-snapshots-test-harness/tests/smoke.rs): Validates `ah sandbox` snapshot workspace isolation and mounting under load.
