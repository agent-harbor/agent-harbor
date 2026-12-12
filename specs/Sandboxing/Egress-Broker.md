---
title: Configurable Egress Broker
status: draft
last_updated: 2026-12-06
---

# Configurable Egress Broker

## Implementation Status

- Status: Partial (`⚠`): implemented (`✓`) but for who arms the broker for a
  `brokered` sandbox spec (§ Who arms the broker), which is planned (`☐`):
  SBP-M4 deliverables Q5 (a)–(c) in
  [2026-09-29-Sandbox-Profiles.milestones.org](../../milestones/2026-09-29-Sandbox-Profiles.milestones.org)
- Arming for a `brokered` sandbox spec (§ Who arms the broker): `☐`
- Core Egress Broker engine: `✓` ([`crates/ah-egress-broker`](../../crates/ah-egress-broker))
- Session supervision & approval integration: `✓` ([`crates/ah-session-supervision`](../../crates/ah-session-supervision))

---

## Overview

The **Egress Broker** lets an Agent Harbor session grant an agent _scoped,
auditable, human-approved, on-the-fly_ access to a network **domain**. It is the
egress analog of the [Sudo Broker](Sudo-Broker.md): instead of forbidding all
undeclared network access (the safe-but-limiting deny-by-default of the EX8b
in-netns DNS egress allowlist) or opening the network wide (dangerous), the
broker surfaces a human approval request — reusing the **same approval plumbing
as the sudo broker and the sandbox's dynamic filesystem-access requests** — and,
on approval, opens egress to exactly that host.

One launch flag turns the broker on:

- `--allow-dynamic-domains` — the agent may _request_ additional network domains
  at runtime via `ah agent request-domain`; each request blocks until a human
  approves or denies it.

The flag (or the equivalent config key / env var) **arms the broker**, and so
does a sandbox spec with `network = brokered` (§ Who arms the broker). When
armed, the agent's environment is set up so it can reach the broker, and the
agent's prompt is augmented to tell it how to request domains it does not yet
have.

This document is the design spec. Implementation progress is tracked in
[Egress-Broker.milestones.org](../../milestones/Sandboxing/Egress-Broker.milestones.org). This milestone
(EG0) realizes the human-in-the-loop egress expansion foreshadowed by
[Local Sandboxing on Linux](Local-Sandboxing-on-Linux.md) (D5) and the EX8b
DNS-informed dynamic allowlist in
[Extensions milestones](../../milestones/2026-09-25-Extensions.milestones.org).

## Goals

- Let agents reach _specific_ additional hosts without granting blanket network.
- Make every dynamic egress grant **explicit, human-approved, and audited**.
- Reuse the existing dynamic-access **approval plumbing** (the generic
  `PendingRegistry` request bus + notification routing + TUI/WebUI/REST surfaces)
  rather than building a second approval system — the sudo approval bus is
  request-type-generic precisely so the egress broker can share it.
- Reuse the existing **EX8b in-netns filtering resolver** as the enforcement
  point: a grant is applied by widening its running allowlist, and the "denied"
  signal already exists (a non-allowlisted host returns `NXDOMAIN`).

## Non-Goals

- Replacing the deny-by-default egress model. The broker decides **whether a
  host becomes reachable**, not what the agent does with the connection.
- SNI/TLS-level verification. Like EX8b, a grant authorizes the resolved _IPs_
  keyed on the _name the guest asked for_; the transparent SNI-inspecting proxy
  (D5 path 1 / Sandbox-Profiles brokered egress) remains the ultimate hardening
  tier.
- Per-connection mediation. The broker operates at the domain-grant boundary.

## Terminology

| Term                | Meaning                                                                                              |
| ------------------- | ---------------------------------------------------------------------------------------------------- |
| **Broker**          | The per-session policy/approval engine + transport that mediates dynamic domain requests.            |
| **Arm / Armed**     | The broker is active: the agent may request domains and requests route to a human.                   |
| **Approval bus**    | The generic request/decision channel reused verbatim from `ah-sudo-broker` (`PendingRegistry`).      |
| **Grant**           | An approved domain, applied by admitting the host to the running allowlist.                          |
| **Resolver**        | The EX8b in-netns filtering DNS resolver that enforces the allowlist and populates the nftables set. |
| **Control channel** | The trusted, capability-authenticated fd the broker sends `AddHost` grants to the resolver over.     |

