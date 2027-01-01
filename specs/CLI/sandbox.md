<!-- cspell:words nsdelegate -->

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
    (copy-on-write workspace, hidden credential paths), a network that
    can be switched off, resource limits, and no escape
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

Runs `<COMMAND>` inside a sandboxed environment with filesystem isolation, resource limits, and network restrictions. The command first reduces its [selection and override flags](#sandbox-profile-selection-and-shared-flags), the `AH_SANDBOX_*` [environment variables](#environment-variables) and the layered configuration to one [`SandboxSpec`](../Sandboxing/Sandbox-Spec.md), with this precedence:

```text
CLI flags > AH_SANDBOX_* environment variables > CLI config file > Repo-local config > Repo config > User config > System config
```

---

## Options

### Sandbox Profile Selection and Shared Flags

Every command that launches work (`ah sandbox`, `ah agent start`, the direct
launchers `ah claude`/`ah codex`/…, `ah task create`, and the remote-session
commands `ah ssh`/`ah winrm`) accepts **one** selection flag set and **one**
override flag group, with the same values and defaults, and reduces them to a
`SandboxSpec` through the same resolver
([Sandbox-Spec § Reduction at the edge](../Sandboxing/Sandbox-Spec.md#reduction-at-the-edge)).
Profiles and their resolution are specified in the
[Sandbox Profile Catalog](../Sandboxing/Sandbox-Profile-Catalog.md).

```text
SELECTION (every launching command):
  --sandbox-profile <NAME>    Select a sandbox profile by name
  --sandbox[=<NAME>]          Same as --sandbox-profile; a bare --sandbox asks for
                              a sandbox and selects the default profile
  --no-sandbox                Same as --sandbox-profile disabled
  --print-sandbox-spec        Print the resolved spec as JSON and exit

DEPRECATED ALIASES (accepted with a warning naming the replacement):
  --sandbox-type <KIND>       → --sandbox-profile <KIND> (the built-in of that name)
  ah sandbox --type <KIND>    → --sandbox-profile <KIND>
  --sandbox none              → --no-sandbox

OVERRIDES (every launching command; applied over the profile under its
`overrides` policy):
  --mode <dynamic|static>     sandbox.mode (`--sandbox-mode` is accepted as an alias)
  --allow-network <BOOL>      sandbox.allow-network (≡ network = host | none)
  --allow-containers <BOOL>   sandbox.containers
  --allow-vms <BOOL>          sandbox.vm
  --allow-kvm <BOOL>          sandbox.allow-kvm
  --debug <BOOL>              sandbox.debug
  --no-escape                 sandbox.allow-escape = false
  --mmap-exec-policy <P>      sandbox.mmap-exec-policy
  --mmap-exec-allow <PATH>    sandbox.mmap-exec-allowlist (repeatable)
  --mount-rw <PATH>           sandbox.rw-paths (repeatable)
  --overlay <PATH>            sandbox.overlay-paths (repeatable)
  --blacklist <PATH>          sandbox.blacklist-paths (repeatable)
  --tmpfs-size <SIZE>         sandbox.tmpfs-size
  --pids-max <N>              sandbox.limits.pids-max
  --memory-max <SIZE>         sandbox.limits.memory-max
  --memory-high <SIZE>        sandbox.limits.memory-high
  --cpu-max "<QUOTA> <PERIOD>" sandbox.limits.cpu-max
```

- `<BOOL>` takes `yes`/`no`, `true`/`false`, `1`/`0` or `y`/`n`. An override
  flag replaces the field (a repeatable path flag replaces the list); a field
  no flag sets keeps the profile's or the configuration's value.
- `--sandbox` takes its value with `=` (`--sandbox=public-intake`), so a bare
  `--sandbox` before a prompt or a positional argument never consumes it.
  `ah task` and `ah ssh`/`ah winrm`, whose `--sandbox` always took a value, also
  accept it as a separate word (`--sandbox local`).
- The deprecated aliases warn once per invocation, on stderr, naming the
  replacement; the children a launch re-executes (its recorder's agent, a
  detached run) do not repeat the warning.
- Environment: `AH_SANDBOX_PROFILE` selects a profile below the flags and above
  the configuration's `sandbox.profile`; the documented `AH_SANDBOX_*` override
  variables ([Environment Variables](#environment-variables)) apply below the
  flags. An empty variable is unset.
- Selecting more than one of `--sandbox-profile`, `--sandbox=<NAME>`,
  `--no-sandbox` and a deprecated alias, with different values, is exit code `2`
  (`sandbox_keys_conflict`); so is a bare `--sandbox` with `--no-sandbox`. On a
  direct launcher a native sandbox-bypass flag (`--dangerously-skip-permissions`,
  …) implies `--no-sandbox`, so an explicit selection of another profile beside
  it is refused the same way.
- A resolution error (unknown profile, widening override of a `tighten-only`
  profile, invalid value) is exit code `2`. The message starts with the error's
  id (`sandbox_profile_unknown`, `sandbox_override_widens_profile`, …) and names
  the key, the flag, variable or layer, and the profile; an unknown profile lists
  the names that resolve in this scope, and a policy-floor refusal (a
  third-party grant's `third_party_*` ids) points at `ah config --explain-security`.
- A spec the selected backend cannot enforce is refused before launch, with exit
  code `2` (`sandbox_field_not_enforced`) and the unenforceable field named
  ([Sandbox-Spec § Backend admission](../Sandboxing/Sandbox-Spec.md#backend-admission)).
  On a Linux host the `local` backend enforces the path classes, a
  restricted `host-view`, `mode`, an egress allowlist, brokered egress and the
  `pids`/`memory`/`cpu` limits, and both `ah sandbox` and `ah agent start`
  enforce `tmpfs-size` (default: half the resolved `memory-max`) and both
  values of `allow-containers`. It refuses, with
  `sandbox_field_not_enforced`, each value it does not enforce, naming the
  field and the value: `allow-vms no`, `debug no`, a `mmap-exec` policy
  other than `allow` and a `mmap-exec` allowlist on both `ah sandbox` and
  `ah agent start`. The defaults are always admitted, and so is
  `allow-kvm yes`. Both values of `allow-escape` are admitted, though no
  launcher reads it. It refuses an `io-max` throttle and a `confinement`
  profile (which runs only through the grant router). The refusal applies
  however the value was set: a flag, an `AH_SANDBOX_*` variable, a
  configuration key or a profile.
  `devcontainer` and `vm` admit only their kind's defaults in the path
  classes, `host-view`, `mode`, `tmpfs-size`, `network` (allowlist,
  brokered), nesting (`allow-containers`, `allow-vms`, `allow-kvm`), `debug`,
  the `mmap-exec` policy and allowlist, `allow-escape`, `limits` and
  `io-max`. On macOS and Windows the launch paths enforce
  `network = none | host`, `host-view = full`, the path classes, `mode`,
  nesting, `tmpfs-size` and the `pids`/`memory`/`cpu` limits, and refuse an
  egress allowlist, brokered egress, another `host-view`, a `confinement`
  profile or an `io-max` throttle. `ah sandbox` runs only the `local` kind and
  `ah task create` only `local` and `disabled`; another kind is refused the
  same way, naming `backend`.
- A `brokered` spec always runs the egress broker
  ([Egress-Broker § Who arms the broker](../Sandboxing/Egress-Broker.md#who-arms-the-broker)).
  Under a session (`ah agent start`, or `ah sandbox` launching a task's
  workflow operation for its session) the domain requests go to that
  session's approval queue, with or without `--allow-dynamic-domains`. A
  standalone `ah sandbox` asks for each request in its own terminal. A
  launch that has neither a session nor a terminal (no TTY, as in CI) is
  refused before launch with exit code `2` (`sandbox_field_not_enforced`),
  naming `network`.
- With no selection (no selection flag, no `AH_SANDBOX_PROFILE`, no configured
  `sandbox.profile`), every command uses the built-in `local` profile, except
  `ah ssh` / `ah winrm`, which use `disabled` (below). Running unsandboxed
  otherwise always takes an explicit `--no-sandbox` (or `disabled`), on
  `ah agent start` and `ah task create` too. A launch with a server target
  (`--server`, `--api-base-url`) runs under the executor's own isolation: only
  an explicit selection or override is a request about it, and is refused while
  it cannot be forwarded.
- A launch the execution core (`ah-core`, `TaskLaunchParams`) builds for
  another surface, and a REST task, carries that surface's request: a resolved
  spec (`ah task create` always passes one), a profile name (the TUI always
  passes one, `disabled` included; a REST task's `sandbox.profile`), or
  nothing. With nothing the agent's command selects no profile, so the agent
  command (`ah agent start`, a direct launcher, `ah acp client`) resolves its
  own default through the resolver, `local`, as the commands do. A surface
  whose launch needs the host passes `disabled` explicitly, and the agent's
  command then says `--no-sandbox`: the REST server's Manager ACP host launch,
  a task launch envelope whose sandbox is off (`ah review --no-sandbox`), and a
  REST task with `sandbox.profile = "disabled"`
  ([REST-Service/API.md](../REST-Service/API.md), `sandbox`), which is how
  `ah implement --no-sandbox` reaches its sessions.
  _Approved 2026-12-01 by ZK (which profile a REST or ah-core launch that names no sandbox selects by default: stay unsandboxed until SBP-M8/SBP-M9, or resolve local like the commands?)._
- A supervised direct launch (`ah <agent> --supervised`, or
  `supervision.launch`) resolves its spec like any direct launch, the
  configuration's `sandbox.profile` and `AH_SANDBOX_PROFILE` included, and
  hands the daemon a REST task, which can express only `local` (no settings)
  and `disabled`. It carries a resolved `disabled` as
  `sandbox.profile = "disabled"` and the unchanged built-in `local` as a
  sandbox with no settings, and refuses any other spec before anything
  starts, naming the profile and its source, rather than
  letting the daemon's task run the agent under another sandbox
  ([Agent-Session-Supervision.md § 3.2](../Agent-Session-Supervision.md),
  "The CLI").
- `--print-sandbox-spec` prints the resolved `SandboxSpec` as its RFC 8785
  canonical JSON form on one line of stdout (so the SHA-256 of the line is the
  spec's digest) and exits `0` without launching or creating anything, or exits
  `2` with the resolution error. It answers before backend admission, so it
  prints a spec the command would then refuse to launch. It is accepted by every
  launching command and is what the cross-command parity test drives.
- `--resolved-sandbox-spec <PATH>` is hidden and internal: a parent process
  passes an already-resolved spec, the child reads and re-validates it and does
  not resolve again, and it conflicts with every flag above. It is refused
  (exit `2`, `sandbox_spec_handover_refused`) where a pin on the sandbox, an
  administrator's sandbox configuration, a configuration source that can't
  be read or isn't valid, or a third-party grant is in force
  ([Sandbox-Spec § Crossing process boundaries](../Sandboxing/Sandbox-Spec.md#crossing-process-boundaries)).
- `--configured-paths` is hidden and internal: a program that fills
  `--mount-rw` and `--overlay` from a configuration or a task says so with it.
  `ah sandbox` then does not take them for paths its user named, which decides
  whether one agent's home may be opened
  ([Local-Sandboxing-on-Linux § 5.2](../Sandboxing/Local-Sandboxing-on-Linux.md)).
- Each command resolves against the configuration layers of the launch's
  repository: the global `--repo` (`ah sandbox`, `ah task create`, `ah ssh`) or
  `--cwd` (`ah agent start`, the direct launchers) when given, else the current
  directory, so a repository's `.agents/config.toml` profiles and `[sandbox]`
  keys apply wherever the command runs in it. `ah sandbox` and `ah task create`
  also read the global `--config` file layer. For the same flags, environment
  and repository every command therefore produces the same spec digest.
- `--vm-orchestrator` and `--vm-guest-os` (`ah agent start`, the launchers)
  stay launcher flags: they name adapters (`gosti`, `aws-ec2`, `kube-pod`, …)
  that the spec's `VmOrchestrator` does not have. Left at `auto`, they take the
  `vm` profile's `vm-orchestrator` / `vm-guest-os`.
- `ah ssh` / `ah winrm`: the flags select the spec the session's agent runs
  under, exactly as for `ah task create`, which they launch through, with one
  exception to the default: with no selection the session's agent runs under
  `disabled`, not `local`, as a remote session is in place with no sandbox by
  default ([SSH-Remote-Sessions.md §1.3](../SSH-Remote-Sessions.md#13-v1-scope-decided)).
  An explicit selection (`--sandbox[=<NAME>]`, `--sandbox-profile <NAME>`)
  keeps its meaning: it gives the session's agent its spec (a bare `--sandbox`
  selects `local`), and it also selects the remote daemon's sandboxed backend
  (the AgentHarborFS overlay plus the named profile,
  [task.md § ah ssh](task.md#ah-ssh--ah-winrm-ssh-remote-sessions)); with no
  selection the remote backend stays in place. A configured `sandbox.profile`
  or `AH_SANDBOX_PROFILE` still selects the agent's profile, as for every
  command, but only an explicit flag selects the remote backend. The agent
  runs on the launching host, so the spec's host-relative resources are
  resolved against it, not the remote one.
  _Approved 2026-12-01 by ZK (which profile an ah ssh / ah winrm session selects by default: disabled, as SSH-Remote-Sessions §1.3 says, or local like the other commands?)._

### Execution Mode & Security

The following flags are the [override group](#sandbox-profile-selection-and-shared-flags)
as `ah sandbox` documents them.

- `--mode <dynamic|static>`:
  Selects the sandbox access mode:
  - `dynamic` (default): Meant for the interactive read allow-list, where unapproved filesystem accesses block until approved via the supervisor prompt. That supervisor is not implemented on Linux and Windows, so nothing asks today. On Linux, a write reaches the host only in the workspace, a `--mount-rw` path, the agent's own directories and the shared build caches (the dev shell's build target and Cargo's registries). Any other write in your home, and any write in `/var/tmp`, succeeds inside the session and is gone when it ends: `git config --global`, `cargo install`, `pip install --user`, shell history, and changes to other repositories or dotfiles in the home; the launch then prints how many files it discarded. A write anywhere else fails with "read-only file system", and so does a write in the home on a host where the throwaway layer cannot be set up, which the launch reports. In a `git worktree add` worktree whose repository lies in the home, commits work, and come back to the repository when the session ends: the worktree's branch moves only on a fast-forward that nothing changed meanwhile (its index is then rebuilt from the new commit), any other tip, and the tip of another branch the session ends on, is kept under `refs/ah/kept/`, and the end line prints the command that takes it; commits on a branch the session left before it ended, and the rest of the repository's metadata, do not come back. Where that cannot be done (the repository outside the homes, no layer), a commit there fails with "read-only file system" too (pass `--mount-rw` on that repository's `.git` to keep commits). So does a write in the top directories of a home that has a mount below it, which the launch names ([Local-Sandboxing-on-Linux § 5.4.3](../Sandboxing/Local-Sandboxing-on-Linux.md#543-dynamicmode-write-policy-the-home-layer-statusapproved)).
  - `static`: Non-interactive read-only access to host tools and dependencies, blocking access to sensitive credential locations via blacklist. On Linux, writes outside the workspace and the configured writable paths fail.
- `--allow-network <BOOL>`:
  Allow network egress. Defaults to the profile's `network`: on for the built-in `local` ([the operator's decision of 2026-12-04](../Sandbox-Profiles.md#the-default-sandbox-has-the-internet-on); ☐ the code still defaults to `no`), off for `default-tight`. On Linux, unprivileged NAT egress is provided via `slirp4netns` or network namespaces.
- `--allow-containers <BOOL>`:
  Enable rootless container runtime device access inside the sandbox (`/dev/fuse`, container storage directories). Host Docker sockets are never exposed. Defaults to the profile's `containers` (`true` for the built-in `local`). On Linux `local`, under both `ah sandbox` and `ah agent start` (with the launchers built on it), `yes` exposes the host's `/dev/fuse` and lets the workload create user namespaces, as a rootless runtime needs, and `no` hides `/dev/fuse` and denies the workload, and everything it starts, the creation of any namespace: `unshare -U` fails, and `unshare(2)` or `clone(2)` with a `CLONE_NEW*` flag fails with `EPERM` ([Local-Sandboxing-on-Linux § 9](../Sandboxing/Local-Sandboxing-on-Linux.md#9-nested-virtualization-optional-capability)). Nothing else the workload may do changes with it: `ptrace`, for one, follows `--debug`.
- `--allow-vms <BOOL>`:
  Permit nested virtual machine workloads inside the sandbox using user-mode networking. Defaults to the profile's `vm` (`true` for the built-in `local`). On Linux `local`, `no` is refused with exit code `2` (`sandbox_field_not_enforced`): no launcher reads it.
- `--docker-api <BOOL>` `[status:approved]`:
  Start a Docker-compatible API for the sandbox (Linux, default `no`): a per-launch `podman system service` at `/run/docker.sock`. The workload gets `DOCKER_HOST`, `CONTAINER_HOST` and `DOCKER_CONFIG` pointing at it ([Local-Sandboxing-on-Linux § 23.1](../Sandboxing/Local-Sandboxing-on-Linux.md#231-a-docker-compatible-api-in-a-static-mode-sandbox-statusproposed)). It requires `--allow-containers yes`, and with `--allow-containers no` it fails with exit code `2`. On a host without podman, `newuidmap`/`newgidmap`, or a subordinate id range for the caller, the launch fails with exit code `1`, naming what is missing. Its container state lives in a fresh directory under `$XDG_STATE_HOME/agent-harbor/sandbox-containers/`, which is removed when the sandbox exits. With `--via-daemon` it is forwarded as the job's `sandbox.dockerApi`, and the state lives in the job's directory instead. The hidden `--container-state-dir <DIR>` flag, through which the daemon names that directory, is written only by the daemon and refused with `--via-daemon`, like the `--notification-drain-*` flags.
- `--allow-kvm <BOOL>`:
  Expose `/dev/kvm` hardware acceleration device nodes when permitted (Linux). `[status:approved]`, offered once the host-`/dev` exposure is fixed ([issue](../../issues/2026-12-01-ah-sandbox-keeps-the-hosts-dev-so-kvm-tun-vsock-gpu-and-the-callers-terminals-are-reachable.org)). Off unless the profile, the configuration or this flag turns it on (`sandbox.allow-kvm` defaults to `false`); it implies `--allow-vms yes`. With `no`, `/dev/kvm` is hidden, and opening it in the sandbox fails. Today `no` hides nothing ([Local-Sandboxing-on-Linux § 23.2](../Sandboxing/Local-Sandboxing-on-Linux.md#232-devkvm-in-a-static-mode-sandbox-statusproposed)). Neither value exposes `vhost` or `vsock` devices. For `--via-daemon` jobs, an omitted value means `no`.
- `--allow-nested-sandbox <BOOL>` `[status:proposed]`:
  Let the workload start its own `ah sandbox` (Linux, default `no`; an `ah sandbox` flag, not one of the shared override flags, since no other launching command offers nesting). The sandbox delegates a cgroup subtree below its own limits, in a cgroup namespace of its own, with a writable `cgroup2` at `/sys/fs/cgroup`; an `ah` inside detects it and uses it instead of the user manager, and its limits stay within this sandbox's ([Local-Sandboxing-on-Linux § 31](../Sandboxing/Local-Sandboxing-on-Linux.md#31-nested-sandboxes-statusproposed)). Only the outer sandbox's creator can allow it; there is no configuration key or environment variable. Without it, an `ah sandbox` inside fails, naming this flag. On a host whose cgroup v2 hierarchy is not mounted with `nsdelegate`, with `--allow-containers no` (a nested sandbox starts by creating the user namespace it denies), and on macOS and Windows, `yes` is refused; the refusal under `--allow-containers no` exits `2` (`sandbox_keys_conflict`) before anything starts. With `--via-daemon` it is forwarded as the job's `sandbox.allowNestedSandbox`.
- `--seccomp <BOOL>`:
  Accepted for compatibility and has no effect: seccomp-based file access
  gating is the dynamic mode (`--mode dynamic`), which enables it
  ([Sandbox-Spec § The type](../Sandboxing/Sandbox-Spec.md#the-type)). It is
  not an override flag of the shared group. `ah agent start --seccomp` /
  `--seccomp-debug` remain that launcher's own flags until SBP-M4 lowers the
  access mode uniformly.
- `--debug <BOOL>`:
  Allow in-sandbox debugging operations (e.g., `ptrace`, `/proc/<pid>/mem`). Confined strictly to child processes inside the sandbox session. Defaults to the profile's `debug` (`true` for the built-in `local`). On Linux `local`, `no` is refused with exit code `2` (`sandbox_field_not_enforced`): no seccomp filter denies `ptrace` there.
- `--no-escape`:
  Disable the supervisor-mediated escape hatch. Guarantees no interactive privilege escalation can be requested (recommended for CI pipelines and automated test runs). On Linux `local` both values are admitted; no launcher there reads it.

### Memory & Executable Protection

- `--mmap-exec-policy <deny-all|deny-with-allowlist|allow-all>`:
  Policy governing executable memory mappings (`file-map-executable`). On Linux `local` a policy other than `allow` is refused with exit code `2` (`sandbox_field_not_enforced`): no launcher there reads it.
- `--mmap-exec-allow <PATH>`:
  Allowlist paths permitted for executable mmaps when policy is set to `deny-with-allowlist`. May be repeated. On Linux `local` it is refused the same way.

### Filesystem Isolation & Snapshots

- `--mount-rw <PATH>`:
  Bind-mount an additional host directory as writable inside the sandbox. May be specified multiple times. This is how a session keeps a directory of your home on purpose: name it before the launch (for example `--mount-rw ~/notes`), and its writes reach the host.
- `--overlay <PATH>`:
  Mount a path with copy-on-write overlay protection, preserving the host path while recording writes to a per-session temporary scratch directory. May be specified multiple times. ☐ Proposed (pending the operator's review): applied as `--blacklist` is, below.
- `--blacklist <PATH>`:
  Explicitly block/hide paths inside the sandbox view. Added to the platform-default blacklists (`~/.ssh`, `~/.aws`, `~/.gnupg`, Keychains, etc.).

  ☐ Proposed (pending the operator's review): a launch whose sandbox does not apply a hidden or an overlaid place is refused before anything is made, with exit code `2` (`sandbox_keys_conflict`). The refusal names the setting (`sandbox.blacklist-paths` or `sandbox.overlay-paths`), its entries and the mode that applies them. Linux applies both lists in the static mode (`--mode static`, for an agent `--sandbox-mode static`) and neither in the dynamic mode. `ah sandbox` on Windows applies both in either mode with an AgentHarborFS provider (`--fs-snapshots agentharborfs`). The macOS sandbox, `ah agent start` on Windows and a guest apply neither. The rule holds for `ah sandbox`, `ah agent start`, the direct launchers and `ah task` on this machine, whichever source names the place: a flag, a profile or any configuration layer, an administrator's included. An empty list is no refusal, and a launch without a sandbox (`--no-sandbox`) is not refused. `ah task` with a server or `--schedule` refuses the two flags, since its request does not carry them, and so does the ACP route `session/new` for the two lists under `_meta.sandbox`.

- `--tmpfs-size <SIZE>`:
  Size ceiling for isolated `/tmp` tmpfs mount (e.g., `256m`, `1G`, `2G`; `0` mounts no private `/tmp`). Defaults to half the resolved `memory-max`. `ah sandbox` and `ah agent start` (with the launchers built on it) both apply it.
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
with the escape hatch disabled. The forwarded environment is the job command's
only. The launcher runs with the daemon's environment, so its configuration
and the data its sandbox hides are the daemon's, as for any sandbox job
([Direct-Sandbox-Launch § The launcher's environment](../REST-Service/Direct-Sandbox-Launch.md#the-launchers-environment)).
The job's `workingDirectory` is this process's current directory. The daemon
refuses it (`400`, nothing runs) unless it lies below the daemon's workspace
roots and passes the other checks of
[Direct-Sandbox-Launch.md](../REST-Service/Direct-Sandbox-Launch.md)
(`workingDirectory`), so run it from such a directory.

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
`--agentharborfs-socket`, `--branch`, `--resolved-sandbox-spec`, and a selection
of any profile other than `local` (a sandbox job runs the local substrate).
`--print-sandbox-spec` answers before the daemon is contacted.

The lifecycle, TTL, cleanup and REST endpoints a job goes through are
specified in [Direct-Sandbox-Launch](../REST-Service/Direct-Sandbox-Launch.md);
daemon discovery and on-demand start in
[Auto-Daemonization](../Auto-Daemonization.md).

---

## Environment Variables

Every launching command reads these `AH_SANDBOX_*` variables into its sandbox
request, below its flags and above every configuration layer. They are not a
configuration layer: `ah config` does not show them (the configuration's
environment layer has flat keys and no `[sandbox]` table), and
`AH_SANDBOX_PROFILE` never reaches the merged document, where it would collide
with the legacy `[[sandbox-profile]]` list. Booleans take the flags' spellings.

| Variable                        | Config Key                   | Description                            |
| :------------------------------ | :--------------------------- | :------------------------------------- |
| `AH_SANDBOX_PROFILE`            | `sandbox.profile`            | Profile to select                      |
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

| Exit Code | Meaning                                                                                                                                                                                                 |
| :-------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `0`       | Target command completed successfully with exit code 0.                                                                                                                                                 |
| `1`       | Command execution failed, or general sandbox error.                                                                                                                                                     |
| `2`       | Invalid command-line arguments or incompatible flags; a refused sandbox selection, resolution or unenforceable spec field ([§ Sandbox Profile Selection](#sandbox-profile-selection-and-shared-flags)). |
| `126`     | Target command found but cannot execute (permission denied in sandbox).                                                                                                                                 |
| `127`     | Target command not found inside the sandboxed filesystem view.                                                                                                                                          |
| `137`     | Child process terminated by `SIGKILL` (typically cgroup OOM containment).                                                                                                                               |
| `N`       | When `<COMMAND>` exits with non-zero status `N`, `ah sandbox` propagates `N` verbatim.                                                                                                                  |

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

Run a test suite in the default dynamic mode and with the network disabled:

```shell
ah sandbox --allow-network no -- cargo test
```

Run an automated build with static read-only filesystem, network access enabled, and strict memory limits:

```shell
ah sandbox --mode static --allow-network yes --memory-max 2G -- npm test
```

Attach to a designated AgentHarborFS branch with custom writable carve-outs:

```shell
ah sandbox --branch br_01hz89k2 --mount-rw ./build_cache -- make release
```

Run under a named profile, and print the spec it resolves to:

```shell
ah sandbox --sandbox-profile default-tight -- make test
ah sandbox --sandbox-profile default-tight --pids-max 512 --print-sandbox-spec -- true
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
