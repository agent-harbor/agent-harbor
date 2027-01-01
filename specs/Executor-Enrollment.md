# AH Server Executor Enrollment

## 0) Terminology / Glossary

- **Client** — the user running the `ah task` command (and optionally opening an SSH session through the server).
- **Server** — the central service running `ah server` (address supplied to clients/executors via the `remote-server` option).
- **Executors** — machines running `ah server enrollment-agent` (the enrollment-daemon, configured via the unattended `ah login` to point at one or more `remote-server`s).

---

## 1) Goals & Requirements

We’re building a Nomad‑like system with a **single public server** that everything dials into. We need:

1. **Executor connectivity (egress‑only):** Each executor connects _outbound_ to the server, stays connected, and exposes internal capabilities (SSH, task execution).
2. **Client can SSH into workers via the server:** External users (the "client" running `ah task` or an ops shell) reach **executors' SSH** _through_ the server, ideally over **HTTPS :443** (HTTP CONNECT or WebSocket), so firewalls are simple.
3. **Server‑initiated commands (RPC):** The server can issue RPC‑like commands to executors.
4. **Sophisticated placement:** Server is scheduling‑aware (executor resources/labels/affinity); tasks are directed to specific executors.
5. **Strong auth & encryption:** Mutual authentication for executors↔server; authenticated, authorized clients; defense‑in‑depth.
6. **Rust‑first implementation**, with a browser terminal option.

Out of scope here: observability/metrics. (We’ll add later.)

---

## 2) High‑Level Architecture

### 2.1 Components

All three roles ship in the **single `ah` binary**; there is no
separate `aw-serve` / `aw-agent` executable. Roles are
distinguished by subcommand.

- **Server role** — `ah server start`
  - Listens on **HTTPS :443**.
  - Terminates user auth (OIDC/JWT and/or mTLS) and exposes two ingress paths:
    - **HTTP CONNECT tunnel**: native SSH clients can tunnel to a specific executor's SSH.
    - **WebTransport endpoint (with WebSocket fallback)**: browser terminal to an executor.

  - Maintains a **long‑lived secure transport** to each executor.
  - Runs the **scheduler/placement** and **RPC control plane**.

- **Enrollment-daemon role** — `ah server enrollment-agent`
  - **One** long-lived daemon process per executor host
    (regardless of how many AH servers the executor is enrolled
    with — see §2.2). On startup it reads its enrollment list from
    a mutable on-disk config; for each entry it spins up an
    independent internal connection. Add / remove / reconfigure
    of enrollments at runtime is data-driven (§2.3) — no daemon
    restart, no `nixos-rebuild switch`.
  - On the first time each enrollment is encountered with no SVID
    present, the daemon redeems the local bootstrap payload at
    the server's enrollment endpoint per §3.7; thereafter holds
    that enrollment's QUIC connection, rotates SVIDs, and mediates
    between local agent processes targeting that enrollment and
    its remote server (§3.9).
  - Hosts an internal **SSH server** (system `sshd`) so the
    server's HTTP-CONNECT tunnel can pipe SSH to the host.
  - Conventionally wrapped by a _single_ OS-level service unit
    installed by the OS package: `ah-enrollment-daemon.service`
    (Linux) / `com.agent-harbor.enrollment-daemon.plist` (macOS) /
    `AgentHarborEnrollmentDaemon` (Windows). The Nix package ships
    this unit pre-installed but **dormant** (not enabled); the
    operator activates it with `ah login service enable`, never
    needs `nixos-rebuild switch` to add or change enrollments
    after that.

- **Client role** — `ah ...` (most other subcommands)
  - For tasks: calls `ah server`'s [REST-Service/API.md](REST-Service/API.md) to submit work.
  - For SSH: either uses **HTTP CONNECT** via standard `ssh` `ProxyCommand`, or uses the **web UI** with a terminal emulator.

### 2.2 Multi-server enrollment per executor (multiplexed inside one daemon)

A single executor host MAY enroll with multiple AH servers
simultaneously — operator's primary cluster + staging cluster;
developer's local workstation daemon + their employer's central
server; cross-tenant hosts shared between projects.

**An enrollment is multiplexed inside the one enrollment-daemon
process that owns it**, and the row's **provenance** decides which
process that is (§2.4.4): host-scoped (`source = "operator"`)
enrollments belong to the per-host enrollment daemon an operator
installed; user-scoped (`source = "auto"`) enrollments belong to the
per-user daemon that owns the login session they were minted from.
Exactly one process ever dials for a given `executor_id`. A daemon
holds N parallel internal connections, one per enrollment it owns,
but exposes a unified surface to both sides:

- **One** systemd unit / launchd plist / Windows service per host
  (`ah-enrollment-daemon`) for the host's operator-installed
  enrollments. Adding a new enrollment does not add a new unit; the
  same daemon picks it up after a hot reload.
- **One** state directory (`$STATE/agent-harbor/enrollment-daemon/`)
  that holds the enrollment registry (`enrollments.toml`),
  per-enrollment subdirectories with X.509 identity material, and
  per-enrollment uploader replay-buffers. It is **shared** across
  owners: `enrollments.toml` is one file listing every enrollment on
  the host whatever its provenance, and both daemons serialize their
  read-modify-write cycles on the sibling `enrollments.lock`. An
  operator who relocates the directory declares it with the
  `enrollment.state-dir` configuration key rather than with a
  per-invocation `--state-dir` flag, so that every process on the host
  resolves the same file.
- **One** set of local IPC sockets exposed to local agent processes
  (`$RUNTIME/agent-harbor/task_manager.sock`,
  `$RUNTIME/agent-harbor/notification.sock`); records carry an
  `enrollment` selector that the daemon's router uses to pick the
  outbound connection.
- Per-enrollment internal state: one SVID, one IdentityProvider
  context, one outbound QUIC connection, one set of session-state
  rows. A compromised SVID for enrollment A still does not give
  the attacker any reach into enrollment B's connection or state —
  the daemon enforces strict per-enrollment isolation across its
  internal connection pool.
- One row in `ah login list` output per enrollment, keyed by the
  operator-chosen `<name>` (defaults to the server URL's
  hostname).

A local agent process (`ah agent start`, `codex` CLI, etc.) targets
a specific enrollment by either:

- Passing `--enrollment <name>` explicitly, or
- Setting the env var `AH_ENROLLMENT=<name>`, or
- Falling back to the host-wide **default enrollment** declared in
  `enrollments.toml` (set via `ah login set-default <name>`).