## User Stories

### US-001: On-the-fly domain request [status:proposed]

**As a** developer who can't predict every host an agent will need
**I want** the agent to _ask_ for a domain when it discovers it needs one, and to
approve it with full context (host + reason)
**So that** I stay in control of egress while the agent stays unblocked.

```
ah claude --allow-dynamic-domains "add the new payments SDK"
# → a hostname fails to resolve inside the sandbox (NXDOMAIN); the agent runs:
#     ah agent request-domain --host api.stripe.com \
#         --reason 'the payments SDK fetches its API schema from api.stripe.com'
# → I see an approval dialog and click Approve (or Deny).
# → on approval the agent retries; the host now resolves and egress is open.
```

## Architecture

### Component map

```
                          ┌──────────────────────────────────────────┐
   agent process          │            Agent Harbor session          │
  ┌───────────────┐       │                                          │
  │ connect()     │       │   ┌──────────────────────────────────┐   │
  │  → NXDOMAIN   │       │   │   EX8b in-netns filtering resolver│   │
  │  (deny signal)│       │   │   (mutable AllowlistMatcher)      │   │
  └───────────────┘       │   │        ▲  AddHost{host}           │   │
  ┌───────────────┐  the  │   │        │  (control channel, fd)   │   │
  │ ah agent      │  ONE  │   │  ┌─────┴────────────────────────┐ │   │
  │ request-domain│  sudo │   │  │   Request Broker             │ │   │
  │  (Domain kind)│  sock │   │  │   (ah-sudo-broker, one sock) │ │   │
  └───────────────┘──────────▶│  │  - verify peer creds         │ │   │
                          │   │  │  - RequestKind::Domain →     │ │   │
                          │   │  │    raise DomainApprovalReq   │ │   │
                          │   │  │        │                     │ │   │
                          │   │  │        ▼ (reused approval bus)│ │   │
                          │   │  │  ┌───────────────────┐        │ │   │  TUI dialog
                          │   │  │  │  PendingRegistry  │────────────────▶ WebUI inbox (EG1)
                          │   │  │  └─────────┬─────────┘        │ │   │  REST endpoints
                          │   │  │            │ Decision         │ │   │
                          │   │  │            ▼ grant application │ │   │
                          │   │  │      AddHost{host} ───────────────┘ │
                          │   │  └──────────────────────────────┘ │   │
                          │   └──────────────────────────────────┘   │
                          └──────────────────────────────────────────┘
```

### Trust boundary

The agent is **untrusted**. The broker, the approval surfaces, and the resolver
control channel are **trusted**. The broker never trusts the agent's claim about
who it is: it captures the connecting peer's credentials (`SO_PEERCRED` /
`getpeereid`) itself and denies an unverifiable peer. The resolver control
channel is a **capability** — an inherited fd the guest never holds — so the
guest cannot self-grant egress even if it could reach the broker socket. Every
transport/decider/grant error **fails closed** (deny).

### One request socket (EG2a)

There is exactly **one** guest↔host request socket per session — the sudo
broker's `AH_SUDO_SOCKET` (a 0600 socket in a 0700 runtime dir). A domain request
rides that socket as a tagged `ah_sudo_broker::RequestKind::Domain` (a sudo
request is `RequestKind::Sudo`); the server dispatches on the discriminant. A
domain request passes **no** file descriptors, skips the FD-count check and the
sudo policy engine, raises a `DomainApprovalRequest` on a
`PendingRegistry<DomainApprovalRequest>`, and applies an approval via an
`EgressGrantSink`. There is **no** separate `AH_NET_REQUEST_SOCKET` and no
separate egress broker process — `ah-egress-broker` is now only the thin
sandbox-aware bridge (the `ControlSocketGrantSink` + the `request-domain`
client). The broker is armed when the sudo vertical **or** the domain knob is on,
or the launch's sandbox spec is `brokered` (§ Who arms the broker);
a domain-only session binds the socket, serves only domain requests (sudo is
denied by the empty policy), and never takes a sudo credential.

