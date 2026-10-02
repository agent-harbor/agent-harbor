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
- `--allow-kvm <BOOL>`:
  Expose `/dev/kvm` hardware acceleration device nodes when permitted (Linux).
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

- `--pids-max <N>`:
  Maximum number of processes permitted in the sandbox cgroup or Job Object (fork-bomb containment).
- `--memory-max <SIZE>`:
  Hard ceiling for memory usage (e.g., `512m`, `2G`, `4G`). Triggers kernel OOM kill if exceeded.
- `--memory-high <SIZE>`:
  Soft watermark for memory usage (e.g., `256m`, `1G`). Triggers proactive memory reclaim and throttling.
- `--cpu-max "<QUOTA> <PERIOD>"`:
  CPU quota and period in microseconds (e.g., `"80000 100000"` for 80% of one CPU core).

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

Fire-and-forget job with a lifetime and labels; prints the job JSON:

```shell
ah sandbox --detach --ttl 3600 --job-name build-42 --label pool=ci -- make test
```

---

[← Back to CLI Overview](README.md)