Why one process and not N: the operational story is simpler
(one unit to install, one process to monitor, one log to read),
the resource footprint is bounded (one QUIC stack, one TLS arena,
one tokio runtime), the multi-enrollment routing of records is
trivially correct (records carry the enrollment selector; the
daemon's router is a HashMap lookup), and — crucially for NixOS —
the _configuration_ of enrollments is detached from the _Nix
package_ of the daemon, so adding a server doesn't require
recompiling a system generation. Every one of those reasons holds
**per owner**, which is why the split above is by provenance and
never by enrollment count.

Why two owners and not one: the two provenances have different
lifetimes and different authority. An operator row is a host-scoped
assertion that survives every login and logout on the machine, so it
belongs to the daemon an operator installs as a system service. An
`auto` row exists only for as long as a particular user's platform
session does (§2.4.2), and it is minted with that user's credentials
— so it belongs to the per-user daemon that holds the session, comes
up with it, and is the process a user's `ah` command already starts
(Auto-Daemonization.md §_Automatic fleet enrollment_). Binding the
`auto` rows to the operator's daemon instead would make automatic
enrollment depend on an operator having installed a system service,
which is precisely the case §2.4 exists to eliminate: on a personal
workstation there is no enrollment daemon installed at all, and the
per-user daemon is the only long-lived process there is. The cost of
the split is one extra QUIC transport on a host that has both kinds
of row; the invariant that makes that sound is that the two row sets
are **disjoint** — an executor identity is dialled by exactly one
process, so the server never arbitrates between two claimants of one
identity, and `ah logout` can never disturb a row an operator
asserted.

The convergence target is a single per-host process that owns both
row sets, brought up automatically the first time a user runs any
`ah` command (REST-Service/API.md §_Single-topology architecture_).
Reaching it requires the auto-daemonization machinery to start the
enrollment daemon as reliably as it today starts the per-user
daemon; until it does, the provenance split above is normative.

### 2.3 Data-driven enrollment management — `ah login`

The operator forms of `ah login` (formerly `ah enroll`, folded into `ah login`
by Login-First-Onboarding M6; [CLI/login.md](CLI/login.md#unattended-enrollment-and-enrollment-management)
is the command reference) manage the enrollment-daemon's enrollment list and
the OS service that runs the daemon. All add / remove / reconfigure
operations update
`$STATE/agent-harbor/enrollment-daemon/enrollments.toml` and signal
the running daemon to hot-reload its connection pool. None of
them require the operator to write a systemd unit, edit a Nix
expression, or reboot.

```
# OS-service lifecycle (one-time, per host)
ah login service enable                   # systemctl enable + start the host's one ah-enrollment-daemon unit
ah login service disable                  # stop + disable
ah login service status                   # is the daemon running? for how long? since when?
ah login service restart                  # forced restart (rare; hot-reload covers most cases)

# Operator token minting (on a machine with a server catalog entry)
ah executors mint-token --server <name>    # wraps POST /api/v1/executors/bootstrap-token
                  [--executor-id <id>]     # defaults to the host's hostname
                  [--ttl <dur>]            # seconds, or Ns/Nm/Nh; 1-15m (default 10m)
                  [--project-id <id>]
                                           # prints the bootstrap token, fleet_url and the
                                           # server-namespaced executor id to feed into
                                           # the unattended `ah login` on the target host

# Enrollment management (any time, any frequency, data-driven)
ah login --server <url>                    # the unattended form: writes an operator enrollment
         [--fleet-url <url>]               # dedicated QUIC gateway (the mint's fleet_url)
         [--bootstrap-token <t>            # single-use capability; redeemed by the daemon
          | --bootstrap-token-file <path>]
         [--unless-enrolled]
         [--enrollment <name>]
         [--identity-provider spiffe|files|vault|exec]
         [--identity-spiffe-socket <path>]
         [--identity-cert <path> --identity-key <path>]
         [--default]
ah login list                        # all enrollments + per-enrollment status + last connect
ah login status [<name>]             # detail for one or all
ah login pause <name>                # tell the daemon to disconnect this one but keep the config
ah login resume <name>               # reconnect
ah login set-default <name>          # mark which enrollment local sessions use by default
ah logout --enrollment <name>        # remove from enrollments.toml + wipe identity materials
ah login reload                      # force daemon to re-read enrollments.toml right now
```

Behaviour notes:

- The unattended `ah login` writes a new entry into
  `$STATE/agent-harbor/enrollment-daemon/enrollments.toml` and
  pokes the daemon's local control socket
  (`$RUNTIME/agent-harbor/enrollment-daemon.ctl.sock`) with a
  `reload` message. The daemon diffs the current connection pool
  against the new config, spins up new connections, tears down
  removed ones, leaves unchanged ones alone. No restart, no
  dropped sessions for unaffected enrollments.
- The unattended `ah login` is **idempotent** keyed by `<name>`. Re-running
  it with different flags updates the entry and triggers a per-
  enrollment reconnect on the daemon side.
- **Operator token handoff.** `ah login --bootstrap-token <t>`
  stages a short-lived, single-use enrollment capability and
  `--fleet-url <url>` records the dedicated QUIC gateway to dial; the
  daemon redeems the token at `POST {remote-server}/api/v1/executors/enroll`
  and then connects with the returned SVID. The capability itself is produced
  by `ah executors mint-token --server <name>` (§3.7), which resolves a
  `[servers.<name>]` catalog entry and calls
  `POST /api/v1/executors/bootstrap-token`, printing the token, the `fleet_url` and the server-namespaced
  `executor_id`, together with a ready-to-paste `ah login` line that
  carries the server URL, `--fleet-url` and `--bootstrap-token`. This is the **operator** path for a shared fleet, gated on
  `executor.admin`/`ManageExecutors`; it is deliberately distinct from the
  daemon's automatic self-enrollment (§2.4), which mints its own token under
  `executor.self_enroll` and needs no operator enrollment at all.
  `--bootstrap-token` requires `--identity-provider spiffe`.
- **All `enrollments.toml` mutations are atomic and lock-guarded.**
  Every writer — the unattended `ah login`, `ah logout --enrollment`,
  `ah login set-default`, and the cloud-VM bootstrap seeding
  ([Cloud-VM-Bootstrap-Wire.md §9](Cloud-VM-Bootstrap-Wire.md#9-bootstrap-lifecycle-and-handoff-to-the-enrollment-agent-daemon)
  Phase 1) — takes an exclusive lock on the state directory, reads the
  current TOML, applies an **upsert keyed by the enrollment `<name>`**,
  and installs the result by **temp-write + atomic rename**, never an
  in-place append. This keeps a concurrent seed + `ah login` (common on a
  cloud VM's first boot, where the bootstrap script and an operator's
  unattended `ah login` can race) safe and prevents a torn half-written entry from
  being hot-reloaded. Because the key is the operator-chosen `<name>` —
  and an auto-derived `<name>` hashes the **full** `remote-server` URL,
  not just its hostname — two servers that share a hostname but differ by
  path (`https://ap.example.com/prod` vs `…/staging`) never collide.
- `ah logout --enrollment` removes the entry, signals reload, and **wipes the
  per-enrollment identity materials** under
  `$STATE/agent-harbor/enrollment-daemon/<name>/`. Without the
  identity wipe a leftover SVID could be picked up by a future
  enrollment with the same name and bind to the wrong cluster.
- The OS service unit is installed by the OS package
  (`pkgs.ah` on Nix; the platform-equivalent on Homebrew /
  apt / dnf / Chocolatey). The unit is shipped in the **disabled**
  state; `ah login service enable` is the activation point. This
  is what makes the system NixOS-friendly: adding the package to
  `environment.systemPackages` is a configuration change that
  benignly does nothing until the operator runs `ah login service
enable`, and afterwards all enrollment management happens
  through the operator forms of `ah login` against the running
  daemon's state directory — no further Nix generations.

#### 2.3.1 Access control (Unix groups)

The daemon's runtime sockets and on-disk state are group-owned:

| Path                                                              | Owner       | Group              | Mode                 |
| ----------------------------------------------------------------- | ----------- | ------------------ | -------------------- |
| `$RUNTIME/agent-harbor/enrollment-daemon.ctl.sock`                | `ah-enroll` | `ah-enroll-admin`  | `srw-rw----`         |
| `$RUNTIME/agent-harbor/task_manager.sock`                         | `ah-enroll` | `ah-enroll-client` | `srw-rw----`         |
| `$RUNTIME/agent-harbor/notification.sock`                         | `ah-enroll` | `ah-enroll-client` | `srw-rw----`         |
| `$STATE/agent-harbor/enrollment-daemon/enrollments.toml`          | `ah-enroll` | `ah-enroll-admin`  | `0640`               |
| `$STATE/agent-harbor/enrollment-daemon/<name>/identity.{crt,key}` | `ah-enroll` | `ah-enroll`        | `0600` (daemon-only) |

- **`ah-enroll-admin` group** — users in this group can run the
  operator forms of `ah login` (the unattended form, `pause`, `resume`,
  `set-default`, `reload`, `service`) and `ah logout --enrollment`. These commands write to
  `enrollments.toml` and signal the control socket.
- **`ah-enroll-client` group** — users (and per-session UID
  contexts) in this group can connect to the local IPC sockets
  and submit AHR records / read session-event streams. This is
  the group that `ah agent start` sessions, `codex` CLI, etc.,
  need to belong to in order to use the daemon as their
  mediator.
- **`ah-enroll` user** — the daemon's own service account; the
  only principal that can read identity material.

The Nix package creates both groups; on non-Nix systems the OS
package's postinstall scripts do likewise. The operator adds
themselves and/or service users to the appropriate group(s) with
the platform's normal user-management tools. No group membership
changes are required to _re-enroll_ — only the initial
post-install setup needs it.

**Per-session authentication over the shared sockets (no `session_id`
spoofing).** OS-group membership on `ah-enroll-client` is a coarse
_connect_ gate, not a per-session authorization: every process in the
group can open `task_manager.sock` / `notification.sock`, and the daemon
must **never** route or trust a message solely on the client-supplied
`session_id`/enrollment selector in the payload. On a host shared by
mutually-untrusted tenants (the M10 "relaxed sharing" deployment), a
process in the group could otherwise craft a `SessionEvent` naming
**another tenant's** `session_id` and the daemon would forward it under
its single SVID — injecting forged terminal output, intercepting `pull`
RPCs, or hijacking tool executions across the tenant boundary. Therefore
every event or RPC for a `session_id` **MUST present that session's
`stream_tokens`** — the per-channel bearer tokens minted by the server
and injected into the agent's environment at `LaunchSession` (see §6,
`stream_tokens`) — and the daemon rejects any message whose token does not
match the claimed `session_id`. Equivalently (and required whenever
untrusted tenants share the host), the daemon **binds an isolated
per-session UNIX socket** owned by the session's own OS UID with `0600`
permissions, so the kernel — not a payload field — proves which session a
connection belongs to. `SO_PEERCRED` UID checks back the token check as
defense in depth. A `session_id` alone is never an authorization.

#### 2.3.2 NixOS-specific notes

The Nix package ships:

1. The `ah` binary in `pkgs.ah`.
2. A systemd unit file pre-installed under the Nix store path the
   package owns, wired via `services.agent-harbor.enrollment-daemon`
   module attribute — but with `wantedBy = []` and an explicit
   "dormant by default" comment.
3. A NixOS module that creates the `ah-enroll`,
   `ah-enroll-admin`, `ah-enroll-client` groups and the
   `ah-enroll` user, all idempotent.

Activation is a runtime concern, not a system-generation concern:

```sh
# After `nixos-rebuild switch` brings in the package:
sudo ah login service enable
ah login --server https://ap.example.com --identity-provider spiffe --enrollment prod --default
ah login --server https://ap-staging.example.com --identity-provider spiffe --enrollment staging
ah login list
```

A headless host that nobody signs in to can instead enroll declaratively
(Self-Hosted-Fleet.md §3.2): each
`services.agent-harbor.enrollment-daemon.enrollments.<name>` entry names the
server, the fleet URL and a `bootstrapTokenFile` (a token from
`ah executors mint-token`, delivered as a systemd credential). Before the daemon
starts, the unit runs
`ah login --server … --bootstrap-token-file … --unless-enrolled`, so the first
start redeems the token and later starts leave the enrolled identity alone.

A second AH server added six months later involves zero NixOS
configuration churn:

```sh
ah login --server https://ap.new-cluster.example.com --identity-provider spiffe --enrollment new
# daemon hot-reloads; existing enrollments stay connected; new one comes up
```

The Cloud-VM-Bootstrap-Wire.md `ah-enrollment-daemon` unit
described under
[Cloud-VM-Bootstrap-Wire.md §9](Cloud-VM-Bootstrap-Wire.md#9-bootstrap-lifecycle-and-handoff-to-the-enrollment-agent-daemon)
is the same single-host daemon, started by `ah-bootstrap.service`
on first boot after the bootstrap script seeds an initial entry
into `enrollments.toml` from the cloud-init payload. Adding more
enrollments to a live cloud VM later uses the same unattended `ah login` path as any other host.

#### 2.3.3 The identity an agent session runs as

The daemon's own service account (`ah-enroll` on Unix, **LocalSystem**
on Windows once `ah login service enable` has registered the SCM
service) is deliberately **not** the identity an agent session runs as.
A LocalSystem child would have full machine privilege, and neither
account is right for the workspace repositories the agent edits.

The session identity is resolved from three sources in strict
precedence — configuration, then the requesting user for a local
request, then the workspace owner (a logged inference) for a remote one
— and applied by `ah server drop-privs-exec` on Unix and
`ah server run-as-user` on Windows. When it cannot be resolved, the
session **fails closed**; a workspace the resolved user cannot read also
fails closed, with a diagnostic naming the user and the path. The full
rules, the `agent-session-user` key and its scoping are in
[Configuration.md §Agent session identity](Configuration.md#agent-session-identity).

On Unix, the built-in `agent` account, which the executor images and the NixOS
module provision, is what configuration names when no layer sets
`agent-session-user`. A daemon running as root or `ah-enroll` on a host without
it goes on to the lower sources (the workspace owner, for the remote requests
an executor receives), and when they name nothing it may run as, the session
fails closed with `session_identity_refused` and a diagnostic naming the
daemon's account, the missing `agent` account and both remedies: it never runs
the agent, or the session's hosted workspace operations, as itself. The daemon
knows it is the service by how it runs, not by a name alone: uid 0 under any
name, the `ah-enroll` account, or the account its unit declares in
`AH_ENROLLMENT_SERVICE_USER` (the NixOS module sets it to its `user`, so a
`user =` override stays a service;
`session_identity::classify_unix_daemon_account`). A user's own daemon (§2.4),
any other account, is not a service account: it runs its sessions as its
user, who asked for them and owns what it serves, and refuses a configured
account, which it cannot switch to.

`agent-session-user` is settable from a repository's own
`.agents/config.toml`, so no value of it may make the daemon's account, or one
equivalent to it, the session identity: an agent running as the daemon (or as
an account that can read its secrets) can read the SVID private key by absolute
path from any workspace, whatever §6.9's root policy refuses. A session
account is therefore refused, whichever source named it, before an agent or a
hosted workspace operation runs, when it is the daemon's own account (by uid
on Unix, by SID on Windows), the superuser or a machine service account or
group (the deny-list), or an account that can read an enrollment's identity
key or bootstrap handoff or the enrollment registry, or connect to the control
socket (asked of the operating system: mode bits on Unix, an impersonated open
on Windows; `session_identity::refuse_daemon_equivalent_account`). The refusal
is `session_identity_refused`, terminal at the gateway.

**This isolation is not complete.** Privilege the account can gain is not
consulted, and the executor images grant the `agent` session account
passwordless `sudo` on purpose (development VMs and recipes need it): an agent
there can read the identity key as root, whatever this check finds. The owner
decided on 2026-10-21 to keep that grant and to move the executor's identity
out of root's reach instead, and on 2026-10-26 to do so only for hosted and
managed executors: there the identity lives on the host and each session in a
VM of its own, and a per-session VM's own identity is session-scoped
(§3.1.1, "Identity domains", which also gives the phased plan). On a
personal, BYO or operator host whose session account can become root, the
agents can still act with the executor's identity; the owner accepted that to
keep the local sandbox the zero-setup default (§3.1.1). Revocation applies to
such a host's live connection at once, so revoking the executor ends what a
stolen key can do
(internal issue record).

### 2.4 Automatic enrollment — the default path for a user's own machine

§2.3 describes how an **operator** enrolls a host they administer. That is the
right shape for a shared build machine, a cloud VM, or an air-gapped executor,
and it stays exactly as specified. It is the **wrong** shape for the single most
common case: a developer who installed Agent Harbor on their own laptop and
wants the machine they are already sitting at to show up in their own fleet.

For that case there is **no enrollment ceremony at all**.

> **The rule.** Whenever the per-user daemon
> ([Auto-Daemonization.md](Auto-Daemonization.md)) is running **and** the user
> holds a platform session for a server (`ah login`, see
> [Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md)),
> the daemon enrolls this host with that server **automatically**, for as long
> as the daemon runs. Nothing is typed, nothing is pasted, and no org
> administrator is in the loop.

**OSS single-user servers.** The "platform session" above does not require the
hosted platform. Against an OSS single-user server (SQLite, API-key
authentication) `ah login` obtains the same platform-shaped session by
exchanging a configured API key for an HS256 session at
`POST /api/v1/auth/api-key/session` (Self-Hosted-Fleet.md §3.1 and
[CLI/login.md](CLI/login.md)). The session's subject is the deployment's fixed
owner id, so the owner-scoping below applies to it unchanged, and **everything
in §2.4.2 is identical** — the daemon self-enrolls with the session's bearer
token, writes a `source = "auto"` row, redeems, and connects. The API key is
used only for that one exchange and is never written into the session store.

**Declared enrollment (headless hosts).** A host nobody signs in on can declare
the session instead: a `[servers.<name>]` catalog entry with `enroll = true`,
`auth_mode = "api_key"` and an `api_key_file`. The per-user daemon then performs
that same exchange itself whenever the session store holds no session for the
server (and renews, or re-exchanges, before a mint that needs a fresh token),
and the rest of §2.4.2 follows unchanged. A declared row is wanted whether or
not a session exists, so reconciliation never tears it down;
[Self-Hosted-Fleet.md §3.2.1](Self-Hosted-Fleet.md#321-headless-enrollment-through-the-per-user-daemon)
is normative for it.

#### 2.4.1 What "as long as the daemon is running" means

The auto-enrollment's lifetime is the **daemon's** lifetime, not the disk's.
When the daemon stops or is killed, or the machine sleeps or shuts down, the
executor stops heartbeating and the server walks it through the normal presence
state machine (§6.7.1) to `Lost` and then `Reaped`. Nothing is left behind
claiming the machine is available.

The daemon does **not** idle out while it holds an active auto-enrollment
([Auto-Daemonization.md](Auto-Daemonization.md) §_Activity and idle shutdown_;
approved by the product owner on 2026-11-04, "Enrolled stays up"). Keeping the
machine reachable is what the enrollment is for, so the enrollment is itself
the activity that keeps the daemon up. The daemon's idle timeout
(`daemon.idle-timeout-secs`) therefore never ends an enrollment: the enrollment
ends first (`ah logout`, "start tasks from anywhere" turned off), and only then
can the daemon idle out. When the daemon comes back — because the
user ran another `ah` command, opened the GUI, or the machine booted with
the "start automatically" mode enabled — it re-enrolls and the executor
reappears.

This is a deliberate inversion of the §2.3 model's durability. An operator-
enrolled executor is durable **because the operator asserted the host is part of
the fleet**; a laptop is part of the fleet exactly while it is awake and the
user's daemon is up, and pretending otherwise produces a fleet view full of
machines that cannot accept work.

Persistence is therefore **not** a property of the enrollment record. It falls
out of two **resident modes** the user switches on this computer
([Auto-Daemonization.md](Auto-Daemonization.md) §_Resident modes_), presented
during onboarding as two checkboxes, **both checked by default**:

> ☑ **Start Agent Harbor automatically when this computer starts**
> ☑ **Let me start tasks on this computer from anywhere**

The first governs whether the daemon is resident, and therefore whether the
enrollment comes back after a reboot; the second governs whether an automatic
enrollment is kept at all. They are independent: a machine can be resident but
decline remote work, or accept remote work only once the user has started
Agent Harbor since the computer last started.

Neither checkbox installs anything. The service artifacts are laid down once by
the installer or the OS package with the privileges that step already has;
"start at startup" sets the **run-at-startup setting** (`daemon.autostart`) that
the always-installed per-user startup service reads at login, and "start tasks
from anywhere" sets a **config key plus a data row** in `enrollments.toml`. That
is why onboarding can offer both without an admin prompt. The CLI equivalents
are `ah server autostart` and `ah server remote-tasks`
([CLI/server.md](CLI/server.md#ah-server-autostart--ah-server-remote-tasks)).

Both default to on for the same reason: a machine that silently drops out of
the user's fleet every time they close a terminal is a worse default than one
that stays reachable, and a fleet whose owner just signed in is not much of a
fleet if the machine they are sitting at contributes nothing to it. Turning
either off is fully supported and never degrades local work.

What **is** durable is the **device identity** (§2.4.3), not the connection and
not necessarily the SVID. Two cases:

- **Short absence** (sleep, daemon restart, brief network loss): the SVID under
  `$STATE/agent-harbor/enrollment-daemon/<name>/` is still valid, the daemon
  reconnects with it, and §6.7.1's reattach window applies unchanged.
- **Long absence** (the executor was `Reaped`, so its SVID was revoked per
  §6.7.1): the daemon notices the revocation on reconnect, transparently
  re-runs the §2.4.2 self-enroll mint, and gets a fresh SVID. Because the mint
  is keyed by the stable `device_id`, the server binds the new SVID to the
  **same executor row** — the machine reappears as itself, not as a second
  fleet entry, and its history is continuous. No human is involved in either
  case; that is the whole point of the token being daemon-minted.

Only `ah logout`, an explicit `ah logout --enrollment <name>`, or a server-side
revoke removes the device from the fleet for good.

#### 2.4.2 How the daemon enrolls itself

The auto-enrollment reuses the §3.7 `jwt_token` bootstrap path end to end; the
only thing that changes is **who asks for the token**. Instead of a human
copying a token out of a web UI, the daemon mints one for itself using the
platform session it already holds:

1. The daemon resolves the target server from the platform session store
   (`ah login`'s `session.json`), preferring the server named by
   `remote-server` when several sessions exist.
2. It derives a **stable device id** for this host (see §2.4.3) and calls
   `POST /api/v1/executors/self-enroll` with the user's bearer token. The
   server mints a single-use, ≤15-minute bootstrap token scoped to that
   `(user, device_id)` pair and returns it alongside the fleet QUIC URL —
   the same `MintBootstrapTokenResponse` shape the operator flow returns.
3. The daemon writes an enrollment row into `enrollments.toml` — the same
   atomic, lock-guarded upsert keyed by the server's derived `<name>` that
   §2.3 mandates — marked `source = "auto"` (§2.4.4), redeems the
   token at `POST /api/v1/executors/enroll`, receives its SVID + trust bundle,
   and brings up the connection loop — one more loop inside the **same**
   single per-host daemon process of §2.2.
4. On a later start with a still-valid SVID present, step 2 is skipped
   entirely: the daemon reconnects with the stored identity. A mint happens on
   first enrollment and after a revocation (§2.4.1), never on every daemon
   start.

For a declared enrollment (§2.4 above), a step 0 precedes step 1: with no
session for the declared server, the daemon exchanges the declared API key for
one; with a session but no usable SVID, it renews the session first when the
access token has expired or the last attempt failed, and exchanges the key
again when the renewal is refused. With a session and a usable SVID it does
neither, so a restart makes no exchange and no mint.

Steps 2–3 run in the background and never block the `ah` command that spawned
the daemon. A self-enrollment failure — offline, expired login, server
unreachable, permission denied — is recorded on the enrollment row and surfaced
by `ah login status`, but it **never** fails the user's actual command. Local
work does not depend on the fleet being reachable.

**A device whose enrollment is held elsewhere** (2026-12-01, OBS-M16). The hub
answers a mint with `409 enrollment_already_active`, naming the executor, for
as long as another valid identity of this `(user, device_id)` exists (API.md
§ `POST /api/v1/executors/self-enroll`, "Idempotency"): another daemon on this
host holds it (a second daemon with its own state directory derives the same
`device_id`, §2.4.3), or this daemon lost its identity files. No retry changes
that answer, so the daemon treats it like the policy denial of §2.4.5:

- the re-mint episode ends instead of retrying under the backoff;
- the row records the refusal, naming the holding executor and the remedy (stop
  the other daemon, or have an org owner revoke that executor);
- a hold is kept beside the row (`$STATE/<name>/held.json`), and reconciliation
  passes do not mint for that row while it stands. `ah login` (which rewrites
  the session store; a token refresh that rewrites it counts too), a daemon
  start, or an hour without either re-arms it, and the next pass asks once. The
  hour lets a device recover on its own once the presence reaper retires the
  old identity. `ah enroll` installs an operator row from its own capability
  and does not self-enroll, so no hold applies to it.

Before this, the refusal was transient: the pool retried it at the 60 s cap and
the declared loop up to every 30 minutes, for as long as the process lived
(1,358 such requests in 3 h on the fleet hub; one daemon at attempt 5,677).
Recovering a device that lost its identity without an owner's revoke needs the
hub to accept a replacing enrollment, which is the hub's half of the issue of
2026-11-18. Whether a second daemon with a non-default state directory should
run the fleet enrollment pool at all is not decided here; it is recorded in
that issue.

#### 2.4.3 Device identity

`device_id` must be stable across reboots and daemon restarts, must not collide
between two machines, and must not leak a user-identifying value to the server
in the clear. It is derived as
`blake3(host_machine_id ‖ os_user_id ‖ "agent-harbor/device/v1")`, truncated to
128 bits and rendered as hex, where `host_machine_id` is
`/etc/machine-id` (Linux), the `IOPlatformUUID` (macOS), or the
`MachineGuid` (Windows). A host with no readable machine id falls back to a
random id persisted under `$STATE/agent-harbor/device-id`, which is stable for
as long as that state directory survives.

The human-facing **device name** defaults to the hostname (`AH_DEVICE_NAME`
when set, the same name a direct session's registration gives its host,
[Auto-Daemonization.md](Auto-Daemonization.md) AD-REQ6) and is what
`ah login list`, the WebUI fleet view, and the tray tooltip display; it is
settable with `ah login --device-name` and is never used as an identity.

#### 2.4.4 `source = "auto"` rows are daemon-owned

An enrollment row carries a `source` field: `operator` (the §2.3 default, written
by the unattended `ah login`) or `auto` (written by the daemon). The distinction is
load-bearing in exactly three places:

- **Reconciliation.** On every start the daemon reconciles `auto` rows against
  the current platform sessions and declared enrollments: a session with no row
  gets one, and a row whose session was removed by `ah logout` is disconnected
  and its identity wiped — unless the configuration declares it, in which case
  the declaration wins, the row and its identity stay, and the daemon signs in
  again (Self-Hosted-Fleet.md §3.2.1).
  `operator` rows are never touched by reconciliation — the daemon has no
  authority to un-enroll something a human asserted.

  The hub keys an executor by `(organization, device_id)`, not by the URL a
  session used, so two sessions for one hub under two URLs (a renamed host, an
  IP and a name) produce two `auto` rows that hold **one** executor. Both
  cannot be live: each mint or renewal supersedes the other's serial
  ([Identity-Lifetimes.md](Identity-Lifetimes.md) §2 rule 4), and both
  connecting contend for the one gateway lease. Reconciliation therefore treats
  `auto` rows naming the same executor id (the redeemed or staged bootstrap
  payload's `vm_id`) at the same fleet URL as duplicates. The row holding the
  newest issuance stays live (a capability staged and not yet redeemed counts
  as newest; ties go to the first name). Every other duplicate is **parked**:
  the row and its identity are kept, but it is never minted for, never
  connected, and any capability it staged is withdrawn, so it cannot become the
  newest later (a redemption already in flight when the row is parked can
  still complete; the next pass then corrects the choice once). Its
  `last-error` names the row it duplicates and the remedy, and
  `ah login status` shows it. The remedy is `ah logout --server <its URL>`,
  except for a row its server's `enroll` declaration keeps
  ([Self-Hosted-Fleet.md](Self-Hosted-Fleet.md) §3.2.1), which signs in
  again after a logout: there it is removing the declaration or signing out
  of the other row. Parking is recomputed on every pass from the rows and the
  files beside them, and is decided before any mint, among the rows that stay
  desired (those with a session and those a declaration keeps); a row parked
  because of a mint is parked in the same pass, before its connection loop
  could run beside the new one. When the
  live row's session goes, the parked row is no longer a duplicate and enrolls
  as any other row does.

- **Presence semantics.** An `auto` executor going `Lost` is the expected
  outcome of closing a laptop and MUST NOT raise the operator alert an
  `operator` executor's disappearance raises (§6.7.1).
- **Display.** `ah login list` tags the row so it is obvious which enrollments
  a user manages and which the daemon manages on their behalf.

The unattended `ah login --bootstrap-token[-file]` (formerly `ah enroll install`)
against a server that already has an `auto` row **promotes** that row to
`operator` in place, keeping the existing SVID ([CLI/login.md](CLI/login.md#unattended-enrollment-and-enrollment-management)).
This is the escape hatch for a user who wants their machine to stay
enrolled on terms they control rather than the daemon's. A bootstrap token given with a
promotion is not used when the `auto` row already holds an SVID: the row's
staged bootstrap payload names the executor the SVID was issued to, and
replacing it with the token's would make the `Hello` claim another executor.
The per-user daemon is told to drop the row's connection loop, and
`ah server enrollment-agent` takes it over.

#### 2.4.5 Authorization: self-enrolling your own machine is not an admin action

The operator flow gates `POST /api/v1/executors/bootstrap-token` on
`executor.admin` / `ManageExecutors` — correct, because it adds a machine to a
**shared** fleet that other members' work may be scheduled onto.
Self-enrollment is a different act with a different blast radius: the caller is
adding **their own** device, for **their own** sessions.

It is therefore gated on a distinct verb, `executor.self_enroll` (§3.4.1),
granted to ordinary members by default, and the resulting executor is created
**owner-scoped**: placement only considers it for sessions whose requesting
principal is its enrolling user, unless the user (or an admin acting on the
tenant's policy) explicitly widens it with `ah login share --team <id>`. The
organization roles `viewer` and `billing_admin` only read
([Organizations and Teams](Organizations-and-Teams.md#roles-that-only-read)),
so a member with one of them enrolls no machine: the request answers `403`.
On a
single-user deployment a request that carries no user id is the deployment
owner: the owner key and every named per-host key (`AH_API_KEYS_DIR`)
authenticate that way. A machine such a request self-enrolls is bound to the
deployment's stable principal id (`single-user`); a request attributed to a
user (a per-user API key, `X-User-Id`) binds that user, as on any deployment.
Placement and the per-executor verdict of `GET /api/v1/executors`
(`capabilities.entitled`, `entitlementReason`) both name a request with no
user id on a single-user deployment as `single-user`, so the owner's own
machine is never reported `owned-by-another-principal`. The verdict is
decided from the owner bound on the executor's issued SVID wherever the
listing finds the executor, in the in-memory host registry or only through its
gateway lease. On a multi-tenant deployment a request with no user id owns
nothing. A
tenant that does not want personal laptops in its fleet at all revokes
`executor.self_enroll` org-wide, and the daemon's self-enrollment then fails
closed with a diagnostic naming the policy — it does not silently fall back to
an unauthenticated local-only mode.

### 2.5 Transports at a glance

- **Executor ↔ Server:** QUIC (UDP/443) via `quinn`, with **mTLS** using SPIFFE SVIDs. Multiplex **many independent streams** (control/RPC/tunnels) over one connection.
- **Client ↔ Server:** HTTPS (TCP/443). Two modes:
  - **HTTP CONNECT** (H1/H2) → byte‑for‑byte SSH tunnel to an executor's local `sshd`.
  - **WebTransport/WebSocket** → server‑side SSH client to the executor; browser gets a PTY stream.

---

## 3) Identity & Authentication (SPIFFE/SPIRE + OIDC)

### 3.1 Identities

- **aw‑agent (executor) identity:** `spiffe://<org>/ah/agent/<node-id>`
- **aw‑serve identity:** `spiffe://<org>/ah/serve`
- **Human clients (ah CLI / web):** OIDC (JWT) or enterprise mTLS. We _can_ also support SPIFFE for internal service users.

#### 3.1.1 Identity domains

An executor host runs two kinds of code, and they hold different credentials:

- The **controller domain** is the enrollment daemon (§3.9). It holds the
  executor's SVID and its private key, the enrollment registry, the
  bootstrap handoff and the control socket. It is the only party that talks
  to the gateway as the executor: it redeems credential grants, asks for
  recording-upload tokens and answers pull-RPCs.
- The **session domain** is where an agent session runs untrusted code: the
  session account (§2.3.3), its sandbox, or a guest VM. It holds only
  credentials scoped to its own session, each short-lived and bound to it:
  the credentials its `ExecuteAgent` redeemed
  ([Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways),
  "Executor credentials travel as a single-use reference"), a task-scoped SDK
  token, and its recording-upload token. It never holds the SVID.

How far apart the two domains are depends on the kind of executor:

| Executor kind                                                                                                          | Where the two domains are                                                                                                   | What an agent with root in its session can reach                                              | Hardening                     |
| ---------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------- | ----------------------------- |
| **Hosted and managed**: a platform-managed host (`managed_executor_host`) and its per-session VMs (`session_instance`) | the host holds the identity; each session runs in its own VM or microVM, which shares no credential namespace with the host | its own session's credentials                                                                 | fully hardened (K1–K4 below)  |
| **Per-session VM that enrolls itself** (`/vm-sessions/launch`, a per-session cloud VM)                                 | one VM, which is the session; its identity is **session-scoped** (below)                                                    | its own session's credentials and an identity that serves nothing but that session            | session-scoped identity (K1)  |
| **Personal, BYO and operator**: a user's own device (`source = "auto"`), a BYO executor, an operator-enrolled host     | one operating system; the boundary is the session account (§2.3.3)                                                          | the SVID key, when the session account can become root (the images grant passwordless `sudo`) | unchanged; informational only |

**Owner decision (2026-10-26): the fully hardened model applies only to
hosted and managed executors.** Personal, BYO and operator hosts keep the
behaviour above: no forced guest VM and no new placement restriction. They
only report the exposure: the executor listing and `ah health` say whether
the session account can become root ("The session-root label" below). The reason is the first-run experience. The local sandbox is the
default precisely so that an existing project works on the machine it already
builds on, with no image to build and no setup tax
([Agent-Harbor-Sandboxing-Strategies.md §2](Sandboxing/Agent-Harbor-Sandboxing-Strategies.md#2-developer-illusion--ux),
[Sandbox-Spec.md](Sandboxing/Sandbox-Spec.md): the built-in `local` profile is
the default on every command). Forcing a guest VM on a person's own machine
would put that setup tax in front of every first-time user. On those hosts
the session account's privilege is the operator's choice, as co-tenant
isolation is
([Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#multi-tenant-executors-isolation-is-a-deployment-choice-finding-from-review)).

Two rules apply to every executor kind, because they cost nothing and add no
friction:

- **A live connection follows its SVID.** The gateway re-reads the issuance
  row of the SVID a connection presented periodically (with its lease
  renewal, every 5 s) and before every credential-grant redemption,
  recording-upload or session-import token and command delivery. Once that
  row is revoked or expired, the gateway closes the connection and delivers
  nothing more on it (`access_point::recheck_live_identity`,
  `command_dispatch_worker`). Revocation no longer waits for a reconnect.
- **An SVID does not expire unless its lifetime is configured**
  ([Identity-Lifetimes.md](Identity-Lifetimes.md), operator decision
  2026-11-10). By default the server issues an SVID whose `not_after` is
  `99991231235959Z` (RFC 5280's "no well-defined expiration date"), and
  revocation is what ends it. An operator may set a lifetime with
  `platform.executor_svid_lifetime_secs` (`AH_EXECUTOR_SVID_LIFETIME_SECS`).
- **A service daemon renews an SVID that expires.** An enrollment daemon
  renews the SVID it redeemed itself (one under its identity directory) once
  two thirds of its lifetime have passed, over the existing rotation path:
  `POST /api/v1/executors/enroll` with `method = "svid_renewal"`, proving
  possession of the current key (§3.7, "Renewal"). Renewal does not depend on
  the QUIC connection: the daemon renews on schedule while connected, and
  again before every reconnect attempt once renewal is due, so a hub that
  drops the connection cannot let the SVID lapse. After a renewal on a live
  connection it tells the gateway (`ControlMessage::SvidRenewed`), which
  checks that the new serial is the same identity, rebinds its lease to it
  and keeps the connection. The next reconnect presents the new certificate.
  An SVID that expired anyway, but was not revoked, is renewed before the
  next reconnect; it does not become terminal. An SVID with no expiry is
  never renewed.

**Session-scoped identities.** A per-session VM holds its own SVID inside the
session domain, so that identity is what the session can steal. It is
therefore bound to its session. The bootstrap token carries the session
(`scope = "session"`, `session_id`, and the instance lease id when there is
one), and the issuance row records it (`issued_svids.scope`, `session_id`,
`lease_id`). Every per-session VM token is minted this way:
`/vm-sessions/launch` and the in-process LR2 path
(`vm_provisioning::stage_for_vm`) build the same scope
(`vm_sessions::vm_session_bootstrap_scope`). When the VM's launcher keeps a
`session_instance` lease (the cloud launcher does; Tart and devcontainer
launches keep none), the lease's intent is committed **before** the token is
minted (`VmSessionLauncher::reserve_instance_lease`;
[Durable-Execution-State-and-HA.md §2](Durable-Execution-State-and-HA.md#2-state-machine-and-crash-safe-invariants),
I1), so the token and the issuance name a lease that already exists, and a
launch whose lease intent fails boots nothing. Such an identity:

- is never a placement candidate: no task, sub-session or session of any
  member is placed on it, pinned or not;
- is delivered nothing but its own session's work: the gateway refuses a
  command, a credential grant or a recording-upload token for any other
  session, and every session-import token;
- lives no longer than its session: a renewal is refused once the session is
  terminal, and tearing the VM down revokes the session's SVIDs;
- lives no longer than its session's hard deadline (D5 below, Batch K2b): the
  token carries the deadline (`session_deadline`, the launch plus the maximum
  session lifetime), the issuance records it
  (`issued_svids.session_deadline`), the SVID's `not_after` is the deadline,
  or the configured SVID lifetime when that is earlier, a renewal is capped
  the same way,
  and nothing is issued or renewed once it has passed
  (`401 session_deadline_passed` at redemption);
- cannot share an executor id with a pool executor of its organization: an
  enrollment whose id has a live issuance of the other scope is refused
  (`409 executor_id_in_use`).

A stolen per-session identity is therefore worth exactly the session it was
issued for, which the thief already ran, and for no longer than that
session's deadline.

<!-- cspell:words nopass -->

**The session-root label.** Every enrollment daemon reports in its `Hello`
whether the account it runs agent sessions as can become root: on Unix, a
passwordless `sudo` rule to root for every command (`sudo -n -l` as the
account, or `sudo -n -l -U <account>` from a root daemon), a `permit nopass`
`doas` rule (`doas -C /etc/doas.conf`, run as the account) or uid 0; on
Windows, membership of the local Administrators group, nested groups
included (`session_root_probe`). The answer is `yes`, `no` or `unknown`
(passwordless rules for specific commands only, a session account decided per
request, a probe that could not run), with the account, how it gains root and
a one-line reason. It travels as the feature `session.root_access` (§6.8),
appended after the manifest merge, so it is persisted with the rest of the
inventory and an executor that predates it, which advertises no such feature,
reads as `unknown`. `GET /api/v1/executors` reports it as `sessionRoot`,
`ah executor list` as a `session-root=` column, and `ah health` prints it for
the host it runs on. For a personal, BYO or operator executor it is a label
only: no placement rule reads it and nothing is refused because of it. It is
also the executor's own claim, and nothing checks it: an executor can report
any value, so the label tells an operator about a host they trust, never the
server about one it does not. Placement reads it, with the host's session
shape (`session.shape`, §6.8), only for an executor whose issuance is
managed-class, a claim the platform mints and no executor can make (decision
D4 below, "Managed executors").

**Managed executors (Batch K2b).** "Managed" is the class of a
platform-provisioned host, and only the platform makes an executor one:

- **The claim.** The platform's managed-executor orchestrator mints the host's
  enrollment token through the enrollment authority
  (`ManagedHostEnrollment`, implemented by the server's
  `enrollment::ManagedHostTokenMinter`), after the host's lease intent and
  before its substrate create, so the token travels in the host's bootstrap
  payload. The token carries `executor_class = "managed"`, the operating
  system the platform provisioned (`managed_os`) and its binding
  (`single_principal`, with the bound principal as `owner_user_id`). The
  redemption records them on the issuance (`issued_svids.executor_class`,
  `managed_os`, `single_principal`; the class is always executor-scoped). No
  REST route mints the claim: the operator bootstrap token, self-enrollment
  and `/vm-sessions/launch` mint standard tokens whatever the request says,
  and a redemption takes the class from the token alone. A renewal copies the
  stored issuance's class unchanged, so it never adds it (nor drops it), and
  one executor id never holds live identities of both classes
  (`409 executor_id_in_use`, as for the two scopes). A token whose class the
  server cannot place (an unknown class or OS, a managed per-session token, a
  single-principal binding naming no principal) is refused.
- **The binding** (D6). The orchestrator binds a host to a single principal
  when its provisioning request asks for it (`singlePrincipal`), and the
  principal is the authenticated user who provisioned it, never one the
  request names. A bound host takes that principal's work only (team widening
  does not apply). An unbound host is multi-principal.
- **The placement rule.** For a managed-class executor (and only for one),
  every placement, hosted or local, applies
  (`placement::managed_host_admission_on`):
  - bound to a single principal: that principal's work, nobody else's;
  - unbound on Windows: nobody's work, until the Windows guest runtime exists
    (K4); placing work whose only candidates are such hosts answers
    `409 managed_windows_host_not_single_principal`;
  - unbound otherwise: work only when its `Hello` says each session runs in a
    guest of its own (`session.shape = guest`) or its session account cannot
    become root (`session.root_access = no`). A bare host whose account can
    (`yes`) or may (`unknown`) become root takes nobody's work; when it was the
    only candidate the placement answers
    `409 managed_host_sessions_not_isolated`. A managed host reports `guest`
    only once its QEMU/KVM guest runtime is configured and ready (K2c-2);
    every other unbound managed host that can become root is refused, which
    leaves hosted placement onto BYO executors, the only kind production
    runs today, unchanged.

  A personal, BYO or operator executor is placed exactly as before, whatever
  it reports. The gateway stores every executor's `Hello` as reported (the
  feature-set hash a heartbeat compares is computed over the stored
  inventory); what makes a `guest` shape mean something is the class of the
  issuance placement checks, not the gateway.

- **Production.** Managed executors are not offered in production yet: the
  hosted cell provisions through the in-process backend, which creates no
  host, and no orchestrator there has an enrollment authority attached. Both
  arrive with the real `ProvisioningBackend` (K2d).

**The phased plan** (tracked in
internal issue record):

1. **K1**: this section; the live-connection re-check and SVID renewal for
   every executor; session-scoped identities for self-enrolling per-session
   VMs.
2. **K2**: on managed hosts, every session runs in a guest VM of its own while
   the host keeps the identity; the platform `ProvisioningBackend` that
   creates them. The owner settled its design on 2026-10-28:
   - **D1. A QEMU/KVM guest counts as a microVM** (`IsolationMechanism::MicroVm`
     in the platform orchestrator's `IsolationBoundary`): each session gets its own kernel, which is
     the boundary that matters. A managed Linux host therefore needs
     `/dev/kvm`; Firecracker and Cloud Hypervisor stay optional.
   - **D2. The host reaches the guest; the guest never reaches the host.** The
     host daemon opens SSH into the guest with a key it mints for that guest
     alone and discards with it. The session bundle (the credentials the host
     redeemed over its own SVID connection, the task-scoped SDK token, the
     recording-upload token) goes in by file copy, and the results come back
     on the SSH session's stdout. The guest has no route to the host daemon's
     control socket, its identity directory or the gateway connection.
   - **D3. The workspace lives in the guest.** Every session-scoped call the
     executor serves (§6.9's `Workspace` verb, the `git` inspections,
     snapshots, the recording) is forwarded to that session's guest. Nothing
     session-scoped runs on, or writes to, the host's filesystem
     ([Durable-Execution-State-and-HA.md §2](Durable-Execution-State-and-HA.md#2-state-machine-and-crash-safe-invariants):
     a `session_instance` shares no writable filesystem with the host).
   - **D4. "Managed" is a platform claim, not an executor's.** The platform
     mints a managed-class claim into the enrollment token it provisions a
     managed host with, and the issuance records it (`issued_svids`). The
     `Hello`'s description of how a host runs sessions (a guest VM per
     session) is trusted only from a managed-class issuance, so no executor
     can promote itself into hosted placement.
   - **D5. A session instance ends.** A `session_instance` lease gets a hard
     deadline: its start plus the maximum session lifetime, **24 hours** by
     default and overridable by the operator, or, when the launch's substrate
     admits less, its start plus that (an AWS instance on a contract session:
     `limits.max_deadline`, 4 hours by default;
     [Cloud-VM-AWS-Account-Contract.md](Cloud-VM-AWS-Account-Contract.md#tags-and-the-deadline),
     added 2026-12-04). The launch decides it once, before the lease and the
     token, and reports it in its response (`session_deadline_unix`). A session-scoped SVID's
     `not_after` is that deadline, or the configured SVID lifetime when that
     is earlier (an SVID has no lifetime of its own by default since
     2026-11-10; [Identity-Lifetimes.md](Identity-Lifetimes.md)), and no
     renewal extends past it.
   - **D6. A Windows managed host takes hosted work only when it is bound to a
     single principal.** Until the Windows guest runtime exists (K4), hosted
     work for a Windows managed host that serves more than one principal is
     refused with `409`.

   <!-- cspell:words passt nodefaults -->

   The owner settled the questions the K2c plan left open on 2026-11-05:
   - **D7. The guest's network.** Each guest runs in a network namespace of
     its own through `pasta` (passt) with `--no-map-gw`: it has no route to
     the host's loopback services (the gateway, the REST server, the control
     socket), to another guest, or to another guest's forwarded port.
     Ordinary internet egress stays open. The guest uploads its recording
     directly to the hub with the session bundle's recording-upload token, and
     the host pushes each fresh token into the guest before the current one
     expires (the guest holds no identity to ask with). Batch K2c-1 defines the
     configuration and the provisioner contract that carries it; the real QEMU
     wiring is K2c-2.
   - **D8. A guest's end is explicit.** The server sends the executor an
     `EndSession` pull-RPC (§6.3) when a session ends, and the executor tears
     the session's guest down on receipt (its VM, its disk, its key), so the
     guest lives exactly as long as the session. A session ends when it is
     deleted, not when its agent run ends: its diff, file reads, review,
     recording and forks are served from its guest after the run, for as long
     as the server routes them to the executor (§6.3, "What the session ended
     means"). A host
     that runs its sessions itself releases the session's in-memory state and
     nothing more: it never deletes a workspace, a snapshot or a recording it
     keeps today. D5's deadline stays as a backstop: the executor also tears a
     guest down past its deadline when no `EndSession` arrives. An idle-linger
     timer is not the mechanism.
   - **D9. Task `.ah/` state.** Each guest session is a replica of its own in
     the server's task-state sync
     ([Hosted-Tenant-Isolation.md §Task state on more than one executor](Hosted-Tenant-Isolation.md#task-state-on-more-than-one-executor)):
     two sessions on one guest-mode host are two machines, and nothing assumes
     they share a filesystem. The server-side change (the replica key and the
     "same executor, not synced" rule in `hosted_task_state_sync`) is K2c-3.
   - **D10. A guest's workspace follows
     [Session-Starting-Points.md](Session-Starting-Points.md).** A per-session
     guest is a per-task VM ("Per-Task Environments"): it boots from the
     image-backed starting point, a QCOW2 overlay on the Layer 4 branch
     starting-point image (or the Layer 3 project image, or the Layer 2 AH
     base image, when no newer layer exists; "Image-Backed Starting Point
     Layers"). State that is uncommitted, or newer than the image, arrives as
     a cross-environment delta (VCS-tracked files only, computed and applied
     through `ah-repo` and `ah-workspace-delta`; "Cross-Environment
     Handling"), applied inside the guest. Nothing is mounted from the host.
     Using real images is K2c-2 and K2d; there is no other seeding mechanism.

   Settled with them: the guest runs a persistent runner that holds the
   session's state across SSH sessions and host restarts; every new guest's
   first exchange is a protocol-version handshake; a guest-mode host withdraws
   `operations.program` and `sessions.resume` from its `Hello` and refuses the
   branch verbs (`guest_session_unsupported`) until K2c-4; the executor's
   command journal, which holds the serialized results of non-idempotent
   commands, is allowed controller data; and the guest's own disk and VM
   directory are its block device, not a shared filesystem, with its serial
   console off or bounded.

   It lands in four sub-batches:
   - **K2a (delivered)**: every per-session VM token is session-scoped (the
     in-process `stage_for_vm` path minted an executor-scoped one); the
     cloud launcher's lease id (`lease-<bootstrap jti>`) is recorded as intent
     before the token is minted and travels in the token into
     `issued_svids.lease_id`; the session-root label above.
   - **K2b (delivered)**: the managed-class claim and its placement rule (D4,
     "Managed executors" above), the Windows rule (D6), and the session
     deadline (D5): the maximum session lifetime is the server's
     `max_session_lifetime_secs` (`AH_MAX_SESSION_LIFETIME_SECS`; the NixOS
     fleet-hub module's `maxSessionLifetime`), 24 hours by default and at most
     366 days (a larger setting is capped), clamped to what the launch's
     substrate admits (D5); the cloud
     launcher records it on the `session_instance` lease (`expires_at`), the
     token and the issuance carry it, the launch response reports it, and the reaper ends the lease and
     revokes the session's SVIDs past it
     ([Durable-Execution-State-and-HA.md §3](Durable-Execution-State-and-HA.md#3-the-reconciler--reaper)).
     The lease's `session_id` now names the session the VM runs (it held the
     VM's name, which the lease keeps as `attributes.vm_name`).
   - **K2c**: the guest-session runtime on a managed host (D2) and the
     forwarding of session-scoped calls into the guest (D3), in four
     sub-batches:
     - **K2c-1 (delivered)**: everything but the hypervisor, with a fake
       guest. Guest mode is opt-in through the host's own configuration only
       (`enrollment.session-runtime = "guest"`,
       [Configuration.md](Configuration.md)); unset, the daemon runs exactly
       today's code path, so personal, BYO and operator hosts keep their zero
       setup tax.
       - **The guest protocol** (`ah-executor-control-proto::guest`): one
         request and one reply frame per SSH exchange, a version handshake
         (`GUEST_PROTOCOL_VERSION`; a guest on another version is torn down,
         `guest_protocol_mismatch`), and the **session bundle**: the
         credentials the host redeemed over its own connection (the
         task-scoped SDK token among them), the recording-upload token and the
         Extensions bundle. Never the SVID, its key or the executor credential
         key.
       - **The guest runner** (`ah server guest-runner`, hidden):
         `install-bundle` writes the bundle to the guest's tmpfs
         (`/run/ah-guest/bundle.json`, mode 0600) from the SSH session's
         standard input; `serve` is the persistent runner, serving the
         session's pull-RPCs with the same `InVmLocalServices` a host uses,
         its recording kept on the guest's disk; `call` proxies one request
         to it and answers the handshake itself. The runner refuses any
         request that names another session, or none
         (`guest_session_mismatch`).
       - **The transport**: system `ssh` with `-F` the null device, no
         forwarding of any kind, the key minted for that guest alone, the
         guest's host key pinned under a per-guest alias, a fixed remote argv
         of plain tokens and the data on standard input only
         (`ah_remote_exec::PinnedSshTarget`), multiplexed over a ControlMaster
         of the guest's own.
       - **The provisioner contract** (`GuestProvisioner`): `provision` takes
         the session's starting point (an image reference and an optional
         delta, D10); the per-guest key and the guest's pre-generated host key
         live in the guest's VM directory and are destroyed with it. Only a
         fake provisioner exists; a guest-mode host has no usable runtime.
       - **The router** (`GuestSessionServices`): every session-scoped verb
         is forwarded to the session's guest and served nowhere else (an
         exhaustive classification, `guest_route`, so a new verb does not
         compile until it is routed); a session with no guest is refused
         (`guest_session_not_found`); `ExecuteOperation`, `CancelOperation`,
         `ResumeAgent` and the branch verbs are refused
         (`guest_session_unsupported`). The host keeps the fence, the command
         journal, credential redemption and result retention.
       - **Fail closed**: a guest-mode host whose runtime is not usable (no
         provisioner, a failed probe, or a value of the key other than `host`
         or `guest`) refuses every session (`guest_runtime_unavailable`) and
         reports `bare`; it never runs a session on the host.
       - **`EndSession`** (D8), end to end: the server emits it and the
         executor acts on it (§6.3), with the deadline backstop.

       With K2c-1 alone, the `Hello` reported `session.shape = bare` on every
       host.

     - **K2c-2 (delivered)**: the real guest runtime, and only then the
       `Hello` reporting `guest`.
       - **The QEMU/KVM provisioner** (Linux, `QemuGuestProvisioner`): one
         KVM guest per session (D1: `/dev/kvm` is required, no emulated
         fallback), named `ah-guest-<session>`, booted from a QCOW2 overlay
         on the starting point's image (D10; the configured
         `[enrollment.guest] image` until the server selects one, K2d). No
         9p, no virtio-fs, no host directory of any kind; no serial console
         (`-nodefaults`, nothing the guest prints reaches the host). Its
         network is a namespace of its own made by `pasta` with
         `--no-map-gw` and every automatic forward off (D7): its loopback
         and its user-network gateway (`10.0.2.2`) are its own, the host's
         addresses reach nothing bound on the host's loopback, and the only
         port forwarded in is its SSH port on the host's `127.0.0.1`;
         ordinary egress stays open. `pasta`'s outbound sockets are bound to
         the host's outbound interface (`--outbound-if4`/`--outbound-if6`,
         the interface of the default route): a host socket would otherwise
         reach the host's own other addresses (a bridge, a VPN, an extra
         loopback address), and through them every service bound to the
         wildcard. A family without a default route is off in the
         namespace, and a host without any gets no guest. The guest's name
         lookups are mapped to a resolver beyond the host too
         (`--dns-forward`, `--dns-host`, port 53 only): the configured
         `[enrollment.guest] dns-server`, else the host's first resolver that
         is not one of its own addresses.
         Its SSH host key is generated on the
         host before it boots and injected through cloud-init (`ssh_keys`,
         no generated key), so the host pins it from the first connection.
         Everything it owns on the host (its overlay, its key, its seed ISO,
         its suspended memory) is in its VM directory (mode 0700), written
         before QEMU starts so a daemon that dies mid-launch finds it at its
         next start (adopt or reap), and removed when it is torn down. The
         launcher is the guest runtime's own, not `ah-vm`'s
         `QemuKvmOrchestrator`: that one daemonizes QEMU (a guest's QEMU is
         `pasta`'s foreground command), talks HMP (suspend needs QMP),
         writes a serial log and shares host directories, and lets the guest
         make its own host key. Consolidating the two is proposed in
         `issues/2026-11-20-the-guest-session-qemu-launcher-duplicates-part-of-ah-vms-qemu-kvm-orchestrator.org`.
       - **The starting point's delta** (D10) is applied inside the guest
         (`GuestRequest::ApplyStartingPoint`, through `ah-repo` and
         `ah-workspace-delta`), before the bundle. Which image a session
         starts from is still the host's configuration: the server carries
         no starting-point selection yet (K2d).
       - **The server's deadline** (D5): `ExecuteAgent` carries the session's
         hard deadline (`session_deadline_unix`, placed plus
         `max_session_lifetime_secs`); the guest never outlives it nor the
         host's own `max-session-lifetime-secs`, and a session already past
         it gets no guest. The reaper ends a hosted session past it
         (`EndSession`) whether or not it has a `session_instance` lease.
       - **Capacity**: a finished session's guest (its run answered) is
         suspended to disk after `suspend-idle-secs` without a call, or when
         the host is at `max-guests` and a new session needs the room; a
         suspended guest does not count toward `max-guests`, and the next
         call for its session resumes it, its memory (and so its runner's
         state) intact. Its session is not ended by any of this.
         - **The suspended memory is sealed.** It holds the session bundle
           (the run's credentials and tokens, on the guest's tmpfs), so it
           never reaches the host's disk in plaintext: QEMU migrates into a
           pipe handed to it over QMP, and the daemon seals the stream
           (XChaCha20-Poly1305 records, `memory.sealed` in the VM directory)
           under a fresh key per suspend that only its memory holds.
         - **A daemon restart cold-boots the guest.** The key does not
           survive the daemon, so a restarted daemon that re-adopts a
           suspended guest boots it again from its disk at the next call for
           its session, discards the sealed memory, and primes a new runner
           with a bundle without credentials (the run is over): the finished
           session's diff and files are served from what the guest had
           written to its disk.
         - **The guest's disk is the guest's.** The overlay holds the
           workspace and whatever the agent writes to its home, which
           includes the credential files of its run (written into the
           agent's home by the guest's executor). They stay in the VM
           directory (0700) for as long as the guest lives and go with it;
           keeping them on a tmpfs in the guest is the images' job (K2d).
       - **Host-only configuration**: the runtime's keys and
         `enrollment.workspace-roots` are read from the host's own layers
         only, never from a workspace file in the daemon's working
         directory.
       - **`session.shape = guest`** is reported only by a host configured
         for guest sessions whose runtime is ready: `/dev/kvm` opens, the
         image exists, and QEMU, `pasta` and a cloud-init seed tool are on
         the daemon's `PATH`. Every other host reports `bare`.

       The real-KVM tests (`guest_session_kvm_e2e`, gated on `/dev/kvm` and
       `AH_GUEST_E2E_IMAGE`) show root in a guest cannot read the host's
       identity, reach the host (its loopback, its wildcard-bound services
       on any of its IPv4 or IPv6 addresses) or another guest, or reach the
       gateway, that a session's credential grant is redeemed by the host,
       once, over the real hosted gateway and never reaches a guest as a
       reference, that egress and name resolution work, that teardown
       discards the key and the disk, that a whole session writes nothing
       session-scoped to the host, that a suspended guest resumes from its
       memory with its finished session's diff and no plaintext credential
       at rest in its VM directory, that a restarted daemon cold-boots it,
       and that a launch cut off half way is reaped at the next start.

     - **K2c-3 (pending)**: workspace parity (the hosted-workspace corpus run
       through the router) and task state (D9): each guest session its own
       replica in the server's task-state sync; a fork seeded into a guest of
       its own.
     - **K2c-4 (pending)**: terminal attach, `ResumeAgent` and
       `ExecuteOperation` in a guest, and session-scoped branch verbs.

   - **K2d (pending)**: the real platform `ProvisioningBackend` (today only an
     in-process fake) and the guest images, built from the
     `ah-vm-image-templates` `agents` branch.

3. **K3**: the executor generates its key and sends a CSR, so the server
   never holds or ships a private key; hardware-backed keys (TPM, cloud KMS)
   where the host has them; key rotation.
4. **K4**: the Windows guest runtime; re-measuring an agent with `sudo` on a
   managed executor, and closing the issue. (The exposure report for
   personal, BYO and operator hosts moved forward to K2a: the session-root
   label.)

### 3.2 SPIRE deployment (managed via NixOS modules)

- **spire‑server** runs in our control environment; issues SVIDs under `spiffe://<org>/...`.
- **spire‑agent** runs on every executor and on the server host; exposes the **Workload API** over a Unix socket.
- **Node attestors:** pick per environment (e.g., `x509pop`, cloud IID, or k8s).
- **Workload attestors:** match the aw‑agent and aw‑serve binaries/UIDs or cgroups.

### 3.3 mTLS policy

- **Executor→Server:** aw‑agent presents `spiffe://<org>/ah/agent/*`; aw‑serve verifies and authorizes. The **SPIFFE ID becomes the executor's canonical ID**.
- **Server→Executor:** aw‑serve presents `spiffe://<org>/ah/serve`; aw‑agent validates to prevent MITM.

### 3.5 Pluggable Identity Providers (SPIFFE-first)

While SPIFFE via the SPIRE Workload API is the production default, the agent supports a pluggable identity provider interface so operators can bring their own PKI without code changes. SPIFFE remains first‑class and easiest to use; alternatives must still enforce peer verification.

Provider interface (conceptual):

```rust
struct TlsMaterials { client: rustls::ClientConfig, server_id_policy: PeerPolicy }

#[async_trait]
trait IdentityProvider {
  async fn load(&self) -> TlsMaterials;                // initial creds
  fn watch(&self) -> Pin<Box<dyn Stream<Item = TlsMaterials> + Send>>; // rotations
}

enum PeerPolicy {
  SpiffeId { expected: String },
  SanAllowlist { dns: Vec<String>, uri: Vec<String>, spki_pins: Vec<String> },
}
```

Built‑in providers:

- SPIFFE (default): Reads X.509 SVID + trust bundle from the SPIRE Workload API UDS, auto‑rotates, and enforces `PeerPolicy::SpiffeId` against the server. Implemented in `crates/ah-identity-provider/src/spiffe_provider.rs` (feature `spiffe`). Wired in the enrollment-daemon's production connector for the bootstrap-from-carrier path (it materializes files from the redeemed JWT and feeds them through `FilesIdentityProvider`); native SPIRE Workload API dispatch from `ProductionConnector::connect` is the documented next step.
- Files: Reads PEM keypair and CA bundle from disk, watches for changes (inotify/kqueue) and hot‑reconnects; enforces `SanAllowlist` with DNS/URI and optional SPKI pins. Shipped end-to-end (`crates/ah-identity-provider/src/lib.rs::FilesIdentityProvider`); dispatched from `ProductionConnector::connect` at `crates/ah-cli/src/server/enrollment_pool.rs:1212`.
- Vault: Fetches short‑lived certs from Vault PKI (AppRole/JWT/etc.), renews on TTL, and enforces `SanAllowlist`. Provider module `crates/ah-identity-provider/src/vault_provider.rs` is feature-complete with HTTP-API integration and unit tests; the enrollment-daemon's production dispatch bails today (`enrollment_pool.rs:1310`), so operators using Vault PKI must use `ah login --identity-provider files` after pre-rotating the certs out-of-band. See [Credentials-Integration-Audit.md §1.3](Credentials-Integration-Audit.md#13-production-dispatch-the-gap) and [Credentials-Integration-Guide.md §3.3](Credentials-Integration-Guide.md#33-executor-install-the-enrollment-daemon) for the workaround and the planned wiring.
- Exec: Runs an external command that prints PEM materials; refreshes on a fixed interval; enforces `SanAllowlist`. Provider module `crates/ah-identity-provider/src/exec_provider.rs` is feature-complete and wired into `ah-cli/src/agent/enroll.rs::load_identity`; the enrollment-daemon's production dispatch path (`enrollment_pool.rs:1310`) does not yet read `--exec-command` from the enrollment registry. Same audit reference as Vault.

Runtime behavior:

- On start, construct the provider from CLI/config, call `load()` to build `quinn/rustls` client, and connect.
- Subscribe to `watch()`; on update, gracefully reconnect to apply new TLS materials.
- Always enforce peer policy (SPIFFE ID in default mode; SAN allowlist in others).

For operator-facing setup walkthroughs across deployment shapes (local
workstation, single-cloud, enterprise mixed-cloud, K8s-native,
Nomad-native, air-gapped) see [Credentials-Integration-Guide.md](Credentials-Integration-Guide.md).

### 3.4 Token‑based user auth

- **CLI/Web users** authenticate to aw‑serve using **OIDC JWT** (Auth0/Keycloak/…):
  - Bearer token in HTTP `Authorization` for REST/RPC.
  - For HTTP CONNECT, token in `Proxy-Authorization: Bearer …`.
  - For WebSocket, token in `Authorization` header during upgrade.

- **AuthZ**: RBAC mapping `user → allowed executors/projects` and named
  per-verb permissions (§3.4.1). Tenant isolation is a necessary gate but
  **not sufficient**: a user inside the correct tenant is still constrained to
  the verbs their roles grant.

Implementation status: `crates/ah-rest-server/src/auth.rs::AuthConfig`
ships HS256 JWT validation (with optional `iss`/`aud`) and constant-
time API-key comparison; OIDC issuer-URL discovery, asymmetric JWKS,
and the generic per-route RBAC engine that resolves `Claims::roles` into the
§3.4.1 permission set are tracked in
[Credentials-Integration-Audit.md §§2-3](Credentials-Integration-Audit.md#2-authn-surfaces).
Tenant isolation (`crates/ah-rest-server/src/middleware/tenant.rs`) is the
per-tenant scoping gate; the named-verb matrix below layers on top of it.

#### 3.4.1 Executor route-level RBAC (named per-verb matrix)

`user → executor → verb` is normative, not advisory: every executor-facing
route is gated by a **named permission** from a fixed verb set, and
`Claims::roles` maps to those permissions through the tenant's role bindings.
The canonical verbs:

| Permission                  | Gates                                                                        |
| --------------------------- | ---------------------------------------------------------------------------- |
| `executor.ssh`              | HTTP CONNECT tunnel (§5.1) and browser SSH terminal (§5.2) to an executor    |
| `executor.exec`             | ad-hoc command execution over the tunnel                                     |
| `executor.launch_session`   | `LaunchSession` placement onto an executor (§6.3)                            |
| `executor.dispatch_process` | `DispatchProcess` / `ah session run` against a live session (§6.3)           |
| `executor.read_logs`        | reading session logs / live-tail / recordings                                |
| `executor.attach_terminal`  | opening a read-write terminal attachment to a live session (§6.3.1)          |
| `executor.stop`             | stop / cancel / terminate a session or executor (cost + safety path)         |
| `executor.self_enroll`      | enrolling **the caller's own** device as an owner-scoped executor (§2.4.5)   |
| `executor.admin`            | enroll / revoke / reconfigure an executor, feature reannounce, mutate labels |

`executor.attach_terminal` is deliberately separate from `executor.read_logs`:
reading a recording is an observation, while attaching a terminal **injects
keystrokes into a live agent's PTY** and is an act of control. A reviewer role
that may watch every session in the org must not thereby acquire the ability to
type into them. It is equally separate from `executor.dispatch_process`, which
starts a _new_ process rather than steering a running one.

`executor.self_enroll` is separate from `executor.admin` for the reason given in
§2.4.5: adding your own laptop is not the same act as adding a machine other
people's work will be scheduled onto, and collapsing the two forces every
personal install through an org administrator.

**Enforcement points.** Every executor-facing entry point checks the matching
permission **before** any side effect: the HTTP **CONNECT** handler, the
**WebSocket** upgrade, every **REST** route under `/api/v1/executors/*` and the
session-control routes, and every **server→executor RPC** (`LaunchSession`,
`DispatchProcess`, `PauseSession`, `StopSession`, `CancelSession`). The check is
evaluated on the receiving server against **current DB membership + roles**,
never from a cached role or a forwarded claim — matching the owner-side
re-check rule for destructive actions in
[Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways).

**Decision log.** Each decision — **allow and deny** — for a privileged verb
appends a `policy_decision_log` row. This is the **same tamper-evident decision
record** the hosted control plane owns (whose authoritative schema, append-only
grants, and per-tenant hash chain are defined in the Enterprise Control Plane
`policy_decision_log` §1.4); the executor plane is one writer of that contract and
adds the executor-specific verb/executor columns. Every row therefore carries a
**tenant-hashed actor** (never a raw principal id), a per-tenant monotonic `seq`
anchoring the tamper chain, a `reason_code`, and a `trace_id`, and pins both
`policy_version` and `access_epoch`:

```sql
CREATE TABLE policy_decision_log (
  tenant_id      TEXT NOT NULL,
  seq            BIGINT NOT NULL,      -- per-tenant monotonic; anchors the tamper-evident chain
  decision_id    TEXT NOT NULL,        -- ULID/UUIDv7
  request_id     TEXT NOT NULL,
  actor_id_hash  TEXT NOT NULL,        -- tenant-scoped hash of the principal (SPIFFE/OIDC subject), NEVER raw
  executor_id    TEXT,                 -- the resource the verb targeted
  verb           TEXT NOT NULL,        -- executor.ssh|exec|launch_session|dispatch_process|read_logs|stop|admin
  decision       TEXT NOT NULL,        -- allow|deny
  reason_code    TEXT NOT NULL,
  policy_version TEXT NOT NULL,
  access_epoch   BIGINT NOT NULL,      -- tenant membership/permission revocation epoch
  trace_id       TEXT NOT NULL,        -- W3C Trace Context, propagated end-to-end
  decided_at     TIMESTAMPTZ NOT NULL,
  prev_hash      BYTEA NOT NULL,       -- per-tenant tamper-evident chain
  event_hash     BYTEA NOT NULL,
  PRIMARY KEY (tenant_id, seq)
);
CREATE UNIQUE INDEX policy_decision_log_decision_id_uq
  ON policy_decision_log(decision_id);
```

The table is **append-only** (INSERT-only grants plus a `BEFORE UPDATE OR DELETE`
deny trigger) and **tamper-evident** (the per-tenant `prev_hash`/`event_hash`
chain), matching the hosted control plane's decision-log contract so a recorded
decision can never be silently rewritten and an actor id is never stored raw.
`access_epoch` is the tenant's membership/permission generation, bumped when a
user's roles change or they are removed from the org; it is the same epoch the
emergency-stop degraded mint binds (see
[Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways)),
so a stale grant is detectable and replayable.

**Release gate.** The named matrix + `policy_decision_log` are a
**hosted/commercial release gate**. The gate suite includes **same-tenant
negative tests** — a user with `executor.read_logs` but not
`executor.dispatch_process` is denied `DispatchProcess`; a user removed from the
org at `access_epoch e` is denied at `e+1` even holding a still-cached token —
alongside the cross-tenant negatives from the
[Durable-Execution-State-and-HA.md §9](Durable-Execution-State-and-HA.md#9-how-the-gates-run-local-multi-node-cell-harness)
cell harness.

##### Hosted storage of the policy and the decision log

Two product relations back this section on every backend:

- `org_executor_policies` holds at most one row per org: `self_enroll_allowed`,
  `policy_name`, `policy_version` and `access_epoch`. An **absent row is the
  default policy**: self-enrollment allowed, version `v1`, epoch 0.
- `policy_decision_log` has the columns above, with `org_id` as the tenant
  column (the ECP contract calls it `tenant_id`) and `decided_at` in Unix
  seconds. Its key is `(org_id, seq)`, and `decision_id` is unique.

In hosted mode both are forced-RLS on `org_id`
([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#registry), class R). The
request login holds **SELECT only** on `org_executor_policies`. No hosted request
path writes a policy, so a tenant request can neither lift its own org's
revocation nor lower its epoch. It holds **SELECT and INSERT** on
`policy_decision_log`. A `BEFORE UPDATE OR DELETE` trigger refuses every
rewrite, including one by the owner. No worker principal holds any authority on
either relation.

- **Reads fail closed.** A policy read runs inside a transaction signed for the
  org it names (`OrgExecutorPolicyStore::get_or_default`, or `_on` on the
  caller's signed transaction). Under forced RLS an unsigned read sees no row.
  It would silently answer the permissive default and ignore an org-wide
  revocation. The self-enroll rate limit (`count_allows_since`) is read the
  same way; unsigned, it would count zero.
- **One chain lock per org.** An append first takes the org's append lock, then
  reads the chain head, then inserts `seq + 1` chained to the head's
  `event_hash` (`PolicyDecisionLogStore::lock_chain_on` / `append_on`). On
  PostgreSQL the lock is a transaction-scoped advisory lock keyed by the org.
  `SELECT … FOR UPDATE` on the head would need UPDATE, which the append-only
  grant withholds, and it would lock nothing for an org's first row. On SQLite
  the lock is a no-op write, which makes the transaction write-first
  ([State-Persistence.md](State-Persistence.md#concurrency-and-locking)). The
  `(org_id, seq)` key is the backstop: a lost race is a unique violation,
  never a forked chain.
- **An allow is atomic with the effect it authorizes.** When an allow
  authorizes a durable change, the decision and the change commit in **one**
  transaction signed for the caller's org. An example is `ah login share`,
  which writes an `executor_team_authorizations` row. The chain lock is that
  transaction's first statement. The policy read pins the recorded
  `policy_version` and `access_epoch`, and the ownership and membership checks
  follow. Then the grant and the allow row are written, and the two commit or
  roll back together. A deny is appended and committed in the same
  transaction, before the refusal is returned. A grant never exists without its
  allow row, and an allow row never exists without its grant.

##### Open decision: where `access_epoch` lives

**Status: open. It needs an owner decision; the specs and the code disagree.**

The specs put the epoch on the **principal**:

- The Enterprise Control Plane's keystone is `principal_entitlement.access_epoch`,
  one per `(tenant, principal)`
  ([Enterprise-Control-Plane.md §1.2](../platform/specs/Enterprise-Control-Plane.md#12-principal_entitlement--the-keystone-access_epoch)).
- The SCIM deprovisioning barrier advances it in the same transaction that
  suspends the membership
  ([§2.1](../platform/specs/Enterprise-Control-Plane.md#21-deprovisioning-as-a-synchronous-entitlement-barrier)).
- Tokens and grants bind `(tenant_id, principal_id, access_epoch)` and must
  match exactly.
- This section says the decision log pins "the tenant's membership/permission
  generation, bumped when a user's roles change or they are removed from the
  org". The release gate expects a user removed at epoch `e` to be denied at
  `e+1`.

The product code does something else:

- It stores **one epoch per org** in `org_executor_policies.access_epoch`.
- The only writers are `OrgExecutorPolicyStore::set_self_enroll_allowed`, which
  bumps the epoch on a policy change, and `bump_access_epoch`.
- **Neither has a production caller.** Hosted, the request login could not
  run them anyway: it holds SELECT only.
- `principal_entitlement` does not exist in either repository.

So every decision today pins epoch 0, or whatever an operator wrote by hand.
Removing a user or changing their roles advances nothing, so the epoch
revokes nothing. The same-tenant "denied at `e+1`" gate cannot be met.

Options:

1. **Adopt the principal epoch.** Implement `principal_entitlement` and its
   SCIM and admin barrier in the platform. Executor decisions and grants then
   pin the acting principal's epoch, and `org_executor_policies.access_epoch`
   is dropped or renamed. This matches the ECP design. It needs the platform
   work first, and a per-principal read on every executor decision.
2. **Keep a per-org epoch, and write it.** Every membership removal and role
   change in the org bumps `org_executor_policies.access_epoch` in the same
   transaction, as does every policy change. Hosted, that needs a write
   principal: either a request UPDATE on the epoch column inside the admin's
   signed transaction, or a worker path. It is coarser than the ECP design:
   one user's removal invalidates every principal's pinned decisions and
   grants in the org. It also leaves two epochs to reconcile once ECP ships.
3. **Both, with distinct names.** An org `policy_epoch` for policy changes,
   plus the principal `access_epoch` for membership. The decision log pins
   both, which is a new append-only migration.

Until the decision is made, the recorded `access_epoch` is informational
only. No verification may count on it as a revocation mechanism.

### 3.7 Ephemeral cloud-VM enrollment (one-shot bootstrap token)

The §3.5 IdentityProvider model assumes the executor is a long-lived
host that can run `spire-agent` and obtain SVIDs via a stable node
attestor (cloud IID, `x509pop`, or k8s). **Ephemeral cloud VMs**
spawned per session by a Cloud-VM-Adapter (AWS/GCP/Azure/Oracle/
Hetzner/OVH/DigitalOcean, KubeVirt, Nomad, OpenStack) and **local
Tart/Lima/QEMU/UTM VMs** spawned by a developer's `ah` daemon
follow a slightly different path: the per-VM identity is bootstrapped
**at first boot** from a payload injected via the cloud's first-boot
configuration channel (cloud-init user-data, virtio-fs share,
NoCloud ISO, KubeVirt secret, fw_cfg blob).

The end state is the same — an X.509 SVID in the VM's local SPIRE
Workload API socket (or file-IDP path on macOS) — but the path to
that SVID has to be image-recipe-friendly: **no long-lived secret
may exist in the image content**, since public cloud images are
shared artifacts.

Two enrollment methods are supported:

1. **`jwt_token`** — universal fallback. The server mints a
   single-use, narrow-expiry (≤ 15 min) JWT scoped to a specific VM
   id, tenant, and project. The provisioner embeds the token in the
   VM's first-boot configuration. At first boot the in-VM
   enrollment-daemon's startup Phase-2 redemption of the staged `bootstrap.json` (per Cloud-VM-Bootstrap-Wire.md §9)
   redeems it at `POST {server_url}/api/v1/executors/enroll`. The
   server returns an X.509 SVID + trust bundle (directly or via
   SPIRE workload registration) and records the token's `jti` to
   prevent replay.

   Hosted operators revoke a connected BYO identity with
   `POST /api/v1/executors/{executor_id}/revoke`. The route requires the
   current tenant's `executor.admin`/`ManageExecutors` grant and atomically
   marks every still-active SVID for that `(tenant, executor_id)` pair revoked.
   Revoked identities are immediately excluded from placement, a connection
   that presented one is closed at the gateway's next check of it (at most
   5 s later, and before anything more is delivered on it; §3.1.1), and the
   issuance check refuses them on every later QUIC connect.

   **Renewal.** An enrolled executor renews its SVID with
   `method = "svid_renewal"` on the same endpoint. The proof is
   `{ "cert_pem", "org_id", "signed_at", "signature" }`: the current leaf,
   its organization, a Unix time within 5 minutes of the server's, and an
   ECDSA P-256 signature with the current key over
   `agent-harbor/executor-svid-renewal/v1 ‖ serial ‖ org_id ‖ signed_at`
   (`ah_executor_control_proto::svid_renewal`). The server checks that the
   leaf chains to its CA, that the signature verifies with the leaf's key,
   and, in a transaction signed for `org_id`, that the serial is an active
   issuance of that organization for the leaf's SPIFFE id. It spends the
   proof once, in the store that makes bootstrap tokens single-use. What it
   spends is the signed statement, not the signature bytes: an ECDSA
   signature is malleable (`(r, n - s)` verifies wherever `(r, s)` does), so
   a key on the signature would let one observed proof renew twice, and an
   executor makes one renewal per signing second. It then issues a new leaf
   for the same SPIFFE id with the same scope: organization, team, owner and
   session (`rotate_svid_by_serial`). A session-scoped identity is renewed
   only while its session is live. Renewal and revocation serialize per
   identity: the renewal takes the executor's issuance lock (and its
   session's, for a session-scoped identity) and re-reads the row under it,
   and every revocation of the executor, the presence reaper's included, and
   a session's teardown take the same lock
   (`IssuedSvidStore::lock_identity_on`, `lock_session_on`). A renewal that
   waited for a revocation is refused, and a revocation that waited for a
   renewal revokes the renewed serial too, so no renewal outlives a
   revocation. The old serial stays valid until it expires, so a connection
   that presented it keeps working; the executor rebinds it to the new serial
   (§3.1.1). An **expired** serial is renewed when it is unrevoked and is the
   identity's newest issuance, so an executor that stayed disconnected past
   its SVID's lifetime renews on reconnect instead of re-enrolling
   ([Identity-Lifetimes.md](Identity-Lifetimes.md) §2). An expired serial
   that a later issuance superseded renews nothing, so an old key cannot mint
   a new identity. A revoked, unknown or foreign serial, an expired
   superseded one, a certificate not yet valid, a bad signature, a stale time
   and a replayed proof are refused with `401 renewal_refused`.
   A key held by a TPM or KMS (K3) changes only who signs; the proof stays
   the same.

2. **`iid_*` / cloud-native node attestation** — preferred where
   available. The in-VM enroller fetches the cloud's native
   instance identity document (AWS IMDSv2, GCP metadata identity
   token, Azure managed identity, OCI instance principal,
   Kubernetes projected ServiceAccount token, Nomad workload
   identity token) and posts it as the auth proof. The server
   validates against the cloud's signing keys. Removes the JWT
   from the trust path entirely.

**Binding the IID to the AH-provisioned VM (not just the cloud
account).** Validating an instance-identity document against the
cloud's signing keys proves only that the caller is _some_ VM in the
cloud account — every VM in that account (including one an attacker
spun up) presents an equally-valid IID. Enrollment via any `iid_*`
method (and the `k8s_projected_token` / `nomad_workload_identity`
variants) MUST therefore additionally match the presented instance
against the daemon's durable `vm_lifecycle` row
([Cloud-VM-Adapter-Protocol.md §3.2.4](Cloud-VM-Adapter-Protocol.md#324-crash-safe-lifecycle-idempotency-canonical-tags-and-the-vm_lifecycle-state-machine))
before issuing an SVID:

1. The IID's cloud instance-id MUST equal the `vm_id` /
   `cloud_resource_uri` recorded on an AH-provisioned row in state
   `cloud_seen`/`enrolling`.
2. The row's `ah_owner_nonce` MUST match the nonce AH stamped at
   provision (proof AH created _this specific_ VM), and the row's
   `tenant_id`/`session_id`/principal MUST match the enrollment's
   expected `ExecutionPrincipalContext` (epoch-checked per
   [Cloud-VM-Bootstrap-Wire.md §11](Cloud-VM-Bootstrap-Wire.md#11-execution-principal-context-and-epoch-threading)).
3. The registration is **single-use**: the server consumes it
   atomically (the row transitions `enrolling → ready`), so a second
   VM replaying the same instance-id — or the same VM re-enrolling
   after a clone — is rejected `enrollment_already_consumed`. The
   `jwt_token` method's `jti` store gives the same single-use property;
   the `iid_*` methods bind to the row + nonce instead of a token `jti`.

An IID that validates against the cloud but matches no live
`cloud_seen`/`enrolling` row (or matches a row whose nonce/principal
differs) is refused — a foreign VM in the same account cannot enroll.

Adapters declare which methods their images accept in
`capabilities.bootstrap_enrollment_methods` (per
[Cloud-VM-Adapter-Protocol.md §4.1](Cloud-VM-Adapter-Protocol.md#41-boolean--enum-capability-bits))
and the daemon picks the most preferred method the adapter supports.

The full payload shape, per-cloud wire mapping (which API field
carries the bootstrap, what size limits apply, what canonical
in-guest path the bootstrap script reads from), the
payload-too-large fallback (second-stage pickup with a short-lived
fetch token), and the IMDS-leak guards are all normative in
[Cloud-VM-Bootstrap-Wire.md](Cloud-VM-Bootstrap-Wire.md).

The bootstrap script and the long-lived enrollment-agent daemon have
disjoint responsibilities and a single handoff point; see
[Cloud-VM-Bootstrap-Wire.md §9](Cloud-VM-Bootstrap-Wire.md#9-bootstrap-lifecycle-and-handoff-to-the-enrollment-agent-daemon)
for the lifecycle table.

### 3.8 Managed-agent-sandbox attach (third executor class)

The §3.5 SPIFFE model and the §3.7 ephemeral-VM model both assume
AH controls the executor's provisioning step — either via a
long-lived enrollment ceremony (§3.5) or via a per-VM first-boot
bootstrap (§3.7).

**Managed agent sandboxes** (Codex Cloud, Antigravity Remote Agents, GitHub
Coding Agent, Claude.ai Code's hosted sandbox, Cursor's hosted
agents) do not give AH that control. The third-party provider owns
the VM, owns its lifecycle, and runs the agent process inside it;
AH can only persuade the agent (via the user's task prompt) to run
an `ah agent inject-into-parent` command that hot-attaches instrumentation
to the running agent process.

The identity model is correspondingly different: a long-lived,
per-user **attach token** stored in the sandbox's persistent cached
environment plays the role the per-VM SVID plays for §3.7 executors.
The `IdentityProvider` interface (§3.5) accepts this as a fifth
built-in provider; the QUIC connection it authorizes uses bearer-
token auth instead of mTLS-with-SVID, with the recording-coverage
limitations the model implies.

The full design — Stage-A persistent setup, Stage-B per-task
injection mechanism, Stage-C teardown, server endpoints, per-provider
templates, and recording-coverage caveats — lives in
[Managed-Agent-Sandbox-Executor.md](Managed-Agent-Sandbox-Executor.md).

<a id="39-enrollment-agent-daemon-as-per-executor-server-multiplexer"></a>

### 3.9 Enrollment-agent daemon as per-host multiplexer

The enrollment-agent daemon is **one process per executor host**, not
one per session and not one per server. Per §2.2 it multiplexes **all**
of the host's enrollments: the single process holds **N parallel
per-enrollment connection loops** — one per `(this executor, remote-server)`
enrollment — each with its own SVID, IdentityProvider context, and outbound
QUIC connection, but sharing one systemd unit, one state directory, one set
of local IPC sockets, and one router. Adding a server (the unattended `ah login`)
adds a connection loop inside the running daemon; it does **not** spawn a
second daemon process. The daemon mediates between the local agent processes
on the host and whichever enrollment each targets (via the record's
`enrollment` selector, §2.2):

```
┌──────────────────────────── executor (host or VM) ──────────────────────────┐
│                                                                             │
│  ah agent start (session 1, --enrollment prod)    ─┐                        │
│  ah agent start (session 2, --enrollment prod)    ─┼─→ UNIX socket           │
│  codex CLI      (sess 3, AH_ENROLLMENT=staging)   ─┘   (task_manager_sock)   │
│                                       │               + notification_socket  │
│                                       ▼                                     │
│                     ┌───────────────────────────────────┐                   │
│                     │  enrollment-agent daemon (ONE per host)               │
│                     │  router picks the connection loop by `enrollment`     │
│                     │  ┌───────────── loop: prod ─────────────┐             │
│                     │  │ SVID_prod · QUIC conn · AHR batcher  │───────┐     │
│                     │  └───────────────────────────────────────┘       │     │
│                     │  ┌──────────── loop: staging ───────────┐        │     │
│                     │  │ SVID_stg · QUIC conn · AHR batcher   │──────┐ │     │
│                     │  └───────────────────────────────────────┘     │ │     │
│                     └─────────────────────────────────────────────────┼─┼───┘
└───────────────────────────────────────────────────────────────────────┼─┼───┘
                                                                        │ │
                          one egress QUIC connection per enrollment,    │ │
                          mTLS-authenticated, multiplexed per §4        ▼ ▼
                                  ┌──────────────────┐   ┌───────────────────────┐
                                  │ ah serve (prod)  │   │ ah serve (staging)    │
                                  └──────────────────┘   └───────────────────────┘
```

The per-host multiplexer yields several properties the per-session (and the
one-process-per-server) alternatives would not:

- **One identity per enrollment, all in one process.** Each enrollment's SVID
  and key material live in a single host daemon, not N daemons and not N
  per-session copies; the daemon enforces strict per-enrollment isolation
  (§2.2) so a compromised SVID for one enrollment cannot reach another's
  connection or state. Compromise blast radius and SVID-rotation signaling
  scale with enrollment count, not session count.
- **One QUIC connection per enrollment.** Session multiplexing is at the
  stream layer (per §4.1), not the connection layer; per-session setup latency
  is zero after the first session on that enrollment lands.
- **Cross-session batching of AHR records.** Each enrollment's outbound
  batcher coalesces frames from multiple sessions, dedups repeated metadata,
  and applies a single backpressure policy.
- **Survives session crashes.** If a local `ah agent start` session
  crashes, the daemon's on-disk buffer for that session's
  unacknowledged AHR records remains; the next reconnect replays
  from the last acknowledged offset (per
  [Auto-Daemonization.md §AHR streaming upstream](Auto-Daemonization.md#ahr-streaming-upstream)).
- **One presence-tracking subject per enrollment.** Each server tracks one
  heartbeat stream for this executor over that enrollment's connection;
  per-session liveness comes from each session's own status events on the same
  connection. The presence state machine in §6.7.1 is per-executor (per
  enrollment), not per-session.

A legacy **one-process-per-server** layout is retained only as a
compatibility mode for hosts that cannot run the multiplexing daemon; when
used it MUST give each process a **distinct state directory and IPC socket
set** and accepts the weaker failure semantics (N units to monitor, N logs,
no cross-enrollment batching). It is not the default and new deployments use
the single host daemon.

The UNIX-socket protocol between local processes and the daemon is
the same one Auto-Daemonization already specifies (`task_manager_sock`

- `notification_socket`); no new local IPC is introduced for the
  remote-server case. The daemon is the only component that knows about
  QUIC, mTLS, SVIDs, or any of the
  [REST-Service/API.md §"The enrollment channel"](REST-Service/API.md#the-enrollment-channel-server--executor)
  machinery — local processes remain transport-naive.

For **pull RPCs** (server-initiated reads of executor-resident data
like `GetSessionDiff`, `ReadBranchFile`) the daemon dispatches the
incoming RPC to the right local service: the AgentHarborFS branch service
for branch ops, the recorder for live-tail streams, the running
session process for live status. Local services expose narrow
in-process handlers that the daemon's RPC dispatcher invokes; they
never need to think about the QUIC wire.

For an ephemeral managed VM/devcontainer, successful live routing is only the
first half of the lifecycle. When its session reaches a terminal state, the
server uses the same pull-RPC client to capture a bounded final session diff,
changed-file metadata and bodies, and per-file diffs into tenant-scoped durable
host storage before runtime teardown. It then removes both the canonical child
route and only those parent recording aliases still bound to that exact
executor child. REST and `ah session` inspection resolve those durable aliases
after teardown and after server restart; a dead in-memory executor route is not
a persistence mechanism. The same capture boundary applies when `stop` or
`delete` initiates teardown. Rebinding a parent invalidates its previous durable
alias, and an older completion cannot delete a newer binding. Capture errors
fail closed and are observable, but cannot prevent VM/container teardown after
the bounded executor-RPC attempt finishes. Once validated publication begins,
the server awaits its bounded filesystem operation so cancellation cannot leave
a writer publishing after route cleanup. A failed fresh capture leaves
unreadable reservation markers; a failed retry for the same canonical child
retains its last fully validated bundle. The bundle follows session retention
and is reclaimed after its last canonical/parent alias is deleted; the next
store mutation also sweeps temporary and unreferenced bundle files left by an
interrupted publication.

A devcontainer started for a session fork is such an ephemeral executor
([Devcontainer-Forking.md](Devcontainer-Forking.md)).

This durability boundary is intentionally per alias, not a transactional
multi-alias commit: a crash can expose the completed canonical alias before its
parent aliases are published. Fresh failed-capture reservation markers have no
TTL, and temporary/unreferenced bundle reclamation runs on a later store
mutation rather than at startup or in a background retention task. Operators
that require bounded recovery without subsequent session mutations must add an
external cleanup trigger or a future startup/background reconciler.

### 3.6 Credential scope (executor enrollment only)

All "credentials" in this spec refer to **executor enrollment mTLS identity
materials** used between the enrollment-daemon (`ah server enrollment-agent`) and `ah server start` (SPIFFE X.509 SVIDs or
equivalent PKI certs delivered by the IdentityProvider layer in §3.5). This
work explicitly **does not** touch third-party agent credentials (Codex, Claude
Code, or similar LLM service credentials). Those credentials are tracked in
separate specs and handled by the `crates/ah-agents` stack, which is **out of
scope** for executor enrollment work.

References:

- Enrollment identity spec: [Executor-Enrollment.md §3.5](Executor-Enrollment.md)
- LLM agent credentials: [docs/archive/milestone-status/MVP.md](../docs/archive/milestone-status/MVP.md),
  [specs/3rd-Party-Agents/Codex.md](3rd-Party-Agents/Codex.md),
  [specs/3rd-Party-Agents/Claude-Code.md](3rd-Party-Agents/Claude-Code.md)
- Key source files: `crates/ah-identity-provider/src/lib.rs`,
  `crates/ah-cli/src/agent/enroll.rs`, `crates/ah-connectivity/src/lib.rs`

---

## 4) Transport Layer (Executor ↔ Server)

### 4.1 QUIC session

- The agent dials `quic://<server>:443` using **`quinn`**. The `quinn` endpoint is configured with **`rustls`** tied to SPIFFE‑delivered certs/roots.
- One QUIC connection per executor; **streams** for:
  1. **Control** (hello/heartbeat, resource reports, liveness)
  2. **RPC** (bidirectional request/response, server‑initiated)
  3. **TCP proxy streams** (for SSH and any future port proxy)

### 4.2 Stream contracts

- **Control:**
  - `Hello{ executor_id, version, resources, labels }`
  - Periodic `Heartbeat{ running, load, free_slots }`
  - `Goodbye{ reason }`

- **OpenTcp:**
  - Server → Agent: `OpenTcp{ dst: 127.0.0.1:22, reason: "ssh" }`
  - Agent connects to its local `sshd`, replies `OpenTcpOk{}` or `OpenTcpErr{ code }`, then both sides **pump bytes** until EOF.

- **RPC:** custom framed messages (see §6).

#### 4.2.1 Hello refusals and their close codes

<!-- cspell:ignore HRCS HRRD HRNH HRID HRIM HRTN HRGH HRGU -->

The gateway answers an executor's `Hello` with a `HelloAck`. When it refuses
the `Hello`, it also **closes the QUIC connection** with an application error
code that names the refusal and a short, fixed reason phrase
([RFC 9000 §10.2.3, §20.2](https://www.rfc-editor.org/rfc/rfc9000.html#section-20.2);
`access_point::refuse_hello`). A refused connection used to be dropped instead,
which closed it with code 0 and no reason whatever the cause. An executor that
failed its handshake over and over could then not say which refusal it was
meeting.

Ordering: when a refusal has a `HelloAck{authorized: false}` to send, the
gateway sends it, finishes the stream, and waits up to 2 s for the executor to
acknowledge it. Only then does it close the connection. The executor reads the
`HelloAck` first and the close second.

Each code is four ASCII bytes read big-endian, the convention the SVID close
code set. The `Hello` refusals share the `HR` ("Hello refused") prefix. The
codes and reasons are defined once, in
`ah_connectivity::control_messages::HelloRefusal`. The reasons never carry a
tenant, a serial or anything else the executor did not send itself.

| Code (hex)   | ASCII  | Name                                      | `HelloAck` sent | Reason phrase                                         | Retried          |
| ------------ | ------ | ----------------------------------------- | --------------- | ----------------------------------------------------- | ---------------- |
| `0x48524353` | `HRCS` | `hello_refused_no_control_stream`         | no              | `hello refused: control stream not opened`            | yes              |
| `0x48525244` | `HRRD` | `hello_refused_unreadable`                | no              | `hello refused: unreadable control message`           | backing off      |
| `0x48524e48` | `HRNH` | `hello_refused_not_hello`                 | no              | `hello refused: first control message is not a Hello` | backing off      |
| `0x48524944` | `HRID` | `hello_refused_identity_unreadable`       | no              | `hello refused: no executor identity in the SVID`     | backing off      |
| `0x4852494d` | `HRIM` | `hello_refused_impersonation`             | yes             | `hello refused: executor id does not match the SVID`  | backing off      |
| `0x53564944` | `SVID` | `svid_not_active`                         | yes             | `executor SVID is unknown, expired, or revoked`       | re-mint (§2.4.1) |
| `0x4852544e` | `HRTN` | `hello_refused_tenant_mismatch`           | yes             | `hello refused: tenant mismatch`                      | backing off      |
| `0x48524748` | `HRGH` | `hello_refused_gateway_claim_held`        | yes             | `hello refused: executor is owned by another gateway` | yes              |
| `0x48524755` | `HRGU` | `hello_refused_gateway_claim_unavailable` | yes             | `hello refused: gateway ownership is unavailable`     | yes              |

`SVID` is also the code a gateway closes a **live** connection with once the
SVID it answers for stops being active (§3.1.1, "A live connection follows its
SVID"). Its reason is the `HELLO_ACK_SVID_NOT_ACTIVE` marker, so both closes say
the same thing about the identity.

What the executor does with them (`enrollment_pool`):

- **Reporting.** The handshake failure recorded as the enrollment's
  `last_error` (`ah login status`) and logged carries the `HelloAck` message
  followed by the close, with a known code named, for example
  `HelloAck rejected enrollment: tenant validation failed: …: quic application_closed code=0x4852544e (hello_refused_tenant_mismatch) reason="hello refused: tenant mismatch"`.
  After a refusing `HelloAck`, the executor waits up to 2 s for the close that
  names it.
- **Retrying.** "Backing off" marks a refusal that every retry with the same
  identity and the same `Hello` meets again (`HelloRefusal::is_persistent`).
  Consecutive refusals of that kind walk the §6.7.1 reconnect schedule to its
  60 s cap, as a connect that keeps failing does. A configuration reload still
  wakes the wait early. "Yes" means a refusal about the attempt: the executor
  reconnects at the schedule's first step, because another replica, an expired
  lease or a recovered database can admit it.
- **Re-minting.** `svid_not_active` takes the §2.4.1 revocation recovery when
  the executor reads the `HelloAck` marker. If it sees only the close, it
  treats the close as a failed handshake and retries. The next attempt renews
  an SVID that merely expired (§3.1.1) before it reconnects.

### 4.3 Fallback plan (future)

If UDP/QUIC is blocked, provide an alternate TCP transport (e.g., TLS + HTTP/2 with a stream multiplexer). Same control/RPC semantics over a different carrier.

---

## 5) Edge Ingress on :443 (Client ↔ Server)

### 5.1 HTTP CONNECT tunnel for native SSH

- **Flow:**
  1. Client issues `CONNECT w-123.internal:22` to `https://ap.example.com:443` with `Proxy-Authorization: Bearer <token>`.
  2. aw‑serve authenticates+authorizes, resolves `w-123` → the live QUIC connection.
  3. aw‑serve opens a **QUIC bidirectional stream** to the executor and sends `OpenTcp{127.0.0.1:22}`.
  4. After `200 Connection Established`, aw‑serve **blindly pipes bytes** between client and executor's `sshd`.

- **Client config examples** (no custom binaries required):
  - _OpenBSD `nc`_

    ```
    Host w-*
      HostName %h
      Port 22
      ProxyCommand nc -x ap.example.com:443 -X connect %h %p
      HostKeyAlias %h
    ```

  - _socat_

    ```
    Host w-*
      HostName %h
      Port 22
      ProxyCommand socat - "PROXY:ap.example.com:%h:%p,proxyport=443"
      HostKeyAlias %h
    ```

- **Server implementation:** an `axum`/`hyper` handler for CONNECT that:
  - validates the Bearer token and the `executor.ssh` permission (§3.4.1)
    against current DB membership, logging the decision to `policy_decision_log`;
  - opens a QUIC stream to the executor;
  - `tokio::io::copy_bidirectional(client_tcp, quic_stream)`.

- **Host keys:** Clients verify the **executors'** `sshd` host key. We set `HostKeyAlias %h` so known_hosts entries are per‑executor (stable).

### 5.2 Browser terminal over WebSocket

- **Why:** Browsers can’t open raw TCP, so we terminate SSH at the server and expose a PTY stream to the browser.
- **Flow:**
  - Browser connects `wss://ap.example.com/ssh/w-123` (JWT in header/cookie).
  - aw‑serve creates an SSH **client session** to the executor (via QUIC `OpenTcp` to local `sshd`), requests a PTY + shell, then bridges WS ⇄ SSH channel.
  - Frontend uses **xterm.js** for display and keyboard handling.

- **Trade‑off:** SSH is **not end‑to‑end** to the executor from the browser (it terminates at aw‑serve). For human convenience this is standard practice.

### 5.3 Browser terminal with WebTransport

- Possible evolution using HTTP/3/WebTransport for better stream control. Still server‑terminated SSH unless we ship a browser‑side SSH implementation (out of scope).

---

## 6) Control Plane & RPC

### 6.1 Framework choice

Use quic-rpc as the primary RPC framework over our existing quinn connection. It maps cleanly to our transport model: one executor maintains a single QUIC connection to the server; each RPC is a separate QUIC stream. This gives us natural isolation and backpressure per call, avoids head‑of‑line blocking, and keeps cancellation semantics simple (drop the stream = cancel the call).

### 6.2 QUIC ↔ RPC mapping

- **Connection:** one QUIC connection per executor (mutually authenticated with SPIFFE SVIDs).
- **Streams:**
  - **Control:** long‑lived unidirectional stream (hello/heartbeat/config).
  - **RPC:** **one bi‑stream per request** created by the server when it invokes a method on an executor (e.g., `LaunchSession`).
  - **Tunnels:** separate bi‑streams for OpenTcp/SSH sessions.
- **Flow control:** QUIC stream‑level flow control provides natural backpressure. If an executor is saturated, new RPC streams will queue at the server until the peer credits more window.
- **Cancellation:** callers drop the stream handle; the callee observes EOF and aborts work if safe.

### 6.3 Service definition pattern

Expose a single `ExecutorControl` service over `quic-rpc`. All payloads derive `Serialize`/`Deserialize` and encode as CBOR by default (JSON available for debugging). Every request carries:

- `request_id` (ULID, optional): lets the scheduler safely retry idempotent calls.
- `trace` block: OpenTelemetry trace/span context propagated end-to-end.
- `authz_context`: entitlements already validated by the server daemon (tenant, project, RBAC role) so the executor can perform fine-grained policy checks locally.

#### LaunchSession (server → executor)

Launch an agent coding session. This is the RPC behind `ah task …` and the REST `POST /api/v1/tasks` flow.

| Field             | Type                      | Source               |
| ----------------- | ------------------------- | -------------------- |
| `session_id`      | ULID                      | ah-serve scheduler   |
| `tenant_id`       | String                    | REST request         |
| `project_id`      | Option<String>            | REST request         |
| `controller_role` | `Leader \| Follower`      | Fleet planner        |
| `submitted_at`    | RFC3339 timestamp         | Scheduler            |
| `spec`            | `SessionSpec` (see below) | Aggregated           |
| `io`              | `IoRouting`               | CLI defaults + flags |
| `deadlines`       | `SessionDeadlines`        | Policy engine        |
| `restart`         | `RestartPolicy`           | Policy engine        |
| `stream_tokens`   | map<`channel`, `token`>   | Event service        |

Notes:

- `session_id`: Stable identifier reused across CLIs, REST, and telemetry.
- `tenant_id`: Optional multi-tenant routing key.
- `project_id`: Enables project-level quota and RBAC.
- `controller_role`: Followers mirror the leader's workspace; leader receives orchestration duties.
- `submitted_at`: For SLA/timeout accounting.
- `spec`: Canonical description of prompt, runtime, workspace, agent, network, and task-scoped secrets.
- `io`: Declares where stdout/stderr/events flow (logs, SSE, websocket, file sinks).
- `deadlines`: Contains hard (`absolute_stop`) and soft (`checkpoint_after`) cut-offs.
- `restart`: Governs auto-retry for transient executor failures.
- `stream_tokens`: Bearer tokens the executor uses to publish timeline/log events back to ah-serve.
  Implemented for the recording channel of a session placed on a
  daemon-enrolled executor: the executor requests the token itself, over its
  SVID-authenticated connection, when the run starts and again when the hub
  refuses an expired one, rather than receiving it in the launch payload, so no
  durable command or launch request carries it. It is scoped to the recording
  append/finalize routes of that one session and to the executor it was issued
  to (Self-Hosted-Fleet.md §3.5, "The executor's recording credential").

`SessionSpec` consolidates everything the task spawner needs in one structure:

Note: `SessionSpec` does **not** include executor enrollment mTLS materials or
third-party agent credentials (Codex/Claude Code).

| Field       | Type                | Description                                                                                                                                                                                                             |
| ----------- | ------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `prompt`    | `PromptSpec`        | Final prompt text + attachments as resolved by the CLI (includes rendered templates and merge markers).                                                                                                                 |
| `agent`     | `AgentSpec`         | Agent name/version plus settings schema reference (direct mirror of REST `agent` block).                                                                                                                                |
| `runtime`   | `RuntimeSpec`       | Runtime kind (`devcontainer`, `vm`, `bare`), image/digest, entrypoint, working directory, shell, and runtime-specific options (devcontainer name, Nix profile, Lima VM ID, etc.).                                       |
| `workspace` | `WorkspaceSpec`     | Snapshot identifier, mount path, writable overlay semantics, git metadata, and optional `followerSeeds` for multi-host sync.                                                                                            |
| `resources` | `ResourceRequest`   | CPU (millicores), memory bytes, ephemeral-storage bytes, GPU requirements (count, vendor, min VRAM), and optional network bandwidth floor; matches the REST `runtime.resources` shape and Nomad/Kubernetes conventions. |
| `env`       | map<String, String> | Merged environment variables (user-provided, policy defaults, secrets references). Secrets are wrapped in `SecretRef` to avoid cleartext exposure.                                                                      |
| `mounts`    | `[MountSpec]`       | Additional bind mounts (host → container/session path) with read/write flags.                                                                                                                                           |
| `net`       | `NetworkPolicy`     | Outbound allowlists, SOCKS/CONNECT relay settings, required inbound listeners.                                                                                                                                          |
| `hooks`     | `LifecycleHooks`    | Commands the executor must run before/after launching the agent (provision devcontainer, seed datasets, etc.).                                                                                                          |
| `recording` | `RecordingPolicy`   | Controls terminal/session capture (scope, retention, redaction configuration).                                                                                                                                          |
| `artifacts` | `ArtifactPolicy`    | Directories to persist back to storage and retention rules.                                                                                                                                                             |

Response:

| Field                 | Type                  | Notes                                                                                                             |
| --------------------- | --------------------- | ----------------------------------------------------------------------------------------------------------------- |
| `accepted`            | bool                  | `false` means executor rejected the launch (no resources, policy violation). Scheduler will reschedule elsewhere. |
| `executor_session_id` | Option<String>        | Executor-local handle used in subsequent RPCs/logging.                                                            |
| `error`               | Option<`LaunchError`> | Populated when `accepted=false`; includes machine-readable `code` and human-readable `message`.                   |

#### PauseSession / ResumeSession

Back interactive pause/resume flows (`ah session pause|resume`, REST `/pause` `/resume`). Requests include:

- `session_id`
- `mode` (`checkpoint` vs `suspend`): `checkpoint` tells the executor to flush workspace/cache before pausing; `suspend` only freezes processes.
- `deadline` (optional): guardrail for how long the operation may take.

Responses acknowledge with `{ acknowledged: bool, error?: ControlError }`. Executors emit progress via timeline events so the UI can mirror status transitions.

#### StopSession

Gracefully wrap up (`ah session stop`, REST `/stop`). Request carries `session_id`, `reason`, `deadline`, and a `final_snapshot` directive (take/skip snapshot, artifact policy override). Response mirrors `PauseSession`.

#### CancelSession

Force termination (`ah session cancel`, REST `DELETE /sessions/{id}`). Includes `cancellation_mode` (`SIGTERM`, `SIGKILL`, `reboot`) so policies can escalate if soft termination fails.

#### DispatchProcess

Implements `ah session run <SESSION_ID> …`. Request contains command argv, environment delta, working directory, stdio routing, and execution policy (foreground, background, restart-on-exit). Response returns `pid`, `process_id` (stable handle), and a `log_token` for streaming output via the existing event transport.

#### ExecuteAgent: the assembled prompt (server → executor)

`ExecuteAgent` (`PullRpcRequest::ExecuteAgent` in
`crates/ah-executor-control-proto`) carries, for a session whose prompt the
server assembles ([Enabled-Practices.md → Prompt assembly](Enabled-Practices.md#prompt-assembly)),
the optional `prompt_snapshot`: the JSON prompt snapshot the server recorded
for the session. It is instruction text, never a credential. The executor
verifies it (its format, its delivery channel and the hash of its system
text) before anything runs and delivers it to the agent unchanged, as a local
launcher's `--prompt-snapshot` does: the system text on the agent's own
system-prompt channel (Claude Code's `--append-system-prompt` or
`--system-prompt`), or in front of the first user turn when the agent has none
(an external ACP agent behind `ah tui acp-client`), and the task fragments in
front of the first user turn. A snapshot it cannot verify or deliver (an
agent it cannot identify, a run with no first user turn to carry it) is
refused with `prompt_snapshot_refused` and nothing is launched; the gateway
treats the code as terminal. Only an executor that advertises
`sessions.prompt_snapshot` (§6.8) is sent one: an executor built before the
field would decode the request and drop the snapshot.

`ResumeAgent` carries the same optional `prompt_snapshot` when it resumes an
archived session whose source ran with an assembled prompt: the snapshot the
hub recorded for the continuation, a copy of its source's. The resumed
transcript already holds the source's first user turn and whatever rode it,
so the executor applies only the system text again, on the agent's own
system-prompt channel (Claude Code's `--append-system-prompt` or
`--system-prompt`); when the snapshot recorded such a channel and the agent
resumed in has none, the system text goes in front of the resumed turn. A
snapshot that does not verify, and one on a resume of a native session (which
the hub never recorded), are refused with `prompt_snapshot_refused` before
anything is downloaded or run.

#### ExecuteOperation / CancelOperation (server → executor)

Runs a durable task operation's pinned program — a `script` operation's
inline script or a `workflow` operation's registered command — on the
executor ([Graph-Workflows.md, Operation executions on an organization's executor](Graph-Workflows.md#operation-executions-on-an-organizations-executor)).
The request (`PullRpcRequest::ExecuteOperation` in
`crates/ah-executor-control-proto`) carries the host-assigned `session_id`;
the task id, operation id, key and attempt; the program (`script`: path,
interpreter, bytes and `sha256:` digest; `workflow`: command name, pinned
digest and request arguments); the JSON input; the working directory (the
task workspace on this executor); `timeout_seconds`; and the sandbox (type and
flags) the task's sessions run under. A script's request carries no
credential. A registered command's execution is given the SDK token bound to
its own operation (Graph-Workflows GW4, so a graph the command starts —
directly or through operations it creates, which inherit its nested-workflow
path — is bounded by the run that invoked it; the token carries the role its
operation was created under, creates sessions only as operations and
replaces no task graph or loop state,
[Graph Workflows, Workflow runs](Graph-Workflows.md#workflow-runs)):
the dispatching server mints it into
`credential_env` and the router seals it into the command's credential grant
like an `ExecuteAgent`'s credentials, so the durable command carries only
`credential_reference`, which the executor redeems over its own connection
when the run starts. The executor re-verifies the pin before anything runs —
script bytes against their digest, its own registration's program against
the pinned digest (`asset_mismatch` otherwise; an unregistered command is
`not_started`) — and runs the program contained, with an environment built
from nothing but the redeemed credential, as the server's own executor does. The response is `OperationExited` with the
outcome and the output tails. Like `ExecuteAgent` the request is
non-idempotent and recorded in the executor's command journal before the program starts, so a redelivery after
a crash is answered `OutcomeUnknown` and never runs it twice; the gateway
keeps its delivery claim alive while the call is in flight and dispatches it
without blocking other commands.

`CancelOperation { session_id }` stops that session's program (its outcome is
then `cancelled`) and is remembered, so an `ExecuteOperation` for a cancelled
session that arrives later runs nothing. It is idempotent and answered `Ack`.

Only an executor that advertises `operations.program` (§6.8) is sent either
request; an executor built before them does not advertise it and is never
placed an execution.

#### ResumeAgent (server → executor)

Runs an agent's own resume of a session on the executor, under
`ah agent record`, as the continuation the server placed there
([Fleet-Session-Archive.md §5](Fleet-Session-Archive.md#5-resume), "Executor
targeting"). The request (`PullRpcRequest::ResumeAgent(ResumeAgentRequest)` in
`crates/ah-executor-control-proto`) carries the continuation's host-assigned
`session_id`, the `agent` (`claude-code` or `codex`), the turn it takes
(`prompt`; the run is one non-interactive turn), an optional `cwd`, and what is
resumed, `source`: `archived` (FSA7) names the hub session whose `events.ahr`
the executor downloads with its recording-upload credential for the
continuation, which the hub admits for that one download only; `native`
(FSA7b, `native_session_id`) names a session already in the agent's own store
on the executor, resumed in place, and the request then names no `cwd`. It
never carries a credential. For an archived source the executor checks the
`cwd` (the request's, else the recording's) like an `ExecuteAgent` `cwd` and
decides the session's account the same way (§2.3.3), writes the native session
through the agent's `AgentSessionWriter`, runs the resume, and uploads the
continuation's recording. For a native source it finds the session's
transcript in the store its daemon's environment names, checks the working
directory the transcript records the same way, takes its own lease on the
session, refuses a session a live process owns, and runs the agent's own
resume there, following the transcript from its current length
([Fleet-Session-Archive.md §5](Fleet-Session-Archive.md#5-resume), "Native
session in place"). The response is `AgentResumed` (`ah agent record`'s exit code, the
native session id, the frames uploaded, the command's JSON result and the
output's tail, which are log data), or an error whose code is
`resume_agent_unavailable` (the agent is not on the executor's `PATH`),
`resume_source_refused` (the hub would not let the executor read the source),
`resume_source_unusable` (no conversation, no working directory, one that does
not exist there), `resume_unsupported` (the executor's sessions run as another
account, which this request does not yet support), `resume_source_not_found`
(a native session the store does not hold, naming its id),
`resume_source_in_use` (a native session a live process owns, naming the
evidence), `path_refused` or `session_identity_refused`; the gateway treats
each as terminal. Like
`ExecuteAgent` it is a launch: non-idempotent, recorded in the executor's
command journal before anything runs, its durable command identity the
placement's, so a redelivery answers the first run's result (or
`OutcomeUnknown`) and never runs the agent twice; the gateway dispatches it
without blocking other commands. Only an executor that advertises
`sessions.resume` (§6.8), `Available`, with the source's kind in its
`sources`, is sent one: the hub requires it when it places the
continuation, so an executor built before the request (which does not
advertise it and could not decode it), or one whose operator's manifest
withdraws it, is refused there with a `409` that names the executor and the
unmet capability, and nothing is placed.

#### EndSession (server → executor)

`PullRpcRequest::EndSession { session_id }` (Batch K2c-1, decision D8 of
§3.1.1) tells the executor a session has ended, so it releases what it holds
for it. Answered `Ack`; idempotent (a session the executor holds nothing for
is no error).

- **What "the session ended" means.** The server serves a placed session's
  post-run surfaces (its diff and file reads, review, recording seek, forks,
  every `Workspace` operation of §6.9) from its executor for as long as its
  placement row exists, whatever that placement's status: the row
  (`hosted_executor_assignments`) is the route
  (`executor_routing::DurableExecutorRouter`). The row is deleted with the
  session's own row (`ON DELETE CASCADE`), and nothing else deletes a session
  row (deleting a task leaves its sessions). So **a session ends when it is
  deleted**: `DELETE /api/v1/sessions/{id}`, which `DELETE /api/v1/tasks/{id}`
  fans out to. Its agent run ending does **not** end it: a placement that
  reaches `succeeded`, `failed` or `cancelled` (the run completed or failed,
  after its task-state merge-back; the dispatch timed out; the placement was
  withdrawn, fenced out or recovered as cancelled) still has its post-run
  surfaces served, and a stopped session (`POST …/stop`) is still
  addressable. Ending a guest at the end of its run is the option the owner
  rejected for D8. The cost is capacity: a finished session's guest keeps one
  of its host's guests (`enrollment.guest.max-guests`) until the session is
  deleted or its deadline passes, and a host at its maximum refuses new
  sessions (`guest_runtime_unavailable`) only while every one of its guests is
  still running its agent: since Batch K2c-2 a finished session's guest is
  suspended to disk when idle, or to make room, and resumed by the next call
  for its session, so it keeps its state without holding a live guest.
- **When the server sends it.** Deleting a session enqueues its `EndSession`
  in the delete's own transaction (`ah_local_db::SessionStore::delete`), before
  the row and its placement go, so the end is recorded exactly when the
  session goes and never for a delete that fails or rolls back (a `DELETE`
  whose cancellation fails leaves the session, and its guest, in place). On a
  hosted server that transaction is the organization's signed one, under
  forced row-level security. The reaper's deadline pass (D5) also enqueues it
  for every hosted session past its deadline (placed plus the maximum
  session lifetime), whether or not the session has a `session_instance`
  lease (Batch K2c-2: a session on a managed host has none).
- **Exactly once, durably.** The command id is derived from the session
  (`end-session:<session>`), so a second end is a no-op; it waits in the
  durable command queue for its executor (up to seven days) and is delivered
  over the executor's next connection, through any gateway, on the session's
  own shard.
- **Only to an executor that understands it.** The gateway does not deliver
  it to an executor whose inventory lacks `sessions.end` (§6.8), which is one
  built before it: the command completes without delivery rather than being
  retried into a dead letter. An empty inventory is not taken for one (an
  older connection's disconnect can clear the rows its successor's `Hello`
  wrote), so it is delivered to; an inventory that cannot be read is retried.
- **On the executor.** A guest-mode host destroys the session's guest (its VM,
  its disk, its key) and serves the session nothing more
  (`guest_session_not_found`). A host that runs its sessions itself releases
  the session's retained `ExecuteAgent` result and nothing on disk: the
  workspace, its snapshots and its recording are kept as before. A guest-mode
  host also destroys a guest past its deadline when no `EndSession` arrives
  (D5, the backstop); a guest whose destruction fails stays on its books, so a
  redelivered `EndSession` or the next deadline sweep tries again.

#### AttachSessionTerminal

Implements `ah session attach <SESSION_ID>` (and the WebUI terminal panel) for a
session running on **any** executor in the fleet. Unlike every other entry in
this catalog it is not a request/response call: it opens a **long-lived
bidirectional QUIC stream** that carries the session-socket follower protocol
(`crates/ah-passthrough-protocol`) verbatim in both directions, the same frames a
local follower exchanges over the recorder's UNIX session socket.

Request (server → executor, opening the stream):

| Field          | Type                    | Notes                                                                      |
| -------------- | ----------------------- | -------------------------------------------------------------------------- |
| `session_id`   | ULID                    | Session whose PTY is being attached.                                       |
| `execution_id` | Option\<String\>        | Which execution within the session; defaults to the session's live leader. |
| `mode`         | `ReadWrite \| ReadOnly` | Resolved server-side from `executor.attach_terminal` (§3.4.1).             |
| `backlog`      | `BacklogRequest`        | How much scrollback to replay before live frames (see below).              |
| `viewport`     | `{ cols, rows }`        | The attaching client's terminal size.                                      |

The executor answers `AttachOk { execution_id, cols, rows }` or
`AttachErr { code }` (`session_not_found`, `no_live_execution`,
`already_terminal`), and thereafter the stream is a byte-pipe for
`ServerToFollower` frames downstream and `FollowerToServer` frames upstream. A
`ReadOnly` attachment is enforced **on the executor**, not only at the edge: the
executor drops `Keystrokes` frames on a read-only stream rather than trusting
the server to have filtered them.

Semantics that make this behave like `tmux attach` rather than a log tail:

- **Backlog then live.** On attach the executor replays its cached frames as
  ordinary `PtyData`/`Resize` frames before subscribing the stream to the live
  broadcast, so the attaching terminal paints the current screen instead of
  starting blank. `BacklogRequest` selects `FromLastClear` (default — enough to
  reconstruct the visible screen), `Bytes(n)`, or `None`.
- **Detach is free.** Dropping the stream detaches; the agent keeps running and
  the executor keeps recording. There is no "the session died because you closed
  your laptop" failure mode, which is precisely the property that makes
  cross-machine attach usable over a flaky link.
- **Reattach is idempotent.** A later attach opens a fresh stream and replays
  backlog again. The session has no notion of "the" attached client.
- **Multiple concurrent attachments are allowed**, and each gets its own stream.
  PTY output fans out to all of them. Keystrokes from any read-write attachment
  are interleaved into the single PTY, exactly as tmux does with a shared
  window — this is a collaboration feature, not a race to be prevented.
- **Resize is negotiated, not commanded.** The PTY is sized to the
  **smallest** `cols`×`rows` across live attachments (tmux's rule), so no
  attached client sees a truncated screen. Each attachment is told the resulting
  size via a `Resize` frame; a detach recomputes and may grow the PTY back.
- **Idle attachments do not keep anything alive.** An attachment is not work:
  it does not reset the executor's idle-shutdown timer beyond the normal
  connection activity, and it never prevents a session from completing.

`AttachSessionTerminal` is the executor-side half of the client-facing
`WS /api/v1/sessions/{id}/terminal` endpoint
([REST-Service/API.md](REST-Service/API.md)). The server is a byte-pump between
the two after authorizing the verb; it does not parse or rewrite frames, which
keeps the protocol single-sourced in `ah-passthrough-protocol` and means a
future frame type needs no server change.

This catalog intentionally excludes direct filesystem RPCs. Workspace access happens via the SSH tunnel (`OpenTcp`) for POSIX tooling or through the artifact subsystem. HashiCorp Nomad follows the same pattern—out-of-band HTTP endpoints for file streaming rather than primary RPC methods—so we keep the control surface minimal and auditable.

Mapping summary:

| CLI / REST action                                  | RPC method              |
| -------------------------------------------------- | ----------------------- |
| `ah task …` / `POST /api/v1/tasks`                 | `LaunchSession`         |
| `ah session pause` / `POST /sessions/{id}/pause`   | `PauseSession`          |
| `ah session resume` / `POST /sessions/{id}/resume` | `ResumeSession`         |
| `ah session stop` / `POST /sessions/{id}/stop`     | `StopSession`           |
| `ah session cancel` / `DELETE /sessions/{id}`      | `CancelSession`         |
| `ah session run`                                   | `DispatchProcess`       |
| `ah session attach` / `WS /sessions/{id}/terminal` | `AttachSessionTerminal` |

### 6.4 Namespacing & lanes

Keep **control** traffic on its own stream (or a tiny control service) and invoke **task RPCs** on short‑lived, per‑call streams. If we need priority, we can maintain separate logical “lanes” (e.g., `control`, `task`, `bulk`) by opening them from distinct tasks/services and limiting concurrency per lane at the caller.

### 6.5 Idempotency, retries, and deadlines

- **Idempotency keys:** include `rpc_id` and `task_id` so an executor can de‑duplicate repeats after network loss. `rpc_id` is **not** an independent identifier: it is the executor-hop form of the one canonical mutation identity defined in [Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways) (`Idempotency-Key` → `control_command_id` → `command_id`/`operation_id` → `rpc_id`), derived deterministically from the client's root key so an end-to-end retry collapses to the same executor-side dedupe entry; `task_id` is the session/task scope.
- **Retries:** server may retry non‑started operations; executors should implement at‑least‑once semantics guarded by idempotency.
- **Deadlines:** include optional `deadline_ms` in request metadata; the callee should abort on expiry and close the stream.

### 6.6 Example RPC flow (server → executor)

1. Scheduler selects executor `R` based on the latest heartbeat inventory and opens a `LaunchSession` stream. `R` validates policy, provisions the workspace/runtime, and responds `{ accepted: true, executor_session_id: "session-123" }`.
2. CLI requests `ah session run …` → ah-serve opens `DispatchProcess` on `R` with the session handle. The executor returns `process_id` and starts streaming stdout/stderr back via the log channel referenced in the request.
3. User presses pause in the TUI → ah-serve issues `PauseSession { mode: checkpoint }`. Executor moves the agent into a quiescent state, emits `session.pausing`/`session.paused` timeline events, and acknowledges the RPC.
4. When the SLA window expires, the policy engine sends `StopSession { final_snapshot: { mode: take, label: "auto" } }`. Executor flushes artifacts, captures the snapshot, and acknowledges.
5. If the executor becomes unhealthy before the stop completes, ah-serve escalates with `CancelSession { cancellation_mode: SIGKILL }` and records the failure for rescheduling.

### 6.7 Scheduling hook

- Executor `Hello` includes rich static metadata:
  - `executor_id`, semantic version of ah-agent, build hash.
  - Host facts: OS name/version/build, kernel, architecture, virtualization hints, region/zone, tags/labels, supported runtimes, and SSH endpoint fingerprint.
  - `ResourceCapacity` block summarizing total allocatable resources: logical CPU cores, memory and swap bytes, storage bytes, and GPU inventory (vendor, model, driver version, VRAM). Align capacities with Kubernetes `capacity/allocatable` semantics so the scheduler can reason about overcommit in a familiar way.

- Periodic `Heartbeat` (default every 5 seconds) reports dynamic state:
  - `timestamp`.
  - `ResourceUsage`: cumulative CPU counters (busy and idle CPU time across all cores, the time all cores were saturated, and on Linux PSI `cpu some` and `io some` totals for the sessions' cgroup and for the host, and `cpu full` for a sessions' cgroup with a CPU quota) plus the 1-, 5- and 15-minute load averages where the OS has them, total and available memory and on macOS the system's memory-pressure level, swap use, the free and total space of the data roots, and GPU utilization per device (core % + memory). Nomad clients expose similar deltas; we mirror that model so scheduling heuristics like bin packing behave predictably. The executor reports counters and does not judge them; whether it has room is [Fleet-Capacity.md → Signal 1](Fleet-Capacity.md#signal-1-host-room)'s verdict, computed by the server over a window.
    - For each directory that holds Agent Harbor's working data, `ResourceUsage` also carries its kind (workspaces, branch clones, build caches, snapshots), the free and total space of its filesystem and, only while a filesystem has less than 100 GiB free, the directory's own size, so that the server can judge the disks and a disk-pressure message can say which kinds are largest and which of them cleanup can reclaim. For an executor whose `full` floor is above 100 GiB the message can name the kinds without sizes. The executor never sends the directory's path, a file name or file content. (approved by policy: design-principles.md § How Principles Are Used Across the Lifecycle (07d76dbe), principles council 2026-12-27, q-20261224T142716-5415e2)
  - `Sessions`: list of active `executor_session_id`, their states (`running`, `pausing`, `stopped`), and cumulative resource reservations.
  - `HealthChecks`: results of executor-local probes (SSH loopback, workspace mount availability, container runtime health). Each probe records `name`, `status`, `latency_ms`, and optional `details`.
  - `alerts`: optional array of warning strings for transient conditions (disk pressure, GPU ECC errors, etc.).

- What an executor reports of its swap, storage and GPUs: `ResourceCapacity` has the total swap space, the total size of the filesystem holding its first data root, and the GPUs that have memory of their own, read with `nvidia-smi` for NVIDIA and from the kernel driver's files for AMD. `ResourceUsage` has the swap space in use, the free and total space of each data root's filesystem, and the utilization and used memory of each GPU, in the inventory's order. An executor that cannot read one of these leaves it out. No rule of Signal 1 reads them, except that the free space of the data roots is its disk measure. CPU time split by mode, which [Fleet-Summary.md](Fleet-Balance/Fleet-Summary.md) proposes for its `steal` figure, is not part of the block; it would be an addition to it.

- An executor that has no connection to an access point may heartbeat with `POST /api/v1/executors/{id}/heartbeat`. ☐ Not implemented yet (`FM8`): its optional `resource_usage` is the same `ResourceUsage` block, judged the same way, and the answer says in `resource_usage_recorded` whether it was kept. The server ignores the block while the executor holds a connection, because the frames on a connection are bound to the executor's SVID, and any member of the organization can send this request.

  _The `ResourceCapacity` and `ResourceUsage` lists of this section, except the `cpu full` and macOS memory-pressure figures ([Amendments of the review](Fleet-Capacity.md#amendments-of-the-review)), and the two paragraphs above are approved by policy: design-principles.md § How Principles Are Used Across the Lifecycle (07d76dbe), principles council 2026-12-27, q-20261224T181010-9adb21; the CPU counters: q-20261224T150116-05f9e7._

- Server consumes the heartbeat stream to keep its resource graph current, then invokes `LaunchSession` when placing new work.

#### 6.7.1 Presence state machine and connection-interrupt handling

The executor is a long-lived daemon (`ah-enrollment-daemon.service`
on every host — one process per executor, regardless of how many
servers it's enrolled with per §2.2), started
once enrollment completes per
[Cloud-VM-Bootstrap-Wire.md §9](Cloud-VM-Bootstrap-Wire.md#9-bootstrap-lifecycle-and-handoff-to-the-enrollment-agent-daemon)
Phase 3). It owns the QUIC connection for the VM's full lifetime
and is responsible for surviving transient network interruptions
without re-running enrollment.

State machine the server tracks per executor:

```
                     ┌────────────────┐
   (Hello received)→ │   Available    │ ─── heartbeat 5s ──┐
                     └────────────────┘                    │
                            │                              │
            ≥1 missed       │                              │
            heartbeat       ▼                              │
                     ┌────────────────┐                    │
                     │ Stale (display │ ── heartbeat ─────┤
                     │ only, 5s)      │   resumes          │
                     └────────────────┘                    │
                            │                              │
            ≥3 missed       │                              │
            heartbeats      ▼                              │
                     ┌────────────────┐                    │
                     │   Degraded     │ ── heartbeat ─────┘
                     │  (15s grace)   │   resumes
                     └────────────────┘
                            │
            ≥6 missed       │
            heartbeats      ▼
                     ┌────────────────┐
                     │      Lost      │ ── reattach within
                     │  (30s default) │   reattach_window?
                     └────────────────┘
                       │             │
                       │ yes         │ no
                       ▼             ▼
                 (Available)    ┌──────────┐
                                │ Reaped   │ ── sessions failed
                                │          │   per RestartPolicy
                                └──────────┘
```

- **`Available`** — last Heartbeat within 5 s. Eligible for new
  `LaunchSession` placement.
- **`Stale`** — 1 or 2 missed heartbeats (5-10 s at the default
  interval). A display state only: the executor is still eligible for
  placement, nothing is raised, and the UI and `ah hubs` may mark the
  executor as "not heard from just now". A heartbeat restores `Available`.
- **`Degraded`** — between 3 and 6 missed heartbeats (15-30 s).
  Existing sessions continue to be billed; no new placements; UI
  surfaces "executor degraded". A heartbeat arriving in this
  window restores `Available` without affecting running sessions.
  Entering `Degraded` is the moment the fleet monitor's
  `executor.unreachable` is raised for the executor's sessions, and leaving
  it (by a heartbeat, or after `Lost` by a reattach) raises
  `executor.recovered`
  ([Fleet-Observability.md](Fleet-Observability.md) FOBS-REQ11,
  [Fleet-Monitoring.md](Fleet-Monitoring.md) § Events). There is no separate
  `offline` state.
- **Thresholds are counts of missed heartbeats, not seconds.** `Stale` at
  `stale_after_missed` (default 1), `Degraded` at `degraded_after_missed`
  (default 3) and `Lost` at `lost_after_missed` (default 6), each counted at the
  executor's configured heartbeat interval. They are fleet-wide hub settings
  kept next to the interval, and the seconds quoted in this section are the
  derived defaults for the 5 s interval (at a 30 s interval: 30 s, 90 s and
  180 s). The counts are a manager decision (relayed 2026-11-06) that the
  operator can override.
- **`Lost`** — 6+ missed heartbeats. Server stops trusting the
  executor's "alive" claim but keeps the executor row and its
  session graph in memory for the `reattach_window` (default
  120 s). During this window the executor MAY reconnect (same QUIC
  4-tuple, same SVID) and resume reporting; if it does, the server
  re-emits any RPC-in-flight responses it buffered and resumes
  Heartbeat counting.
- **Auto-enrolled desktops are expected to disappear.** For an executor whose
  enrollment row is `source = "auto"` (§2.4.4), the whole `Degraded → Lost →
Reaped` walk is the **normal** consequence of a closed laptop lid or a daemon
  idle-shutdown, and the server MUST NOT raise the operator alert it raises for
  an `operator`-enrolled host vanishing. The transitions still happen — new
  placements stop immediately, running sessions are handled per their
  `RestartPolicy` — but the UI phrases it as "this machine is offline" rather
  than as a fleet incident. Because the SVID survives on disk (§2.4.1), the same
  device reconnecting later is recognized as the same executor and not as a new
  fleet member.
- **`Reaped`** — `reattach_window` expired. The server reschedules
  the executor's running sessions per each session's
  `RestartPolicy` (rerun-on-new-executor / hold-for-manual-recovery
  / fail-task). The reaped executor's SVID is revoked so a stale
  process resurfacing on the original host can't re-attach as the
  same identity.

**Presence identity is `(executor_id, org_id)`.** An attested executor id is
the cloud instance id, which is not unique across organizations, and
`issued_svids` does not make `vm_id` unique. So the server keys every presence
row and every live connection by the executor id **and** the organization the
connection's validated SVID authorizes. Two organizations' executors under one
id, connected to one gateway, are two executors: each has its own state
machine and heartbeats, its own reap (whose SVID revocation is limited to
that organization), its own lease checkpoint, and its own connection, over which
the command queue delivers only that organization's commands
([Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways)).
A request, placement or command reads the executor of its own organization and
never another organization's under the same id; a single-user deployment has
one organization. The gateway's connection-ownership lease
(`executor_gateways`) is keyed the same way, `(cell_id, executor_id, org_id)`:
each organization's executor under one id holds its own lease and epoch, so
one's claim, renewal or release never fences out or frees the other's
connection
([Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways),
"Connection ownership is keyed by `(executor_id, org_id)`").

**Duplicate-identity (incarnation) fencing.** The presence model above
assumes one live executor per identity. A **cloned or snapshot-restored
VM** that skipped the in-guest identity scrub
([Cloud-VM-Bootstrap-Wire.md §4.1](Cloud-VM-Bootstrap-Wire.md#41-snapshot--restore--clone-identity-scrub))
would present the **same** SVID/executor-id as its still-live source,
producing two concurrent `Hello`s for one identity. The server records
an **incarnation token** per executor (the `connection_epoch` of §6.7.2
plus the SVID serial) and admits only the latest: a second live `Hello`
for an identity that already has an active connection from a
**different** transport/host is flagged `incarnation_conflict` — the
server supersedes the older connection, refuses to let both run as the
same executor, and raises an operator alert (a duplicate identity is
either a mis-scrubbed clone or a stolen SVID). Combined with SVID
revocation on `Reaped`, this guarantees an SVID authorizes at most one
live executor at a time.

Executor-side reconnect (the `ah-enrollment-daemon.service` unit):

- QUIC's built-in connection migration handles short blips
  (sub-RTT) transparently.
- Loss longer than the QUIC idle timeout (default 30 s) tears down
  the connection; the daemon enters an exponential-backoff
  reconnect loop: 1 s, 2 s, 5 s, 10 s, 30 s, 60 s (capped).
  The schedule starts over at 1 s only after a connection has stayed
  up for a **stability window** (60 s, the schedule's cap). A
  connection that ends sooner, such as a hub that accepts every
  handshake and then drops the connection, is the same outage
  continuing, so the schedule keeps climbing to its cap. (A `Hello`
  the hub refuses is handled by its own rule above: a persistent refusal
  climbs the schedule, one about the attempt retries at the first step.)
- **One UDP socket for all reconnects.** The daemon binds a single QUIC
  client endpoint per process and dials every enrollment, on every
  reconnect, through it. A reconnect never costs the process a
  socket, a file descriptor or a task that outlives the attempt: a
  host's ephemeral UDP ports are shared by every program on it, and a
  daemon that exhausts them takes DNS down with it (2026-11-13,
  `issues/2026-11-14-the-enrollment-pool-leaks-a-quic-udp-socket-per-reconnect.org`).
- Each reconnect attempt uses the **current** SVID — the SPIRE
  agent / file-IDP watcher rotates SVIDs in the background, and the
  daemon renews the SVID it redeemed itself (§3.1.1, §3.7 "Renewal"),
  first renewing it when it is due or has expired;
  the daemon picks up new materials on the next reconnect without
  re-running enrollment, and keeps the live connection across a
  renewal.
- While connected, the gateway re-checks the presented SVID (§3.1.1). A
  connection whose SVID was revoked or expired is closed by the gateway;
  the reconnect then presents the same, refused identity, which is the
  revocation case below.
- On reconnect the daemon sends `Hello` first to let the server
  match it to its remembered executor row, then resumes Heartbeat.
- If reconnect fails because the SVID was revoked (server reaped
  the executor's identity) the daemon marks **that specific enrollment**
  terminal and stops its reconnect loop — but the **parent daemon process
  keeps running** to service every other multiplexed enrollment. Because
  §2.2 puts every enrollment an owner holds in one process (one SVID/identity
  per _(executor, server)_ pair, multiplexed), tearing down the whole
  process on one server's revocation would sever the daemon's healthy,
  active connections to _other_ servers and abort their running tasks — e.g.
  a Staging cluster reaping a slept executor must not kill the same laptop's
  live Prod connection. Revocation handling is therefore **scoped to the
  affected connection loop**: mark that enrollment `Revoked`, surface it in
  status, and leave the rest untouched. The process exits `0`
  systemd-cleanly **only when its last remaining enrollment becomes
  terminal**; the unit's `Restart=` policy then applies.

Boundary with Phase 1-2 (bootstrap/enroll): once the in-VM
enrollment-agent daemon has its SVID, presence is the daemon's
problem;
the bootstrap and enroll services don't re-run on transient
disconnects. Re-running them is only correct on a fresh image boot
where `/var/lib/ah/bootstrap.json` doesn't yet exist (handled by
the bootstrap script's idempotency check).

This gives the operator three independent failure-domain signals:
the bootstrap log (Phase 1, did the carrier deliver?), the enroll
log (Phase 2, did the server accept the proof?), and the daemon
log (Phase 3, did the QUIC link drop?). Each lives in its own
systemd unit so post-mortem reading is straightforward.

#### 6.7.2 Connection-incarnation fencing (stale-reconnect rejection)

The `access_epoch` in the `ExecutionPrincipalContext`
([Cloud-VM-Bootstrap-Wire.md §11](Cloud-VM-Bootstrap-Wire.md#11-execution-principal-context-and-epoch-threading))
fences a **deprovisioned** principal, but it does not fence a benign
**reconnect/reschedule** race: an executor whose connection drops, is
superseded by a fresh connection (a reattach, or a reschedule of the
same VM), and then has its _old_ transport briefly recover could
otherwise deliver stale Heartbeat/RPC frames the server still honours —
`request_id` is optional (§6.3), so there is no per-frame identity to
reject them by.

The server therefore assigns a **monotonic `connection_epoch`** each
time it accepts a `Hello` for an executor (persisted on the executor
row alongside the SVID serial as the incarnation token of §6.7.1). It
returns the epoch in its `Ack`, and the executor MUST echo it on
**every** subsequent frame on that connection — Heartbeat, RPC
requests/responses, AHR frames, and tunnel opens. The server **drops,
without side effect, any frame whose `connection_epoch` is older than
the current one** for that executor, and closes the superseded
transport. A reconnecting executor (§6.7.1) always re-`Hello`s first
and receives a **new** `connection_epoch`, so its own earlier in-flight
frames are fenced; this composes with the duplicate-identity fencing of
§6.7.1 (a cloned/restored VM reusing an SVID is a distinct incarnation
and is likewise superseded).

### 6.8 Capability advertisement

`ResourceCapacity` answers _how much_ an executor can do; the
**capability set** answers _what kinds_ of work it can do. The
scheduler needs both: a session requiring `browser.automation@v1` must
not land on a headless server even if it has spare CPU.

#### `FeatureDescriptor`

```rust
pub struct FeatureDescriptor {
    /// Namespaced canonical name, e.g. "browser.automation".
    pub name: FeatureName,
    /// Semver of the capability surface (separate from ah binary version).
    pub version: String,
    /// Optional attribute bag with kind-specific facts.
    pub attributes: BTreeMap<String, serde_json::Value>,
    /// Scope of usability.
    pub scope: FeatureScope,
    /// Current health.
    pub health: FeatureHealth,
}

pub enum FeatureScope {
    /// Usable by any session on this executor.
    SystemWide,
    /// Capped — N concurrent sessions can use it (e.g. one Wayland
    /// compositor per nested session, N pre-provisioned login accounts).
    PerSessionAccount { max_concurrent: u16 },
    /// Single-instance lock (e.g. one X server, one phone-tethered iMessage).
    Singleton,
}

pub enum FeatureHealth {
    Available,
    Degraded { reason: String },
    Unavailable { reason: String },
}
```

`FeatureName` is a canonical, namespaced string. Names live in
`ah_domain_types::executor_features::CANONICAL` and follow
`<group>.<name>` form (no version suffix in the name — the version
field carries that).

#### Canonical feature catalog (v1)

The catalog below is the initial canonical set. New canonical names
are added via a one-paragraph RFC in `specs/Executor-Features-RFCs/`
that registers the name, version, and attribute schema. Executors may
also advertise non-canonical names (see § Executor-side manifest); the
scheduler accepts them but the WebUI shows a "non-canonical" tag.

**The `snapshot.*` group is a non-canonical convention in use today.**
`ah executor list` reports an executor's snapshot providers so that a caller
can match a requested `--working-copy` against them before anything is
provisioned, and it reads them from features named `snapshot.<provider>`
(`snapshot.zfs`, `snapshot.btrfs`, `snapshot.agentharborfs`, `snapshot.git`,
`snapshot.copy`) — advertised through the executor-side manifest, not by a
probe. The group is deliberately **not** in the table below: adding it is an
RFC with an attribute schema of its own (a provider's dataset root, its
delegation state, whether its mounts are observable by clients), and the
agentic-UX campaign needed the reporting before the schema. A caller that
asks for `cow-overlay` is told which of `snapshot.zfs`, `snapshot.btrfs` and
`snapshot.agentharborfs` would have satisfied it, which of them the executor
advertises, and — separately, because the remedy differs — which are present
and `unavailable` with the reason the operator gave.

An Agent Harbor VM guest advertises its configured provider as `Available`
from its image manifest: `snapshot.btrfs` or `snapshot.zfs` on Linux, and
`snapshot.agentharborfs` on Windows and macOS
([Cloud-VM-Base-Images.md § 3.2](Cloud-VM-Base-Images.md#32-snapshot-provider-in-vm-guest-images)).

<!-- Added by G6 v5 N5; approved by Zahary Karadjov, 2026-11-21. -->

**`session.root_access` is a non-canonical convention in use today.** Every
enrollment daemon advertises it (version `1.0.0`, `SystemWide`, `Available`)
after its probes and the manifest merge, so a manifest cannot rewrite it. Its
attributes are `access` (`yes`, `no` or `unknown`), and, when known,
`account` (the session account), `via` (`sudo`, `doas`, `uid0`,
`administrators`) and `detail` (the probe's reason). It is the session-root
label of §3.1.1: the executor listing reads it, and placement reads it only
for a managed-class executor ("Managed executors"). An executor that
advertises no such feature predates the label and is listed as `unknown`; a
value this server does not recognise also reads as `unknown`.

**`session.shape` is a non-canonical convention in use today** (Batch K2b).
Every enrollment daemon advertises it (version `1.0.0`, `SystemWide`,
`Available`) after the manifest merge, with one attribute, `shape`: `guest`
when each session runs in a guest VM of its own, `bare` when sessions run on
the host. A daemon reports `guest` only when it is configured to run its
sessions in guests (`enrollment.session-runtime = "guest"`) **and** its guest
runtime is ready (Batch K2c-2: `/dev/kvm` opens, the configured image exists,
and QEMU, `pasta` and a cloud-init seed tool are on its `PATH`); every other
daemon, a guest-mode one whose runtime is not ready among them, reports
`bare`, and a guest-mode one that reports `bare` also refuses every session. An executor that
advertises no such feature, or any other value, reads as `bare`. Placement trusts it only from a managed-class issuance (§3.1.1, D4);
for every other executor it means nothing.

**`sessions.end` is a non-canonical convention in use today** (Batch K2c-1).
Every enrollment daemon that understands `EndSession` (§6.3) advertises it
(version `1.0.0`, `SystemWide`, `Available`, no attributes) after the manifest
merge. The gateway does not deliver an `EndSession` to an executor whose
inventory lacks it (§6.3).

**`vault.device` is a non-canonical convention in use today.** An executor
whose host is a device of the user's credential vault
([Self-Hosted-Fleet.md §3.6](Self-Hosted-Fleet.md#36-credentials-on-every-executor))
advertises `vault.device` (version `1.0.0`, `SystemWide`, `Available`) with the
attribute `deviceId`, the host's vault device id. The enrollment daemon adds it
to the Hello's features after the probes and the manifest merge, from the
host's `vault/this-device.json`; only the id is read, never a key. A launching
device reads it (`GET /api/v1/executors/{id}/features`) to seal a credential for
that executor. A host that is not a vault device advertises nothing.

| Group        | Name                   | Attributes                                                                                                                                                                                                          | Notes                                                                                                                                                                                                                                                                                                                                      |
| ------------ | ---------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `browser`    | `automation`           | `engines: [chromium\|firefox\|webkit]`, `headed: bool`, `cdp_screencast: bool`, `vnc: bool`                                                                                                                         | Backed by `ah browser`.                                                                                                                                                                                                                                                                                                                    |
| `desktop`    | `automation`           | `os: linux-wayland\|linux-x11\|macos\|windows`, `accessibility_backend: at-spi\|ui_automation\|nsaccessibility`, `appium_version: <semver>`                                                                         | Backed by `ah desktop`.                                                                                                                                                                                                                                                                                                                    |
| `desktop`    | `rustdesk`             | `version: <semver>`                                                                                                                                                                                                 | RustDesk available for remote interactive viewport.                                                                                                                                                                                                                                                                                        |
| `desktop`    | `vnc`                  | —                                                                                                                                                                                                                   | Generic VNC server reachable.                                                                                                                                                                                                                                                                                                              |
| `vm`         | `kvm`                  | `kernel_min: <semver>`, `nested_virt: bool`                                                                                                                                                                         | Linux VM via KVM/Lima/Colima.                                                                                                                                                                                                                                                                                                              |
| `vm`         | `apple_virtualization` | `arch: arm64\|x86_64`                                                                                                                                                                                               | macOS Virtualization.framework.                                                                                                                                                                                                                                                                                                            |
| `vm`         | `hyperv`               | —                                                                                                                                                                                                                   | Windows.                                                                                                                                                                                                                                                                                                                                   |
| `vm`         | `wsl2`                 | `distro: <name>`                                                                                                                                                                                                    | Windows Subsystem for Linux 2.                                                                                                                                                                                                                                                                                                             |
| `container`  | `docker`               | `version: <semver>`                                                                                                                                                                                                 | —                                                                                                                                                                                                                                                                                                                                          |
| `container`  | `podman`               | `version: <semver>`                                                                                                                                                                                                 | —                                                                                                                                                                                                                                                                                                                                          |
| `container`  | `gvisor`               | —                                                                                                                                                                                                                   | runtime sandbox available.                                                                                                                                                                                                                                                                                                                 |
| `gpu`        | `cuda`                 | `version: <semver>`, `devices: [{vendor, model, vram_bytes}]`                                                                                                                                                       | Mirrors `ResourceCapacity.gpu` but as a capability gate.                                                                                                                                                                                                                                                                                   |
| `gpu`        | `rocm`                 | `version: <semver>`                                                                                                                                                                                                 | AMD.                                                                                                                                                                                                                                                                                                                                       |
| `gpu`        | `metal`                | `version: <semver>`                                                                                                                                                                                                 | macOS Metal.                                                                                                                                                                                                                                                                                                                               |
| `messaging`  | `imessage`             | `apple_id_account: <opaque-id>`                                                                                                                                                                                     | macOS executor with Messages.app + accessibility permission granted to AH agent.                                                                                                                                                                                                                                                           |
| `messaging`  | `signal_desktop`       | `version: <semver>`                                                                                                                                                                                                 | Signal Desktop installed and logged in.                                                                                                                                                                                                                                                                                                    |
| `messaging`  | `kakaotalk_desktop`    | `version: <semver>`                                                                                                                                                                                                 | —                                                                                                                                                                                                                                                                                                                                          |
| `messaging`  | `wechat_desktop`       | `version: <semver>`                                                                                                                                                                                                 | —                                                                                                                                                                                                                                                                                                                                          |
| `network`    | `egress_public`        | `tier: low\|medium\|high`                                                                                                                                                                                           | Some executors are LAN-only and cannot reach the public internet.                                                                                                                                                                                                                                                                          |
| `network`    | `port_forward`         | —                                                                                                                                                                                                                   | Can publish a port reachable by clients via the access-point.                                                                                                                                                                                                                                                                              |
| `crypto`     | `tpm2`                 | —                                                                                                                                                                                                                   | TPM2 sealing available.                                                                                                                                                                                                                                                                                                                    |
| `crypto`     | `secure_enclave`       | `vendor: apple\|amd-sev\|intel-tdx`                                                                                                                                                                                 | —                                                                                                                                                                                                                                                                                                                                          |
| `operations` | `program`              | `workflowCommands: {<name>: {digest, interpreter?, idempotent, timeoutSeconds?, inputSchema?, outputSchema?, description?}}`, `workflowPins: ["<name>@<digest>"]`, `interpreters: ["node", "python", "bash", "sh"]` | Runs task operations' pinned programs (`ExecuteOperation`, §6.3); the commands are the executor's own registrations, and `interpreters` lists the script interpreters on the `PATH` its executions run with (`[operations] execution-path`, else its own) — a script is placed only where its pinned interpreter is (Graph-Workflows GW4). |
| `sessions`   | `resume`               | `sources: ["archived", "native"]`                                                                                                                                                                                   | Answers `ResumeAgent` (§6.3) for those source kinds (`native` since FSA7b); the enrollment daemon adds it before the manifest merge, so an override can withdraw it. From 1.1.0 it also redeems a `ResumeAgent`'s `credential_reference` (FM23 step 5); the hub sends credentials only to `^1.1`.                                          |
| `sessions`   | `prompt_snapshot`      | —                                                                                                                                                                                                                   | Delivers `ExecuteAgent`'s and `ResumeAgent`'s `prompt_snapshot` (§6.3) to the agent; added like `sessions.resume`. Required to place a session whose prompt the server assembles.                                                                                                                                                          |
| `os`         | `*`                    | `family, version, kernel`                                                                                                                                                                                           | Always emitted (one per executor).                                                                                                                                                                                                                                                                                                         |

Feature names are stable; attributes may extend by appending new
optional keys. A new required attribute requires a major-version bump
on the feature (e.g. `browser.automation@v2`).

#### `Hello` extension

```rust
pub struct Hello {
    // ...existing fields (executor_id, version, host_facts, ResourceCapacity)...
    pub features: Vec<FeatureDescriptor>,
    pub feature_set_hash: u64, // FxHash of the canonicalized features list
}
```

The hash is computed over a canonical encoding (features sorted by
name, attributes sorted by key, scope serialized in a deterministic
form). The server stores both the full list and the hash.

#### `Heartbeat` extension

```rust
pub struct Heartbeat {
    // ...existing fields...
    pub feature_set_hash: u64, // current hash
}
```

If the heartbeat's hash diverges from the server's stored hash, the
server immediately issues `FeaturesReannounce` (a server→executor RPC
declared on `ExecutorControl`) and the executor replies with the full
fresh `Vec<FeatureDescriptor>`. This minimizes per-heartbeat payload
while preserving correctness on feature changes (driver install,
RustDesk service crash, account login).

#### Feature health updates

Individual feature health can change without the feature set changing.
Executors include a small `feature_health_diff` field on the heartbeat:

```rust
pub struct FeatureHealthDiff {
    pub changes: Vec<(FeatureName, FeatureHealth)>,
}
```

The server applies the diff in place and updates the hash deterministically.
Both apply to the inventory of the organization whose SVID the connection
presented: the store's diff, hash and listing statements name
`(executor_id, org_id)`, because the gateway's inventory policy is
organization-agnostic and one executor id can carry one inventory per
organization (see [Feature-set storage](#feature-set-storage)). On the hosted
backend the gateway login may update only the `health`, `health_detail` and
`updated_at` columns of that inventory.

The control protocol carries one message per QUIC stream, so the access point
answers a follow-up `Heartbeat` on that heartbeat's own stream. It applies
the heartbeat's `feature_health_diff` first, then compares a non-zero
`feature_set_hash` with the hash of the organization's stored inventory
(an organization with no stored inventory diverges from any non-zero hash).
When they agree it finishes the stream empty; when they diverge it writes a
`FeaturesReannounceRequest` (reason `hash_mismatch`) there, and the executor
answers with a `FeaturesReannounceResponse` on a stream of its own, which the
access point persists as that organization's full inventory, exactly like a
`Hello`'s. While a request is outstanding (30 s) a further mismatching
heartbeat does not repeat it, and a response nobody requested is ignored.
The enrollment daemon's `Hello` carries its features: the default probe set
merged with the executor-side manifest below (Self-Hosted-Fleet M4,
[Self-Hosted-Fleet.md §3.4](Self-Hosted-Fleet.md#34-placement-on-a-singleuser-server)),
plus the `operations.program` feature of its operation runner, which replaces
any manifest entry of that name because it lists the enrollment's own
registered workflow commands, and `sessions.resume` (it answers `ResumeAgent`),
which joins the probed features before the merge, so a manifest override can
withdraw it.
Only the first `Hello` waits for the probes; each later one sends the previous
result and re-probes in the background, so a reconnect is never delayed and a
change is advertised from the reconnect after that. It does not send the heartbeat
frames yet: it heartbeats with a short marker on a unidirectional stream, so
neither a hash mismatch nor a health diff reaches the server between
connections (the executor-side half of milestone M8.d in
[Executor-Enrollment.plan.org](../milestones/Executor-Enrollment.plan.org)).

The executor also opens a stream of its own to redeem the credentials of an
`ExecuteAgent` it is starting: a durable command carries a single-use
reference instead of credential values
([Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways),
"No long-lived secrets in durable payloads"). It writes a `RedeemCredentials`
(`commandId`, `reference`) and the access point answers on the same stream
with `CredentialsRedeemed` (the credential bundle) or
`CredentialRedemptionRefused` (`credentials_refused`, the same answer for
every refusal). The message names no executor or organization: the access
point redeems only a grant bound to the executor id the connection's
certificate proved and the organization its issued SVID authorizes
(`redeem_executor_credentials` in `crates/ah-cli/src/agent/access_point.rs`),
opening it with the deployment's `AH_EXECUTOR_CREDENTIAL_KEY`.

#### Executor-side manifest

A YAML file at `/etc/agent-harbor/executor-features.yaml` (Linux/macOS)
or `%ProgramData%\AgentHarbor\executor-features.yaml` (Windows) merges
with probe-discovered features. The merge order is:

1. Built-in probe library detects features (chromium binary, RustDesk
   socket, KVM `/dev/kvm`, etc.).
2. Manifest overrides for the canonical catalog (e.g. force-disable a
   feature the probe found, or add an attribute).
3. Manifest registers non-canonical features (custom internal tools).

```yaml
# Example executor-features.yaml
features:
  - name: browser.automation
    version: '1.0'
    attributes:
      engines: [chromium]
      headed: true
      cdp_screencast: true
    scope: SystemWide
    health: Available

  - name: messaging.imessage
    version: '1.0'
    attributes:
      apple_id_account: 'ops-bot-mac-mini-3'
    scope: { PerSessionAccount: { max_concurrent: 1 } }
    health: Available

  # Non-canonical: organization-specific tool
  - name: example.internal_doc_signer
    version: '1.0'
    attributes:
      ca: 'internal-pki-root'
    scope: SystemWide
    health: Available

overrides:
  # Force-disable a probe-discovered feature
  - name: vm.kvm
    health:
      Unavailable: { reason: 'host policy disables nested virt' }
```

The manifest is hot-reloaded; on change, the executor recomputes the
feature set, emits a new hash on the next heartbeat, and the server
issues `FeaturesReannounce`.

#### Placement matching

`LaunchSession.spec` gains a `required_features` field:

```rust
pub struct SessionSpec {
    // ...existing fields...
    pub required_features: Vec<RequiredFeature>,
}

pub struct RequiredFeature {
    pub name: FeatureName,
    pub version_req: VersionReq, // semver requirement
    pub attribute_constraints: Vec<AttributeConstraint>,
    pub scope_required: Option<FeatureScope>,
}

pub enum AttributeConstraint {
    Equals { key: String, value: serde_json::Value },
    OneOf { key: String, values: Vec<serde_json::Value> },
    Contains { key: String, value: serde_json::Value }, // array contains value
}
```

The scheduler's placement function evaluates candidates as follows:

```
for executor in healthy_executors:
    for required in spec.required_features:
        match executor.features find by required.name:
          case Some(f):
            if !required.version_req.matches(f.version): reject
            if f.health != Available: reject (unless degraded acceptable)
            for c in required.attribute_constraints:
                if !c.matches(f.attributes): reject
            if let Some(scope) = required.scope_required:
                if !scope_compatible(f.scope, executor.session_count(name)):
                    reject
          case None: reject
    if not rejected: emit candidate (executor, score)

# Score combines resource fit + feature locality + executor load.
pick top candidate, fall back to next on RPC failure.
```

When no executor matches, the scheduler returns a structured error
(`NoMatchingExecutor { unmet: Vec<UnmetFeatureReason> }`) that the
caller surfaces:

> No executor in this tenant advertises `messaging.imessage@>=1.0`.
> Provision a macOS executor with Messages.app and accessibility
> permissions, or remove `required_features` from the AMPA install.

#### REST endpoints

```
GET    /api/v1/executors                                   ?features=<name>&healthy=true
GET    /api/v1/executors/{id}                              — includes features
GET    /api/v1/executors/{id}/features
GET    /api/v1/executor-features/catalog                    — canonical names
GET    /api/v1/executor-features/by-name/{name}             — which executors advertise
POST   /api/v1/executors/{id}/features/reannounce           — admin RPC trigger
```

Authorization: tenant admins see executors in their tenant; the
catalog is global.

`GET /api/v1/executors` is one URL over two code paths — the paginated
inventory view, and this feature-filtered view, which `?features=` selects
(an **empty** value is the "every executor you know about" form). The
fleet-level entitlement is a property of the route, so **both** arms apply it:
a caller whose credential resolves no organization role that grants `org.view`
is refused. The inventory view carries the verdict in its `entitlement`
envelope ([REST-Service/API.md](REST-Service/API.md)); this view has no field
for one, so it answers `403` naming `org.view`. An empty `executors` array
from this endpoint therefore means the organization advertises nothing — never
"you may not look", which is the distinction the inventory view's `entitlement`
field exists to keep. A single-user deployment has one organization and is
always entitled.

On the hosted backend every inventory read is org-scoped in the database, not
only in the handler. It runs inside the requesting org's signed transaction and
reads the inventory (`executor_features`), the enrollment records
(`issued_svids`) and live presence (`executor_gateway_presence()`) under forced
row-level security; see
[Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways).
Every reader does this: placement, the placement dry run, BYO executor
selection, `GET /executors/summary`, each endpoint listed above, the
chat-install placement info (`GET /chat-installs/{id}/placement-info`) and the
cross-agent directory's capability snapshot. None of them adds an org predicate
of its own; row security is the boundary. So an endpoint answers for the
caller's executors only, and another org's executor is absent (an empty list,
`404` from `GET /executors/{id}`, or `known: false` from reannounce) even when
it uses the same executor id. An attested executor id is the cloud instance id,
which is not unique across organizations. A read on the bare request pool sees
no row at all.

A single-user (SQLite) deployment has one organization; its transaction
carries no org context and these endpoints answer every advertising executor.
On hosted, the chat-install placement info still fails before its inventory
read, at the install lookup: chat org installs have no hosted store (see
[the chat-install store issue](../issues/2026-09-30-chat-org-installs-have-no-hosted-postgresql-store.org)).

#### Manager-agent tool

The manager agent gets a tool surface:

- `executor_inventory(filter)` — returns executors and their features.
- `executor_feature_lookup(name)` — returns executors advertising a
  feature.
- `executor_placement_dryrun(required_features)` — returns the
  matching set without launching a session.

These tools are read-only and tenant-scoped; the manager agent uses
them to answer "do we have somewhere we can run an iMessage adapter?"
and to author error messages when a delegated agent's configuration is
unsatisfiable.

#### Feature-set storage

```sql
CREATE TABLE executor_features (
    executor_id     TEXT NOT NULL,
    feature_name    TEXT NOT NULL,
    feature_version TEXT NOT NULL,
    attributes      BLOB NOT NULL,           -- canonical JSON
    scope           TEXT NOT NULL,
    health          TEXT NOT NULL,
    health_detail   TEXT,
    updated_at      TEXT NOT NULL,
    org_id          TEXT,                    -- org of the executor's issued SVID
    PRIMARY KEY (executor_id, feature_name, org_id)
);
CREATE INDEX executor_features_name ON executor_features (feature_name, health);
```

The scheduler reads this table for placement; it is refreshed by the
`Hello` and `FeaturesReannounce` handlers.

Each row is stamped with `org_id`, the organization authorized by the
exact SVID the gateway validated at the handshake (never the cleartext
`Hello` claim). On the hosted backend the column is `uuid NOT NULL`
(foreign key to `orgs`, cascading on org deletion) and the relation is
under forced tenant row-level security keyed on it: placement and the
placement dry run read it only inside the requesting organization's
signed transaction, the request role may only read it, and the executor
gateway writes it through one cross-organization policy scoped to its
dedicated database login, `ah_executor_gateway`
([Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways)).
The gateway replaces and clears only the rows stamped with the
organization of the SVID its connection presented: an executor id is not
unique across organizations (an attested cloud instance id is the
provider's), so one organization's executor can never erase or overwrite
another's inventory. For the same reason the key includes `org_id`: each
organization's inventory of one executor id exists on its own, so an
instance id re-enrolled into another organization writes its inventory
even while the previous organization's rows are still stored (a gateway
crash skips the disconnect clear). Every statement that names one executor
outside a signed transaction (the gateway's replace and clear, and the
listing, hash and health diff the heartbeat path uses) names the organization
too, so it reads, hashes or updates that organization's inventory and never
another's under the same id. A single-user (SQLite) installation
leaves the column nullable and no request reader filters on it; its unstamped
rows stay unique per `(executor_id, feature_name)` and belong to the one local
fleet.

#### Verification points

1. An executor's `Hello` carries `features` and `feature_set_hash`;
   the server persists both.
2. Changing `executor-features.yaml` causes the next heartbeat hash
   to diverge; the server issues `FeaturesReannounce` and the executor
   replies with the fresh list.
3. A `FeatureHealthDiff` on heartbeat updates individual feature
   health without forcing a full re-announce.
4. A `LaunchSession` with `required_features = [browser.automation@>=1.0]`
   is placed on an executor that advertises it and rejected from one
   that does not.
5. A `required_features` constraint that no executor satisfies returns
   `NoMatchingExecutor` with a structured `unmet` reason that names
   the missing feature and version range.
6. `PerSessionAccount { max_concurrent: N }` features bind only N
   concurrent sessions; the (N+1)th placement attempt fails over to
   another executor.
7. Non-canonical features advertised by an executor are accepted,
   stored, and selectable in placement constraints; the REST surface
   tags them.

---

### 6.9 Hosted workspace operations

In a hosted deployment a session's workspace, and a task's `.ah/` state, are
files on the organization's executor; the server never reads or writes its
own disk for a tenant
([Hosted-Tenant-Isolation.md §The server's own filesystem](Hosted-Tenant-Isolation.md#the-servers-own-filesystem)).
Every REST route that touches a hosted workspace sends one pull-RPC verb to
the executor that holds it, through the durable command queue:

```text
PullRpcRequest::Workspace { session_id, root, op: WorkspaceOp }
  -> PullRpcResponse::Workspace(WorkspaceResult) | Error(PullRpcError)
```

(`crates/ah-executor-control-proto/src/workspace.rs`; served by
`crates/ah-cli/src/server/executor_workspace.rs` from `InVmLocalServices`.)

**Addressing.** `session_id` is the placement the server routed the request
by (`hosted_executor_assignments`, read in the organization's signed
transaction); `root` is the workspace's absolute path on the executor, from
the server's durable record of the task (`tasks.workspace_path`) or session
(its workspace mount path), never from the REST request. A task's state is
addressed through its earliest placed session, on the executor that session
runs on.

That durable record is still what a member of the organization chose when
creating the task or session, so the server cannot vouch for it. It checks it
lexically only (`hosted_workspace::validate_executor_workspace_path`: absolute
as `/…` or `C:\…`/`C:/…`, whatever the server's own platform; no `..`
component; no control character), because it does not know which directories
an executor serves (executors do not advertise them). The executor is the
boundary, by the two rules below, applied to this verb and to the `cwd` of
`ExecuteAgent` alike.

**Workspace roots (on the executor).** An executor serves a root only when it
is inside one of the directories it serves session workspaces from (or is
one), and never when it is, is inside, or contains one of the daemon's own
directories (`executor_workspace::WorkspaceRootPolicy`). Both are checked as
the root is spelled and, when it exists, in its canonical spelling, by
component and case-insensitively on Windows, so neither a link nor another
spelling of the same directory gets past them. A refusal is `path_refused`
(`400` at the REST route, "the executor refused the workspace path"). An
`ExecuteAgent` whose `cwd` fails the same check is refused before anything is
prepared or spawned in it.

- _Served directories_: the host's `enrollment.workspace-roots`
  ([Configuration.md](Configuration.md), an array of absolute paths; an empty
  one serves nothing but the default agent workspace), overridden by
  `AH_EXECUTOR_WORKSPACE_ROOTS` (an OS path list), which the NixOS module's
  `services.agent-harbor.enrollment-daemon.workspaceRoots` sets for the unit
  (and binds each directory into it). Unset, the default is narrow: the home of
  the session identity itself (Unix: the `drop-privs-exec` target's home,
  `/home/agent`; a user's own daemon (§2.4), whose sessions run as that user:
  the user's home), never the directory that holds every user's home — on a
  multi-user executor that would let one session's operations reach another
  user's home. A service daemon that resolves each session's identity per
  session (a Windows service; a Unix one with neither `agent-session-user` nor
  the `agent` account, §2.3.3) serves nothing by default but its default agent
  workspace: its operator names the directories. The daemon's default agent
  workspace (`pick_in_vm_default_cwd`) is always served.
- _The daemon's own directories_: the enrollment state directory (where the
  host's configuration puts it and where the default does), the directory of
  the control socket, each enrollment's identity directory (certificate and
  SVID private key) and bootstrap handoff, the durable database's directory
  (with the daemon's snapshot store beside it), the recordings directories,
  the configuration files, every snapshot store an operation uses, and the
  daemon's own home unless it is a user's own daemon (whose sessions run as
  that user, in that home).

An executor that declares no policy (no hosted workspace service) refuses
every root.

**Identity (on the executor).** A workspace operation never runs with more
privilege than the session's own agent: it runs as the identity the executor
runs that session's agent as, decided exactly as `ExecuteAgent` decides it
(§2.3.3; `in_vm_local_services::as_session_identity`):

| Daemon                                         | Where the operation runs                                                                                                         |
| ---------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| Unix, root or `ah-enroll`                      | the hidden `ah server workspace-op` helper, through `ah server drop-privs-exec` (directly, or the `sudo` bridge for `ah-enroll`) |
| Windows service                                | the same helper, through `ah server run-as-user`                                                                                 |
| A user's own daemon (§2.4), nothing configured | in the daemon: its sessions run as its user, so this is the agent's privilege                                                    |

The helper reads one request on standard input (the operation, the root and
the daemon's policy) and answers on standard output; it re-checks the root,
canonically, as the session identity, and keeps its snapshots in that
identity's own store. The daemon still serializes what must be atomic: the
per-file write lock behind a compare-and-set, the milestone file, and every
snapshot operation. A service daemon's own account is never the session
identity, so an identity that cannot be resolved, an account that does not
exist, and an account equivalent to the daemon (§2.3.3) are refusals,
`session_identity_refused`: nothing runs as the daemon in the session
identity's place.

<!-- cspell:words fsmonitor textconv -->

**Git (on the executor).** The inspections run `git` in a tenant-controlled
repository, whose configuration can name programs for git to run. They run it
hardened (`ah_rest_server::git_invocation::GitInvocation::hardened_for`), the
same way on every platform (only the null device differs, `/dev/null` or
`NUL`), on top of the identity rule:

- no system or global configuration (`GIT_CONFIG_NOSYSTEM=1`,
  `GIT_CONFIG_GLOBAL=<null device>`), and none of the inherited variables
  that redirect git (`GIT_DIR`, `GIT_INDEX_FILE`, `GIT_CONFIG_PARAMETERS`,
  `GIT_EXTERNAL_DIFF`, `GIT_SSH_COMMAND`, …);
- `-c` overrides, which outrank every configuration file:
  `core.fsmonitor=false`, `core.hooksPath=<null device>`, an empty
  `core.sshCommand`, `core.askPass`, `credential.helper` and `diff.external`,
  `protocol.allow=never`, and an empty `clean`, `smudge`, `process`,
  `textconv` and `command` for every filter and diff driver the repository's
  configuration (with its includes) defines;
- `--no-ext-diff --no-textconv` on every `diff`;
- no opportunistic index write (`GIT_OPTIONAL_LOCKS=0`), and the task diff's
  `git add -N` stages into a private copy of the index, never the
  repository's;
- the repository's git directory, its common directory and its work tree
  (which a `.git` file, a linked worktree or the repository's own
  `core.worktree` can put anywhere) must not be one of the daemon's own
  directories, and a linked worktree a sub-session would run in is a root
  like any other;
- git **2.36 or later** (`rev-parse --path-format=absolute`, 2.31, for the
  check above; `worktree list -z`, 2.36, for a linked worktree): an executor
  warns at startup when its git is older, and refuses every inspection with an
  older git rather than skipping the check;
- git's own ownership check (`safe.directory`) stays in force.

**Operations** (`WorkspaceOp`):

| Op                                                     | Scope                                                                    | Result                                                                                   | Behind the journal |
| ------------------------------------------------------ | ------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------- | ------------------ |
| `stat { scope, path }`                                 | `task_state`, `workspace`                                                | the entry (`kind`, `size`, mtime), no follow                                             | no                 |
| `read { scope, path, max_bytes }`                      | `task_state`, `workspace`                                                | a regular file (≤ 4 MiB), its BLAKE3                                                     | no                 |
| `write { path, bytes_b64, append, expect, max_bytes }` | `task_state` only                                                        | the new entry and its BLAKE3                                                             | yes                |
| `list { scope, path, max_depth, max_entries }`         | `task_state`, `workspace` (`""` = root)                                  | entries; links reported, never descended                                                 | no                 |
| `inspect { inspection }`                               | `workspace`                                                              | a REST contract body (`task_diff`, `task_milestones`, `resolve_path`, `linked_worktree`) | no                 |
| `append_milestone_entry { milestone_id, entry }`       | the milestone file                                                       | `{"file"}`                                                                               | yes                |
| `snapshot_create { name }`                             | the workspace                                                            | the `SnapshotMetadata`                                                                   | yes                |
| `snapshot_manifest { snapshot_id, query_json }`        | one of the session's snapshots                                           | the manifest                                                                             | no                 |
| `snapshot_blob { snapshot_id, algorithm, hash }`       | one of the session's snapshots                                           | the blob, only if the snapshot contains it                                               | no                 |
| `snapshot_materialize { snapshot_id, purpose }`        | `seek` or `fork { child_session_id }`                                    | `{"mountPath", "snapshot", "branch"?}`                                                   | yes                |
| `list_hashed { scope, path, max_depth, max_entries }`  | as `list`                                                                | as `list`, each regular file with its BLAKE3 (none over 4 MiB)                           | no                 |
| `remove { path, expect }`                              | `task_state` only                                                        | `missing`; a regular file only, never a link or through one                              | yes                |
| `session_conversation {}`                              | the executor's recording of the session                                  | `{"turns", "events", "truncated"}`: the user turns it recorded (newest 1 MiB)            | no                 |
| `snapshot_diff { snapshot_id, against }`               | two of the session's snapshots                                           | the `SnapshotDiffResponse`                                                               | no                 |
| `snapshot_delete { snapshot_id }`                      | one of the session's snapshots                                           | the `DeleteSnapshotResponse`                                                             | yes                |
| `fork_discard { child_session_id }`                    | the fork a `fork` materialized                                           | `{"discarded"}`: its AgentHarborFS branch, then its directory; already gone is no error  | yes                |
| ☐ `file_action { idempotency_key, request_json }`      | the one file a UI action names, and its catalog's index (outside `.ah/`) | the action's answer ([UI-Actions-On-Session-Files.md](UI-Actions-On-Session-Files.md))   | yes                |

A `write`'s or a `remove`'s `expect` (`absent`, or `blake3 { hash }`) is
checked and applied under the executor's per-file lock: the compare-and-set
behind `If-Match`. A write, a removal, a milestone append, a snapshot, a
materialization, a snapshot deletion and a fork discard are not idempotent
(`PullRpcRequest::is_idempotent`), so the server enqueues them as
non-idempotent commands and the executor runs them behind its command journal
(§6.5; [Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways)):
a redelivered append does not append twice.

**An interrupted command.** A verb behind the journal found `started` after a
crash is never run again; the executor resolves it before it answers any
delivery of the command, from what it wrote into the journal entry when it
marked the entry `started`, under the same lock as the effect:

| Op                                | Recorded in the journal at `started`                                                | Resolution                                                                                                                                                                                                |
| --------------------------------- | ----------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `write`, `remove`                 | the file's BLAKE3 and length, or `absent`                                           | the file still has the recorded pre-state: not applied. It has what the command produces (the bytes; for an append, the recorded length plus the bytes, ending in them; for a removal, `absent`): applied |
| `append_milestone_entry`          | the milestone file's BLAKE3 and length                                              | as an append                                                                                                                                                                                              |
| `snapshot_create`                 | nothing: the snapshot's metadata carries the command id                             | a snapshot of the session that carries the command id: applied, with its metadata. None: not applied                                                                                                      |
| `snapshot_materialize`            | nothing: the view or fork is built under a staging name and renamed into place last | the view or fork at its final path: applied. Otherwise the staging directory, and a branch registered for it, are removed: not applied                                                                    |
| `snapshot_delete`, `fork_discard` | nothing                                                                             | run again: what is already gone is success                                                                                                                                                                |

Applied is `succeeded` with the verb's result. Not applied is `failed` with
the retryable class `not_applied`, which the server retries like a command that
never started (§6.5). Anything else, such as a file that matches neither
state, is `outcome_unknown`, and the REST route answers
`409 {"code": "outcome_unknown", "commandId": …}`, never `executor_unavailable`:
the caller reads the state before it sends a new request.

`list_hashed`, `remove` and the reads and writes are what the server moves a
hosted task's state between two executors with
([Hosted-Tenant-Isolation.md §Task state on more than one executor](Hosted-Tenant-Isolation.md#task-state-on-more-than-one-executor)).
`session_conversation` is answered by the daemon itself, never the helper: the
recording is the daemon's own (below its protected recordings directory),
located by the session id alone, as a safe path component, never by a path
the request names; a session this executor recorded nothing for has no turns.
A hosted branch's child is launched with them
([Hosted-Tenant-Isolation.md §Branches](Hosted-Tenant-Isolation.md#branches)).

**Confinement (below the root).** Every `path` is relative to `root`:
`/`-separated, non-empty, no `.` or `..` component, no absolute or drive
prefix, no `:` (a drive or a stream name), no backslash or control character
(`validate_relative_path`; the server checks the same rule before it sends
anything). `root` must be absolute, free of `..`, and an existing directory;
it is never created. The path is resolved through a capability handle on the
root (`cap_std::fs::Dir`), so neither `..` nor a symbolic link inside the
workspace can lead outside it; a read or a write refuses a link at its last
component; a write is accepted only below `.ah/`; a listing never descends
through a link. A refused path is `path_refused`; a missing one `not_found`;
an expectation that does not hold `precondition_failed`; an oversized body or
file `too_large`. A snapshot operation names the session it acts for, and a
snapshot taken for another session is answered as missing.

**Snapshots** are taken in the executor's own AgentHarborFS snapshot service
(the same service a local server runs), stored, for an operation the daemon
runs itself, beside the executor's durable database
(`executor-workspace-snapshots/`), and for one the helper runs, below the
session identity's local data directory. A seek view is materialized at
`<parent of root>/.ah-session-seek/<session>/<snapshot>`; a fork at
`<parent of root>/.ah-session-branches/<child>`, with an AgentHarborFS branch
registered for it. The parent of the root must itself be inside the served
directories and not inside a protected one. Whoever can write beside the
workspace (its agent, when the parent is its own) can put a link there, so
every directory on the way is opened as a real directory through a capability
handle (a link or a junction in its place is refused), a fork's directory must
not exist yet (`precondition_failed`), a seek view in its place is removed as
what it is (a link as the link), and the content is copied through handles
with every entry created new: nothing is ever written through a pre-existing
link. The server keeps only the registry entry. A `fork_discard` opens the
same directories the same way, deletes the fork's AgentHarborFS branch, and
removes the fork's directory as what it is (a link in its place as the link;
`remove_dir_all` removes a link inside the fork as the link); a `snapshot_diff`
or `snapshot_delete` names only the session's own snapshots, as the manifest
does.

**Availability.** The server checks the executor's gateway lease for the
organization before it enqueues anything: an executor that is not connected
is answered `503 {"code": "executor_unavailable"}` at once, and one that does
not answer within the command timeout the same. A long-running `ExecuteAgent`
on the same gateway does not hold a workspace operation up: the gateway
delivers it on a task of its own
([Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways),
"Long-running commands do not block the queue"). An executor built before
this verb answers `not_implemented`, which the server reports as
`executor_unavailable` ("update it").

## 7) Security model

- **mTLS** between aw‑agent and aw‑serve via SPIFFE SVIDs and trust bundles.
- **Least‑privilege OpenTcp:** Agent only accepts **allow‑listed destinations** (default: `127.0.0.1:22`).
- **Per‑request AuthZ:** aw‑serve enforces the §3.4.1 named per-verb permission
  matrix (`executor.ssh`/`exec`/`launch_session`/`dispatch_process`/`read_logs`/
  `stop`/`admin`) for CONNECT, WebSocket, REST, and server→executor RPC, checked
  against current DB membership and recorded (allow and deny) in
  `policy_decision_log` with `policy_version` + `access_epoch`. Tenant isolation
  alone is not an authorization decision.
- **Key management:**
  - Executors use OS `sshd` host keys as usual (rotate per your policy).
  - aw‑serve’s SSH client for web terminal uses short‑lived ephemeral keys or a managed keyring.

- **Audit:** Server logs who opened which tunnel to which executor
  (and why). Event types live in
  `crates/ah-local-db/src/models.rs::AuditEventType`
  (`AuthSuccess`, `AuthFailure`, `AuthzFailure`, `TenantSwitch`,
  `RateLimitExceeded`, etc.) and are written to the tenant-scoped
  `audit_events` SQLite table via
  `crates/ah-rest-server/src/security_audit.rs::SecurityAuditLogger`.
  Wiring at the auth-middleware layer is tracked in
  [Credentials-Integration-Audit.md §7](Credentials-Integration-Audit.md#7-audit-log).

---

## 8) Concrete tech choices (Rust & Web)

**Runner↔Server (transport):**

- `quinn` (QUIC) for multiplexed, reliable streams over UDP/443.
- `rustls` for TLS; certs/roots sourced from SPIFFE Workload API via the `spiffe` crate.

**Edge HTTP server:**

- `axum` (on `hyper`) for HTTPS endpoints, including a custom **CONNECT** handler and **WebSocket** upgrades.

**SSH pieces:**

- **Native clients:** no special client lib required; they use HTTP CONNECT.
- **Server‑side SSH (for browser):** `russh` client to the executor; pty channel bridged to WebSocket.
- **Terminal in browser:** `xterm.js`.

**Message formats:** prost (Protobuf) or serde+CBOR for control/RPC; small and explicit.

---

## 9) NixOS modules (SPIFFE + services)

The following sketches show how we’ll model this declaratively. (Names are illustrative.)

### 9.1 Server host

```nix
{ config, pkgs, lib, ... }:
let
  domain = "ap.example.com";
in {
  services.spire-server.enable = true;            # or run spire-server elsewhere
  services.spire-agent.enable = true;             # so ah-serve can fetch its SVID

  # Expose the Workload API socket to ah-serve
  systemd.services.ah-serve = {
    wantedBy = [ "multi-user.target" ];
    after    = [ "network-online.target" "spire-agent.service" ];
    serviceConfig = {
      Environment = [
        "SPIFFE_ENDPOINT_SOCKET=/run/spire/sockets/agent.sock"
        "AH_LISTEN_ADDR=0.0.0.0:443"
      ];
      ExecStart = "${pkgs.ah}/bin/ah server";    # our binary
      DynamicUser = true;
      AmbientCapabilities = [ "CAP_NET_BIND_SERVICE" ];
    };
  };
}
```

### 9.2 Executor hosts

```nix
{ config, pkgs, lib, ... }:
{
  services.openssh.enable = true;                 # executor's sshd (on 127.0.0.1:22 allowed)
  services.spire-agent.enable = true;             # fetch SVID(s) for the enrollment-agent daemon

  # ONE host-wide enrollment daemon (§2.2). It multiplexes every enrollment
  # inside a single process — adding a server does NOT add a unit; it appends
  # an entry to enrollments.toml and the daemon hot-reloads (§2.3). The module
  # renders exactly one `ah-enrollment-daemon.service`.
  services.agent-harbor.enrollment-daemon = {
    enable = true;
    spiffeSocket = "/run/spire/sockets/agent.sock";
    enrollments = {
      prod = {
        remote-server     = "https://ap.example.com";
        identity-provider = "spiffe";
        expected-server-id = "spiffe://example.org/ah/serve";
        default = true;
      };
      # A second enrollment is just another entry — NOT a second unit.
      staging.remote-server = "https://ap-staging.example.com";
    };
  };
}
```

> Equivalent imperative form (identical end state — one daemon, two
> enrollments in `enrollments.toml`):
>
> ```sh
> ah login service enable
> ah login --server https://ap.example.com --enrollment prod \
>   --identity-provider spiffe --identity-spiffe-socket /run/spire/sockets/agent.sock --default
> ah login --server https://ap-staging.example.com --enrollment staging \
>   --identity-provider spiffe
> ```
>
> Use the declarative `services.agent-harbor.enrollment-daemon` module on
> Nix-managed hosts; use the unattended `ah login` on hosts where the operator manages
> services imperatively. Both drive the same single host daemon (§2.2/§2.3.2);
> neither declares a per-server unit.
>
> In SPIRE, define registration entries so that processes matching `ah server enrollment-agent` and `ah server start` receive the intended SPIFFE IDs. Choose appropriate node/workload attestors (e.g., `x509pop`, cloud IID, k8s) for your environment.

---

## 10) Protocol sketches

### 10.1 Control

```text
stream: CONTROL (uni)
Client (agent) → Server
  Hello{executor_id, version, resources, labels}
  ⟲ Heartbeat{running, load, free_slots}
Server → Client
  Ack{now, config_hash, connection_epoch}   # epoch echoed on every later frame (§6.7.2)
```

### 10.2 OpenTcp (SSH)

```text
stream: TUNNEL (bi)
Server → Agent: OpenTcp{dst = 127.0.0.1:22}
Agent  → Server: OpenTcpOk{}
Then: raw TCP byte‑pump until EOF.
```

### 10.3 RPC (example)

```protobuf
service ExecutorControl {
  rpc LaunchSession(LaunchSessionRequest) returns (LaunchSessionResponse);
  rpc PauseSession(PauseSessionRequest)   returns (ControlAck);
  rpc ResumeSession(ResumeSessionRequest) returns (ControlAck);
  rpc StopSession(StopSessionRequest)     returns (ControlAck);
  rpc CancelSession(CancelSessionRequest) returns (ControlAck);
  rpc DispatchProcess(DispatchProcessRequest) returns (DispatchProcessResponse);
  // Bidirectional; the stream body is the session-socket follower protocol.
  rpc AttachSessionTerminal(stream FollowerFrame) returns (stream RecorderFrame);
}
```

(Tied to a QUIC bi‑stream; either `tarpc` custom transport or length‑prefixed protobuf frames.)

---

## 11) Client ergonomics

### 11.1 SSH via CONNECT (no custom binaries)

`~/.ssh/config`:

```sshconfig
Host w-*
  HostName %h
  Port 22
  ProxyCommand nc -x ap.example.com:443 -X connect %h %p
  HostKeyAlias %h
```

Usage: `ssh ubuntu@w-123`.

### 11.2 Browser terminal

- Open `https://ap.example.com/ui/ssh/w-123` → JWT auth → xterm.js connects to `wss://…/ssh/w-123`.

### 11.3 Task submission

- `ah task run --remote-server https://ap.example.com --executor w-123 ./job.yaml`

---

## 12) Edge cases & notes

- **Client IP visibility on executor:** executor's `sshd` sees `127.0.0.1` because the agent dials localhost. Log real client IP at the server.
- **Rate limiting & DoS:** apply per‑user/rate policies at CONNECT/WebSocket handlers.
- **Large file copy over RPC:** prefer SSH `scp`/`sftp` through the tunnel, or dedicated artifact storage.
- **Firewalling on executors:** `sshd` can be bound to `127.0.0.1` only; agent is the only path in.

---

## 13) Milestones

1. Minimal: agent QUIC connect; hello/heartbeat; CONNECT handler; SSH tunnel.
2. RPC v0: `LaunchSession`/`StopSession`; placement by label.
3. Web terminal (russh client + xterm.js).
4. Policy engine & hardened allow‑lists; production SPIRE rollout.

---

## 14) Appendix: Crates & libs we’ll use

- **QUIC:** `quinn`
- **TLS:** `rustls`
- **SPIFFE Workload API (Rust):** `spiffe` crate for fetching SVIDs/bundles.
- **HTTP/HTTPS server:** `axum` on `hyper`
- **WebSocket:** `axum::extract::ws` (or `axum-tungstenite`)
- **SSH (server‑side client for web):** `russh`
- **Framing/IDL:** `prost` (Protobuf) or `serde`+`cbor`
- **Async runtime:** `tokio`

That’s the blueprint. Next step: pick the framing (tarpc vs protobuf), then stub the QUIC control loop and a CONNECT handler, and wire a trivial `LaunchSession` RPC.

## Implementation

- [`crates/ah-rest-server/src/handlers/executor_enrollment.rs`](../crates/ah-rest-server/src/handlers/executor_enrollment.rs): Server-side enrollment handler and token verification
- [`crates/ah-cli/src/server/enrollment_agent.rs`](../crates/ah-cli/src/server/enrollment_agent.rs): Executor enrollment agent CLI command and lifecycle
- [`crates/ah-enroll-config`](../crates/ah-enroll-config): Enrollment configuration profile structures and credentials store
- [`crates/ah-fleet-orchestrator`](../crates/ah-fleet-orchestrator): Fleet orchestrator managing enrolled executor instances

## Key Integration Tests

- [`crates/ah-rest-server/tests/executor_enrollment.rs`](../crates/ah-rest-server/tests/executor_enrollment.rs): End-to-end executor enrollment, token handshake, and registration
- [`crates/ah-cli/tests/enrollment_daemon_control_socket.rs`](../crates/ah-cli/tests/enrollment_daemon_control_socket.rs): Enrollment agent control socket interactions and state propagation
- [`crates/ah-cli/tests/enrollment_daemon_perms.rs`](../crates/ah-cli/tests/enrollment_daemon_perms.rs): Permission validation and access boundaries for enrolled workers
- [`crates/ah-cli/tests/enrollment_daemon_reconnect.rs`](../crates/ah-cli/tests/enrollment_daemon_reconnect.rs): Reconnection resilience and backoff during transient network drops
