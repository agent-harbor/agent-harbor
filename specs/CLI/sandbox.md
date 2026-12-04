# AH CLI: Sandbox Execution

[← Back to CLI Overview](README.md)

---

## Sandbox Execution (`ah sandbox ...`)

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines the CLI command syntax, option flags, environment variables, and exit codes for running commands within isolated sandboxes across Linux, macOS, and Windows.

For platform-specific isolation architecture, mount policies, syscall filtering, and security models, see the domain specifications:

- [Agent-Harbor-Sandboxing-Strategies.md](../Sandboxing/Agent-Harbor-Sandboxing-Strategies.md)
- [Local-Sandboxing-on-Linux.md](../Sandboxing/Local-Sandboxing-on-Linux.md)
- [Local-Sandboxing-on-macOS.md](../Sandboxing/Local-Sandboxing-on-macOS.md)
- [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md)
- [Configuration.md](../Configuration.md)

---

## Purpose

`ah sandbox` runs an arbitrary command under the same isolation and workspace
machinery Agent Harbor gives agents. It has two jobs:

- **Testing the sandboxes.** It is the direct entry point to every sandbox
  backend, so isolation properties are verified by running real probes under
  `ah sandbox` (the path-class suite, egress and conformance probes), with no
  agent in the loop.
- **Running builds and tests, locally and in CI**, with the features agents get:
  - **starting-point provisioning**: a prepared workspace state with prebuilt
    artifacts and caches ([Session-Starting-Points](../Session-Starting-Points.md)),
    plus AgentHarborFS branches and filesystem snapshots;
  - **strong isolation on every OS**: on Linux, the native user-namespace
    sandbox. macOS and Windows have no user namespaces, so their native
    sandboxes approximate the same properties: a per-process filesystem view
    (copy-on-write workspace, hidden credential paths), no network unless
    allowed, resource limits, and no escape
    ([macOS](../Sandboxing/Local-Sandboxing-on-macOS.md),
    [Windows](../Sandboxing/Local-Sandboxing-on-Windows.md));
  - **daemon-managed jobs** with lifetimes and labels, for CI runner pools.