### Reused subsystems

| Need                      | Reused component                                                                                                      |
| ------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| Request transport/socket  | `ah_sudo_broker` transport: the ONE `AH_SUDO_SOCKET`, `RequestKind::{Sudo,Domain}`, and the peer-cred capture.        |
| Approval request/decision | `ah_sudo_broker::approval`: the request-type-generic `ApprovalDecider` / `PendingRegistry` / `ApprovalOutcome`.       |
| Peer verification         | `ah_sudo_broker::peer_identity` (`SO_PEERCRED` / `getpeereid`).                                                       |
| Enforcement point         | EX8b `sandbox_core::process::dns_filter` — the in-netns filtering resolver, nftables dynamic sets, and matcher.       |
| CLI flags + config        | `AgentStartArgs` / `CommonAgentFlags`, `ah-config-types::network::NetworkAccessConfig`, the config-precedence loader. |
| Prompt augmentation       | The agent system-prompt/preamble assembly used for the sudo broker and other feature toggles.                         |

## The config knob

A new `[network]` section, following the standard precedence (CLI > `--config` >
env > repo-user > repo > user > system) and dash/`AH_`-underscore mapping:

```toml
[network]
allow-dynamic-domains = false           # AH_NET_ALLOW_DYNAMIC_DOMAINS
```

| Flag                      | Config key                      | Env var                        | Meaning                                           |
| ------------------------- | ------------------------------- | ------------------------------ | ------------------------------------------------- |
| `--allow-dynamic-domains` | `network.allow-dynamic-domains` | `AH_NET_ALLOW_DYNAMIC_DOMAINS` | Permit runtime `request-domain`; arms the broker. |

Supplying nothing (the default) leaves the dynamic-domain request path
unavailable to a launch whose sandbox spec is not `brokered` — no env / prompt
change and no behavior difference from a session that never heard of the
egress broker.

### Who arms the broker

Every launch whose resolved sandbox spec has `network = brokered`
([Sandbox-Spec § Backend admission](Sandbox-Spec.md#backend-admission)) runs
the egress broker, whichever command launches the sandbox; so does a session
launched with `network.allow-dynamic-domains`. A brokered spec has no direct
egress, so the broker is its only route out.

- **Under a session** (`ah agent start`, and a task's workflow operations,
  which `ah sandbox` launches for the task's session): the launch arms the
  session's broker without `--allow-dynamic-domains`, and its domain requests
  go to that session's approval queue: the TUI dialog, the WebUI inbox and the
  session's REST endpoints (§ UI routing).
- **Standalone `ah sandbox`**: the launch arms a broker of its own and asks
  for each domain request in its own terminal.
- **Nobody to approve**: a brokered launch with no session and no terminal
  (no TTY, as in CI) is refused before it starts with
  `sandbox_field_not_enforced`, naming `network`.

### Security-critical: the monotonic policy floor

Unlike the sudo knob, `network.allow-dynamic-domains` is **security-critical and
participates in the monotonic policy floor**
([Configuration](../Configuration.md) §"Security-critical keys and the monotonic
policy floor"), exactly like the egress-carrying Extensions in `extensions.default`.
Because granting a domain **widens egress**, a lower-trust scope
(repo / repo-user) may _narrow_ the permission (turn it off) but must **not**
self-grant a broader dynamic-domain capability than the user/org floor allows. It
is registered in `SECURITY_CRITICAL_KEYS` and reported by
`ah config --explain-security`. This is the one place the egress broker is
stricter than the sudo broker.

## Session modification

When the broker is armed (the domain knob is on or the sandbox spec is
`brokered`, via the unified `ArmedBroker::arm`), the agent launch path:

- **Env**: exports the ONE request socket `AH_SUDO_SOCKET` (shared with the sudo
  broker; `ah agent request-domain` resolves it from there) and
  `AH_NET_ALLOW_DYNAMIC_DOMAINS=1` as the domain-knob marker, injected by the same
  last-wins env mechanism the sudo broker uses. There is no separate
  `AH_NET_REQUEST_SOCKET` (removed in EG2a).
- **Prompt preamble**: prepends a "Network access:" block, assembled by the same
  preamble mechanism the sudo broker uses:

  ```
  Network access:
  - This environment restricts outbound network access. Some hosts are
    reachable directly; others require approval.
  - If a hostname fails to resolve (NXDOMAIN) or a connection is refused,
    you may request access to that domain:
      ah agent request-domain --host <fqdn> --reason '<why you need it>'
    This blocks until a human approves or denies. If approved, retry the
    connection (the host now resolves and its egress is allowed).
  - Only request domains you actually need, and give a specific reason.
  ```

- **No PATH shim needed**: unlike sudo, egress has a built-in deny signal — the
  EX8b resolver returns `NXDOMAIN` for a non-allowlisted host. That IS the
  "sudo: denied" equivalent, so no `sudo`-stand-in shim is required.

Disarmed (the default) the launch path makes none of these changes.

## The ask: `ah agent request-domain`

A new `AgentCommands::RequestDomain` subcommand:

```
ah agent request-domain --host <fqdn> --reason <text> [--cwd <dir>] [--json]
```

- Resolves the ONE request broker socket from `AH_SUDO_SOCKET` (set in the agent
  env when armed). If unset/disabled, exits non-zero with a clear message.
- Sends a `RequestKind::Domain` (carrying the human-facing `--reason`) over that
  socket, which the broker raises as a `DomainApprovalRequest` on the approval bus
  and **blocks**.
- Returns when the user decides:
  - Approved → exit `0`, prints the grant note. The broker has applied the grant,
    so the agent's **retried** connection succeeds. (`request-domain` grants
    egress; it does not perform the connection — the agent retries it itself.)
  - Denied → exit non-zero with the denial reason.
- `--json` emits a structured result for programmatic agent parsing.

## Approval bus integration

A domain approval reuses the sudo broker's request/decision channel verbatim. The
only egress-specific payload is the request struct — the sudo broker's
`ApprovalDecider` / `PendingRegistry` / `MockDecider` / `Gate` / `RequestIdSource`
/ `ApprovalOutcome` are generic over the request type:

```rust
pub struct DomainApprovalRequest {
    pub id: u64,
    pub session_id: String,
    pub requester: PeerIdentity,   // verified, never agent-reported
    pub host: String,              // normalized fqdn / *.suffix
    pub reason: Option<String>,    // from request-domain --reason
    pub cwd: String,
}
```

It drops the `run_as` / `armed` OS-credential fields of `SudoApprovalRequest` — a
domain grant needs no OS credential. It is routed exactly like a filesystem
`AccessRequest` or a `SudoApprovalRequest`; the concrete surfaces (TUI dialog,
WebUI inbox, REST endpoints) land in **EG1** and bridge to the same
`PendingRegistry` `list_pending` / `resolve` seam.

## Grant application (the new enforcement plumbing)

Grant application is the one piece the sudo broker has an OS-credential analog of
(`session_store.record` + `sudo -v`) but that egress lacked. EX8b's filtering
resolver compiled its allowlist once and had no runtime control channel; EG0 adds
one:

- The resolver's `AllowlistMatcher` is wrapped in an `RwLock` and gains an
  add-only `add(host)` method (a grant can only **widen** the allowlist, never
  narrow it).
- The resolver accepts an optional **control channel** (`ResolverConfig::control_fd`,
  threaded from `ProcessConfig::resolver_control_fd`): one end of a `socketpair`
  the trusted launcher creates. A control thread reads newline-delimited
  `ResolverControlMessage`s (`add-host <fqdn>`) and applies each via
  `matcher.write().add(host)`. The DNS loop reads the matcher under the lock, so
  a grant takes effect on the guest's next lookup.
- On approval (`Allow` / `AllowPersist{Session}`), the broker's `EgressGrantSink`
  sends `AddHost{host}` over the control channel — the analog of sudo's
  `session_store.record`. The resolver then, on the guest's next lookup of that
  host, forwards upstream and populates the nftables dynamic set, so the retried
  connection succeeds.

### Why the guest cannot self-grant

The control channel is authenticated by **capability, not by port or path**. It
is an inherited fd created before the guest `exec`; the guest `exec`s with only
stdin/stdout/stderr and the fd is `CLOEXEC`, so the guest never holds it and
cannot reach it — even under single-UID user-namespace mapping where
`SO_PEERCRED` cannot distinguish the guest from the resolver. Reachability _is_
the authorization; only the broker/supervisor holding the peer end may send
`AddHost`. A grant-application failure fails closed: the broker denies the request
rather than telling the agent egress is open when it is not.

## Base allowlist: the agent's own LLM endpoint is always included (EG3)

The deny-by-default egress firewall must not break the very agent it protects. Its
base nftables ruleset (`policy drop`) permits only netns loopback, the resolver's
marked upstream DNS, and granted IPs — so on its own it would also block the
agent's LLM traffic, leaving a sandboxed agent unable to reach its model and
non-functional.

Therefore, whenever the egress firewall is active — a third-party Extension clamp, OR
`--allow-dynamic-domains`, which forces deny-by-default even with an empty
Extension-declared host list — the launcher (`agent::start`) **always seeds the base
egress allowlist (`ProcessConfig::egress_allowlist_hosts`) with the agent's own
LLM endpoint host**, alongside any Extension-declared MCP hosts. The in-netns
filtering resolver then resolves that host and admits its IPs into the nftables
set exactly as it does for a runtime-granted host — the mechanism is the base
allowlist, not a special-case IP rule, so it tracks CDN/IP rotation on every
re-resolution.

The LLM endpoint host is determined from the launch config, first authoritative
source wins:

1. An explicit endpoint override (`--llm-api`, `--llm-api-proxy-url`, or an
   account whose provider sets `api_server` — e.g. the LLM API Proxy URL in tests,
   a custom gateway in production): that URL is exactly where the agent connects.
2. Otherwise a base-URL env var the launcher injected for a non-default provider
   (`ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL` / `OPENAI_API_BASE` / `CODEX_API_BASE`
   / the Gemini base-url envs).
3. Otherwise the agent's default provider endpoint (`api.anthropic.com` for
   Claude, `api.openai.com` for Codex, ...).

This stays **minimal and does not weaken confinement**: only the agent's own LLM
endpoint is always-allowed. Every OTHER host still requires an Extension declaration
or a runtime domain grant. The LLM host is added **only when the firewall is
active** — a plain open-network launch is never silently forced onto the
deny-by-default dynamic path (a non-empty host list is one of the two triggers for
that path). And it is **fail-closed**: if the LLM endpoint host cannot be
determined while the firewall is active, egress is NOT opened to a fallback wide
network — the launcher logs a warning and the agent surfaces the reachability
failure honestly.

<!-- cspell:ignore MACSB -->

The macOS default sandbox mirrors this allowance (MACSB-AREQ2 in
[Local-Sandboxing-on-macOS.md](Local-Sandboxing-on-macOS.md)), from the same
endpoint sources in the same order. Seatbelt cannot name a remote host, so a
loopback endpoint is admitted by its port in the profile and a remote one
through a host-side `CONNECT` relay that tunnels only to the endpoint's host,
resolved on the host for each tunnel.

## Installing the firewall under the production non-root uid_map (EG4)

The deny-by-default firewall is installed from the sandbox grandchild (which owns
its user + network namespace and therefore holds `CAP_NET_ADMIN` over the netns).
Loopback (`ip link set lo up`) and the nftables ruleset (`nft -f -`), plus the
resolver's dynamic-set population (`nft add element`), are installed by
**exec'ing** the external `ip`/`nft` binaries.

Production launches map the caller's real, **non-zero** uid to itself
(`uid_map = "<uid> <uid> 1"`, so `getuid()` inside the sandbox is the real user's,
not 0). Linux zeroes a process's permitted + effective capability sets when a
**non-root euid** `execve`s a binary carrying no file capabilities. So although
the grandchild's in-process syscalls (mounts, `SO_MARK`) succeed, an exec'd
`ip`/`nft` would lose `CAP_NET_ADMIN` and fail closed with `Operation not
permitted` (`RTNETLINK` for loopback; `cache initialization failed` for nft) —
which aborted every real `ah <agent> --sandbox --allow-dynamic-domains` session.

The fix raises `CAP_NET_ADMIN` into the **ambient** capability set of the forked
`ip`/`nft` child (a `Command::pre_exec` step:
`capget` → add to inheritable via `capset` →
`prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_RAISE, CAP_NET_ADMIN)`). Ambient
capabilities survive an `execve` that performs no uid transition and are added to
the exec'd program's permitted + effective sets, restoring the capability the
direct-syscall path already had. The nftables ruleset text is unchanged
(deny-by-default semantics identical). The raise is scoped to those short-lived
helper processes only — the guest command's exec path independently clears all
ambient caps, drops the bounding set, and locks securebits, so nothing leaks to
the sandboxed workload — and stays **fail-closed** (a failed raise aborts the
session rather than running with an open network). The regression is guarded by
`verify_egress_firewall_installs_under_nonroot_uid_map`, which drives the exact
production uid mapping (not the ns-root `uid_map: None` the other e2e cells use).

### Which helpers run, and the resolver's confinement

The ambient raise hands `CAP_NET_ADMIN` to whatever program is executed. That
program must therefore be the one the launcher chose, never one the workload
can place.

- **Helpers run by absolute path, resolved before the fork.**
  `ProcessManager::launch` resolves `ip`, `nft` and `slirp4netns` once, in the
  launcher, before the sandbox exists
  ([`process/network_helpers.rs`](../../crates/sandbox-core/src/process/network_helpers.rs)),
  and carries the absolute paths to the setup in its payload.
  - **Search order.** The absolute entries of the launcher's `PATH`, then
    `/run/current-system/sw/bin`, `/usr/sbin`, `/usr/bin`, `/sbin` and `/bin`.
  - **What qualifies.** Every directory entry that leads to the program,
    symlinks included, must be controlled by root:
    - owned by root, or, in a nested user namespace, by the overflow uid that
      stands for an unmapped owner;
    - not writable by others;
    - writable by its group only when sticky (`/nix/store`).
  - **Never run.** A helper in `~/.local/bin`, under `/tmp`, or in a
    single-user Nix store. A launch that needs a helper and finds none fails
    closed, and names the candidates it skipped.
  - **How they run.** The setup, the resolver and the host-side `slirp4netns`
    execute only those paths. `argv[0]` is the tool's name, and the environment
    is only `PATH=/run/current-system/sw/bin:/usr/sbin:/usr/bin:/sbin:/bin` and
    `LC_ALL=C`.
  - **Why.** All three used to be executed by bare name, from the `PATH` the
    workload shares. A planted `nft` then ran with `CAP_NET_ADMIN` on the next
    allowed lookup, and could delete the egress and host-loopback tables.
- **The resolver keeps `CAP_NET_ADMIN` alone.** The resolver is forked before
  the guest's capability hardening, so it starts as the namespace's
  full-capability root.
  - **When it confines itself.** After it has bound its port, which needs
    `CAP_NET_BIND_SERVICE`. That is before it signals readiness or starts a
    thread ([`process/resolver_confinement.rs`](../../crates/sandbox-core/src/process/resolver_confinement.rs)).
  - **What it keeps.** `CAP_NET_ADMIN` alone in its bounding, permitted and
    effective sets. Its ambient and inheritable sets are empty, and
    `NO_NEW_PRIVS` is set. It needs `CAP_NET_ADMIN` for `SO_MARK` on its
    upstream socket, and to hand to its `nft` child.
  - **On failure.** A confinement it cannot verify fails the session closed.

Tests: `process::dns_hardening_tests` in sandbox-core covers three things:
planted `ip`, `nft` and `slirp4netns` first on `PATH` never run; the
resolver's capability sets and `NO_NEW_PRIVS`; an allowed lookup still admits
its answer, both as the namespace's root and as a non-root uid that keeps its
namespace's capabilities (the production uid map's shape).
`process::network_helpers::tests` covers which entries qualify.

## Security considerations

- **Peer verification**: every request is checked with `SO_PEERCRED` /
  `getpeereid`; an unverifiable peer is denied.
- **Host validation**: the requested host is normalized and validated (rejecting
  whitespace, control characters, a scheme `/`, or `..`) before it could reach
  the resolver control channel.
- **Capability-authenticated control channel**: the guest cannot forge or reach
  the resolver control fd, so it cannot self-grant egress.
- **Monotonic floor**: a lower-trust scope may only _narrow_ the
  `allow-dynamic-domains` capability, never raise it above the user/org floor.
- **Add-only allowlist**: grants can only widen egress; a dropped control channel
  never narrows the allowlist, and a still-non-allowlisted host stays `NXDOMAIN`.
- **Grants widen names, never inward**: a granted name, the `*` grant included,
  resolves through the same DNS-rebinding filter as a declared one: its
  internal answers (private, loopback, link-local, unique-local, the host's
  networks, slirp4netns's `10.0.2.0/24`) are dropped and never admitted. Only
  the launch's private destinations make an exception (the user's file and
  the launcher's own), and no grant reaches them
  ([Local-Sandboxing-on-Linux § 7](Local-Sandboxing-on-Linux.md#7-networking-requirements),
  "Internal answers are refused").
- **Minimal base allowlist (EG3)**: the only host the base allowlist always adds
  is the agent's OWN LLM endpoint (so a sandboxed agent can function); every other
  host still requires an Extension declaration or a runtime grant. The LLM host is
  added only when the firewall is active, and its absence fails closed (egress is
  not opened to a wide-network fallback).
- **Fail-closed**: any broker/decider/grant/transport error denies the request.
- **Trusted network helpers (EG4)**: `ip`, `nft` and `slirp4netns` run only
  from absolute paths reached through root-controlled entries. The launcher
  resolves them before the sandbox exists, never by name from a `PATH` the
  workload can write. The resolver holds `CAP_NET_ADMIN` alone, under
  `NO_NEW_PRIVS`.

## UI routing (EG1)

EG0 lands the core vertical (config knob, session modification, `request-domain`
CLI, the broker + reused approval bus, and the resolver control channel + grant
application). The concrete human-approval **surfaces** — the TUI approval dialog,
the WebUI notification inbox, and the session-scoped REST endpoints
(`GET/POST …/domain-approvals`) — land in **EG1**, mirroring the sudo broker's
M4–M6. A parked domain request reaches those surfaces, and the decision reaches
the broker, along the sudo broker's approval transport
([Sudo-Broker.md § Approval transport](Sudo-Broker.md#approval-transport),
_approved 2026-12-05 by ZK_): the broker runs in the agent's launcher on the
agent's host, the request travels as an `approval_required` session event of
`category` `egress` (`request` `egress:<id>`, `summary` the domain and port)
and is listed as a `security_approval` item with `gate: 'egress'`, and a
person's `POST /api/v1/sessions/{id}/domain-approvals/{requestId}/decision`
travels back through the session's daemon and recorder to the broker. Threading the resolver control channel into every production
sandbox launch path (so an approved grant opens egress in the real CLI session,
not only in the end-to-end proof) is likewise completed in EG1; until then the
non-test launch path arms the broker and parks requests, and grant application
fails closed when the control channel is not wired.

## References

- [Sudo Broker](Sudo-Broker.md) — the sibling broker whose approval bus and
  session-modification pattern this clones.
- [Local Sandboxing on Linux](Local-Sandboxing-on-Linux.md) — the D5 egress
  investigation and the sandbox netns model.
- [Extensions](../Extensions.md) and [Extensions milestones](../../milestones/2026-09-25-Extensions.milestones.org) —
  the DNS-informed dynamic egress allowlist this builds on.
- [Configuration](../Configuration.md) — config precedence and the monotonic
  policy floor for security-critical keys.
- [Prompt Engineering](../Prompt-Engineering.md) — the preamble injection point.

---

## Implementation

- [`crates/ah-egress-broker`](../../crates/ah-egress-broker): Dynamic domain request handling, firewall filter arming, and pending request registry.
- [`crates/ah-session-supervision`](../../crates/ah-session-supervision): Human-in-the-loop approval bus and session state propagation.

## Key Integration Tests

- [`crates/ah-egress-broker/tests`](../../crates/ah-egress-broker): Dynamic domain approval, resolver control channel, and fail-closed timeout tests.