It supports every sandbox kind: `local`, `devcontainer`, `vm`, and `disabled`.
`disabled` is policy-gated and serves as the unconfined control for comparison
runs. ⚠ Today only `local` is implemented; see
[Planned Changes: `ah sandbox` on every sandbox kind](#planned-changes-ah-sandbox-on-every-sandbox-kind).

---

## Synopsis

```text
ah sandbox [OPTIONS] [--] <COMMAND> [ARGS...]
```

Runs `<COMMAND>` inside a sandboxed environment with filesystem isolation, resource limits, and network restrictions. Configuration is loaded with the standard precedence hierarchy:

```text
CLI flags > Environment variables > CLI config file > Repo-local config > Repo config > User config > System config
```

---

## Options

### Execution Mode & Security

- `--mode <dynamic|static>`:
  Selects the sandbox access mode:
  - `dynamic` (default): Interactive read allow-list where unapproved filesystem accesses block until approved via the supervisor prompt.
  - `static`: Non-interactive read-only access to host tools and dependencies, blocking access to sensitive credential locations via blacklist.
- `--allow-network <BOOL>`:
  Allow network egress (default: `no` / `false`). On Linux, unprivileged NAT egress is provided via `slirp4netns` or network namespaces.
- `--allow-containers <BOOL>`:
  Enable rootless container runtime device access inside the sandbox (`/dev/fuse`, container storage directories). Host Docker sockets are never exposed.
- `--allow-vms <BOOL>`:
  Permit nested virtual machine workloads inside the sandbox using user-mode networking.
- `--docker-api <BOOL>` `[status:approved]`:
  Start a Docker-compatible API for the sandbox (Linux, default `no`): a per-launch `podman system service` at `/run/docker.sock`. The workload gets `DOCKER_HOST`, `CONTAINER_HOST` and `DOCKER_CONFIG` pointing at it ([Local-Sandboxing-on-Linux § 23.1](../Sandboxing/Local-Sandboxing-on-Linux.md#231-a-docker-compatible-api-in-a-static-mode-sandbox-statusproposed)). It requires `--allow-containers yes`, and with `--allow-containers no` it fails with exit code `2`. On a host without podman, `newuidmap`/`newgidmap`, or a subordinate id range for the caller, the launch fails with exit code `1`, naming what is missing. Its container state lives in a fresh directory under `$XDG_STATE_HOME/agent-harbor/sandbox-containers/`, which is removed when the sandbox exits. With `--via-daemon` it is forwarded as the job's `sandbox.dockerApi`, and the state lives in the job's directory instead. The hidden `--container-state-dir <DIR>` flag, through which the daemon names that directory, is written only by the daemon and refused with `--via-daemon`, like the `--notification-drain-*` flags.
- `--allow-kvm <BOOL>`:
  Expose `/dev/kvm` hardware acceleration device nodes when permitted (Linux). `[status:approved]`, offered once the host-`/dev` exposure is fixed ([issue](../../issues/2026-12-01-ah-sandbox-keeps-the-hosts-dev-so-kvm-tun-vsock-gpu-and-the-callers-terminals-are-reachable.org)). With `no`, `/dev/kvm` is hidden, and opening it in the sandbox fails. Today `no` hides nothing ([Local-Sandboxing-on-Linux § 23.2](../Sandboxing/Local-Sandboxing-on-Linux.md#232-devkvm-in-a-static-mode-sandbox-statusproposed)). Neither value exposes `vhost` or `vsock` devices. For `--via-daemon` jobs, an omitted value means `no`.
- `--seccomp <BOOL>`:
  Enable seccomp system call filtering (Linux, default: `yes`).
- `--debug <BOOL>`:
  Allow in-sandbox debugging operations (e.g., `ptrace`, `/proc/<pid>/mem`). Confined strictly to child processes inside the sandbox session. Defaults to `false` for untrusted sessions.
- `--no-escape`:
  Disable the supervisor-mediated escape hatch. Guarantees no interactive privilege escalation can be requested (recommended for CI pipelines and automated test runs).

### Memory & Executable Protection

- `--mmap-exec-policy <deny-all|deny-with-allowlist|allow-all>`:
  Policy governing executable memory mappings (`file-map-executable`).
- `--mmap-exec-allow <PATH>`:
  Allowlist paths permitted for executable mmaps when policy is set to `deny-with-allowlist`. May be repeated.

### Filesystem Isolation & Snapshots

- `--mount-rw <PATH>`:
  Bind-mount an additional host directory as writable inside the sandbox. May be specified multiple times.
- `--overlay <PATH>`:
  Mount a path with copy-on-write overlay protection, preserving the host path while recording writes to a per-session temporary scratch directory. May be specified multiple times.
- `--blacklist <PATH>`:
  Explicitly block/hide paths inside the sandbox view. Added to the platform-default blacklists (`~/.ssh`, `~/.aws`, `~/.gnupg`, Keychains, etc.).
- `--tmpfs-size <SIZE>`:
  Size ceiling for isolated `/tmp` tmpfs mount (e.g., `256m`, `1G`, `2G`).
- `--branch <BRANCH_ID>`:
  Attach to an existing AgentHarborFS branch instead of provisioning a fresh one, allowing persistent branch state across sandbox invocations.
- `--agentharborfs-socket <PATH>`:
  Path to an existing running AgentHarborFS daemon control socket, reusing the active daemon.
- `--fs-snapshots <PROVIDER>`:
  Filesystem snapshot provider selection (`auto`, `agentharborfs`, `git`, `zfs`, `btrfs`, `disable`).

### Resource Governance & Quotas (cgroups v2 / Job Objects)

Each flag overrides one resource key; a key no flag or configuration sets takes
its [host-relative default](../Configuration.md#host-relative-resource-defaults)
(no CPU quota, 80% of host memory, 256 PIDs per CPU, `/tmp` of half the memory
budget).

- `--pids-max <N>`:
  Maximum number of processes permitted in the sandbox cgroup or Job Object (fork-bomb containment).
- `--memory-max <SIZE>`:
  Hard ceiling for memory usage (e.g., `512m`, `2G`, `4G`). Triggers kernel OOM kill if exceeded.
- `--memory-high <SIZE>`:
  Soft watermark for memory usage (e.g., `256m`, `1G`). Triggers proactive memory reclaim and throttling.
- `--cpu-max "<QUOTA> <PERIOD>"`:
  CPU quota and period in microseconds (e.g., `"400000 100000"` for four CPUs' worth). No quota by default.

### Agent Harbor Sessions

- `--session-id <ID>`:
  Run the workload as Agent Harbor session `<ID>`. It is exported to the workload as `AH_SESSION_ID`, so a nested `ah agent start` takes it as its own session. The session's **notification drain endpoint** is hosted by this process, outside the sandbox. Its directory is carried in read-only, and it is handed to a nested `ah agent start`. A notification hook inside can then drain the session's queue even where the sandbox denies writes to the daemon database, as the static mode does ([Agent-Notification-Channel.md](../Agent-Notification-Channel.md) § "The drain endpoint"). The session is never taken from an ambient `AH_SESSION_ID`, which names the enclosing session. Environment: `AH_SANDBOX_SESSION_ID`. With `--via-daemon` it is forwarded to the job as that variable. The job's endpoint is scoped to the job's authenticated tenant and the daemon's own database, never to values from the forwarded environment. The hidden `--notification-drain-org` and `--notification-drain-database` flags carry that scope; the daemon writes them, and they are refused with `--via-daemon`. The flag takes effect in the Linux launcher only; on other platforms `ah sandbox` accepts and ignores it.

### Daemon Sandbox Jobs

With `--via-daemon`, the local daemon is started if it is not already running.
The command is launched as a **sandbox job**, its stdout and stderr are
streamed to this terminal, and `ah sandbox` exits with the job's exit status.
Ctrl-C destroys the job. Piped (non-terminal) stdin of up to 1 MiB and this
process's environment are forwarded to the job. The daemon runs the job
through the same sandbox launcher as the direct path, always in static mode
with the escape hatch disabled.

- `--via-daemon`:
  Run as a sandbox job of the local daemon (auto-started). Environment: `AH_SANDBOX_VIA_DAEMON=1`.
- `--detach`:
  Like `--via-daemon`, but print the created sandbox job as JSON and return immediately.
- `--ttl <SECONDS>`:
  Job lifetime (`--via-daemon`/`--detach`); the job is destroyed when it elapses. Server default when omitted.
- `--job-name <NAME>`:
  Job name, unique among live jobs (`--via-daemon`/`--detach`).
- `--label <KEY=VALUE>`:
  Job label (`--via-daemon`/`--detach`; repeatable).
- `--from-snapshot <STARTING_POINT_ID>`:
  Start the job's workspace as a writable branch of this starting point instead
  of the current directory (implies `--via-daemon`; the same id
  `ah task --from-snapshot` takes). The job's writes go to its branch, which is
  dropped with the job; the starting point is never modified. The request
  carries `startingPoint: { "snapshotId": … }` and no `workingDirectory`. The
  daemon needs a snapshot provider that can branch (AgentHarborFS, ZFS, Btrfs);
  without one, or for an unknown id, the launch fails with the server's `422`.

With `--via-daemon`/`--detach`, the options that only make sense for an
interactive in-process sandbox are **rejected with an error rather than
ignored**: `--mode dynamic`, `--allow-vms`, `--seccomp`, `--debug`,
`--mmap-exec-*`, `--mount-rw`, `--overlay`, `--blacklist`,
`--agentharborfs-socket`, `--branch`.

The lifecycle, TTL, cleanup and REST endpoints a job goes through are
specified in [Direct-Sandbox-Launch](../REST-Service/Direct-Sandbox-Launch.md);
daemon discovery and on-demand start in
[Auto-Daemonization](../Auto-Daemonization.md).

---

## Environment Variables

All sandbox parameters may be configured or overridden using `AH_SANDBOX_*` environment variables:

| Variable                        | Config Key                   | Description                            |
| :------------------------------ | :--------------------------- | :------------------------------------- |
| `AH_SANDBOX_MODE`               | `sandbox.mode`               | `dynamic` or `static`                  |
| `AH_SANDBOX_DEBUG`              | `sandbox.debug`              | Boolean toggle for ptrace/debugging    |
| `AH_SANDBOX_ALLOW_NETWORK`      | `sandbox.allow-network`      | Boolean toggle for network egress      |
| `AH_SANDBOX_CONTAINERS`         | `sandbox.containers`         | Boolean toggle for rootless containers |
| `AH_SANDBOX_VM`                 | `sandbox.vm`                 | Boolean toggle for nested VMs          |
| `AH_SANDBOX_ALLOW_KVM`          | `sandbox.allow-kvm`          | Boolean toggle for `/dev/kvm`          |
| `AH_SANDBOX_DOCKER_API`         | `sandbox.docker-api`         | Docker API (proposed, §23.1)           |
| `AH_SANDBOX_TMPFS_SIZE`         | `sandbox.tmpfs-size`         | tmpfs ceiling (e.g. `1G`)              |
| `AH_SANDBOX_LIMITS_PIDS_MAX`    | `sandbox.limits.pids-max`    | Maximum PID count                      |
| `AH_SANDBOX_LIMITS_MEMORY_MAX`  | `sandbox.limits.memory-max`  | Maximum memory limit                   |
| `AH_SANDBOX_LIMITS_MEMORY_HIGH` | `sandbox.limits.memory-high` | Memory reclaim threshold               |
| `AH_SANDBOX_LIMITS_CPU_MAX`     | `sandbox.limits.cpu-max`     | CPU bandwidth quota string             |

---

## Exit Codes

| Exit Code | Meaning                                                                                |
| :-------- | :------------------------------------------------------------------------------------- |
| `0`       | Target command completed successfully with exit code 0.                                |
| `1`       | Command execution failed, or general sandbox error.                                    |
| `2`       | Invalid command-line arguments or incompatible flags.                                  |
| `126`     | Target command found but cannot execute (permission denied in sandbox).                |
| `127`     | Target command not found inside the sandboxed filesystem view.                         |
| `137`     | Child process terminated by `SIGKILL` (typically cgroup OOM containment).              |
| `N`       | When `<COMMAND>` exits with non-zero status `N`, `ah sandbox` propagates `N` verbatim. |

A `<COMMAND>` killed by signal `N` makes `ah sandbox` exit with `128 + N`, as a
shell reports it; `ah sandbox` is not itself killed. It finishes its own
clean-up (on macOS: the private temporary directory, the notification drain
endpoints and a launch-owned workspace) before it exits, whatever the status.

Implementation status: the macOS launcher propagates the command's status as
above (both of its approaches). The Linux launcher still exits `1` for any
failed command and reports the command's own status on stderr and through
`--command-status-file`
([Direct-Sandbox-Launch.md § Exit codes](../REST-Service/Direct-Sandbox-Launch.md#exit-codes)).

---

## Examples

Run a test suite with default dynamic read supervision and disabled network:

```shell
ah sandbox -- cargo test
```

Run an automated build with static read-only filesystem, network access enabled, and strict memory limits:

```shell
ah sandbox --mode static --allow-network yes --memory-max 2G -- npm test
```

Attach to a designated AgentHarborFS branch with custom writable carve-outs:

```shell
ah sandbox --branch br_01hz89k2 --mount-rw ./build_cache -- make release
```

Run the same command as a daemon sandbox job (auto-starts the daemon):

```shell
ah sandbox --via-daemon --allow-network yes -- curl https://example.com
```

Run the tests from a prepared starting point (a branch of it, dropped afterwards):

```shell
ah sandbox --from-snapshot sp-abc123 -- make test
```

Fire-and-forget job with a lifetime and labels; prints the job JSON:

```shell
ah sandbox --detach --ttl 3600 --job-name build-42 --label pool=ci -- make test
```

---

## Planned Changes: Sandbox Profile Selection and Shared Flags

☐ Planned (SBP-M3). Every command that launches work (`ah sandbox`,
`ah agent start`, the direct launchers `ah claude`/`ah codex`/…, `ah task`,
`ah remote`) accepts **one** selection flag set and **one** override flag group,
with the same values and defaults, and reduces them to a `SandboxSpec` through
the same resolver
([Sandbox-Spec § Reduction at the edge](../Sandboxing/Sandbox-Spec.md#reduction-at-the-edge)).
Profiles and their resolution are specified in the
[Sandbox Profile Catalog](../Sandboxing/Sandbox-Profile-Catalog.md).

```
SELECTION (every launching command):
  --sandbox-profile <NAME>    Select a sandbox profile by name
  --sandbox[=<NAME>]          Same as --sandbox-profile; a bare --sandbox selects
                              the default profile (launching commands only)
  --no-sandbox                Same as --sandbox-profile disabled

DEPRECATED ALIASES (accepted with a warning naming the replacement):
  --sandbox-type <KIND>       → --sandbox-profile <KIND> (the built-in of that name)
  ah sandbox --type <KIND>    → --sandbox-profile <KIND>
  ah task --sandbox none      → --no-sandbox

OVERRIDES (every launching command; applied over the profile under its
`overrides` policy):
  --mode, --allow-network, --allow-containers, --allow-vms, --allow-kvm,
  --seccomp, --debug, --no-escape, --mmap-exec-policy, --mmap-exec-allow,
  --mount-rw, --overlay, --blacklist, --tmpfs-size,
  --pids-max, --memory-max, --memory-high, --cpu-max
```

- Environment: `AH_SANDBOX_PROFILE` ↔ `sandbox.profile`. The `AH_SANDBOX_*`
  variables above keep their keys.
- Selecting more than one of `--sandbox-profile`, `--sandbox=<NAME>`,
  `--no-sandbox` and a deprecated alias, with different values, is exit code `2`.
- A resolution error (unknown profile, widening override of a `tighten-only`
  profile, invalid value) is exit code `2`. The message names the key, the flag
  or layer, and the profile.
- A spec the selected backend cannot enforce is refused before launch, with exit
  code `2` and the unenforceable field named
  ([Sandbox-Spec § Backend admission](../Sandboxing/Sandbox-Spec.md#backend-admission)).
- With no selection, every command uses the built-in `local` profile. Running
  unsandboxed always takes an explicit `--no-sandbox` (or `disabled`); this
  changes the defaults of `ah agent start` and `ah task`, which run unsandboxed
  today.
- `--print-sandbox-spec` prints the resolved `SandboxSpec` as JSON on stdout and
  exits `0` without launching anything, or exits `2` with the resolution error.
  It is accepted by every launching command and is what the cross-command parity
  test drives.
- `--resolved-sandbox-spec <PATH>` is hidden and internal: a parent process
  passes an already-resolved spec, and it conflicts with every flag above
  ([Sandbox-Spec § Crossing process boundaries](../Sandboxing/Sandbox-Spec.md#crossing-process-boundaries)).

---

## Planned Changes: `ah sandbox` on Every Sandbox Kind

☐ Planned (SBP-M11). `ah sandbox` accepts any sandbox profile, whatever its
kind, with the same flags, environment variables and exit codes:

| Kind           | How the command runs                                                                                                                                            |
| -------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `local`        | The platform's native sandbox, in process (today's path).                                                                                                       |
| `devcontainer` | A container from the profile's `image`, provisioned by the devcontainer launcher; the command runs through `DispatchProcess`.                                   |
| `vm`           | A guest provisioned through `VmOrchestrator` and the `vm-sessions/launch` pipeline (stage, boot, await enrollment); the command runs through `DispatchProcess`. |
| `disabled`     | On the host, with no isolation. Policy-gated.                                                                                                                   |

For `devcontainer` and `vm`:

- **Workspace.** The provisioned starting point (or the attached AgentHarborFS
  branch) is the command's working tree inside the guest. The current directory
  maps to the same path relative to the workspace root.
- **I/O.** Stdin is forwarded; stdout and stderr stream live. The command's
  exit status is propagated as in [Exit Codes](#exit-codes). A provisioning
  failure exits `1`, naming the failed stage.
- **Execution.** The command runs through `DispatchProcess`
  ([Executor-Enrollment § DispatchProcess](../Executor-Enrollment.md#dispatchprocess)),
  which streams output and supports cancellation. It does not use
  `ExecuteAgent`, which is agent-specific and returns buffered output.
- **Lifetime.** The guest is torn down when the command exits, unless it runs as
  a daemon job (`--via-daemon`, `--detach`, `--ttl`). Ctrl-C cancels the command
  and tears the guest down.
- **Admission.** Settings the backend cannot enforce are refused before
  provisioning
  ([Sandbox-Spec § Backend admission](../Sandboxing/Sandbox-Spec.md#backend-admission)).
- **Jobs.** The daemon runs jobs through the same launcher, so every kind is
  available as a sandbox job.

New option:

```
  --starting-point <MODE|ID>  Provision the workspace from a starting point:
                              auto | clean | dirty | <id>, with the semantics
                              of `ah agent start --starting-point`
                              (Session-Starting-Points.md). Conflicts with
                              --branch.
```

---

[← Back to CLI Overview](README.md)
