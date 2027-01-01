# Sandbox Profiles

## Overview

A sandbox isolates one execution (an agent session, a task, an `ah sandbox`
command) from the host. This document is the entry point for how a sandbox is
**chosen and described**: the sandbox kinds, named sandbox profiles (reusable
presets), the resolved sandbox spec the backends consume, and the named,
versioned confinement profile required for third-party work. It holds the
initiative's requirements and routes to the detail specs:

- [Sandbox Spec](Sandboxing/Sandbox-Spec.md): the resolved `SandboxSpec` domain
  type, the reduction of flags and configuration to it, backend admission.
- [Sandbox Profile Catalog](Sandboxing/Sandbox-Profile-Catalog.md): named
  profiles in configuration and the database, built-ins, resolution, editing
  projections and write targets.
- [CLI: sandbox selection flags](CLI/sandbox.md#planned-changes-sandbox-profile-selection-and-shared-flags):
  the flags every launching command shares.
- [Agent-Harbor-Sandboxing-Strategies](Sandboxing/Agent-Harbor-Sandboxing-Strategies.md)
  and the per-OS `Local-Sandboxing-on-*` specs: how each platform isolates.

## Implementation Status

| Component                                                                       | Status | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| ------------------------------------------------------------------------------- | ------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Native local sandboxes (Linux, macOS, Windows)                                  | ✓      | [`sandbox-core`](../crates/sandbox-core), [`ah-sandbox-macos`](../crates/ah-sandbox-macos), [`ah-sandbox-windows`](../crates/ah-sandbox-windows)                                                                                                                                                                                                                                                                                                                                                               |
| `devcontainer` and `vm` kinds for agent launches                                | ✓      | `ah agent start` and the direct launchers only                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| Kind selection consistent across commands                                       | ✓      | SBP-M3; see [Selection per command](#selection-per-command)                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `[[sandbox-profile]]` config entries                                            | ⚠     | Deprecated; read by the catalog as the keyed form with a warning                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `SandboxSpec` domain type, profile catalog and resolver                         | ✓      | [`ah-domain-types::sandbox`](../crates/ah-domain-types/src/sandbox.rs), [`ah-config-types::sandbox_profiles`](../crates/ah-config-types/src/sandbox_profiles.rs) (SBP-M1, SBP-M2); every launching command calls the resolver (SBP-M3)                                                                                                                                                                                                                                                                         |
| Shared selection flags, launch paths on the resolver                            | ✓      | SBP-M3: every launching CLI command; backend admission (SBP-M4..M6) and server-routed tasks are open                                                                                                                                                                                                                                                                                                                                                                                                           |
| `third_party_native_minimal_v1`: artifact, gate, Linux realization              | ✓      | [`conformance.rs`](../crates/ah-sandbox/src/conformance.rs), [`grant_router.rs`](../crates/ah-sandbox/src/grant_router.rs), [`sandbox-third-party-profile`](../crates/sandbox-third-party-profile). Requires **Landlock ABI 4 or later**: below it `CONNECT_TCP` cannot be restricted, so the profile refuses to establish rather than run with a weaker boundary                                                                                                                                              |
| `third_party_native_minimal_v1`: launcher routing                               | ☐      | No launcher calls `route_third_party_grant` or `establish` yet, so native routing of third-party grants is unreachable (fail-closed)                                                                                                                                                                                                                                                                                                                                                                           |
| `third_party_native_minimal_v2`: artifact, gate, router rule, Linux realization | ✓      | Department SaaS Connectors M8 slice D: [`ThirdPartyProfile` and the `_v2` constants](../crates/ah-sandbox/src/conformance.rs), `select_third_party_confinement` in [`grant_router.rs`](../crates/ah-sandbox/src/grant_router.rs), `third_party_confinement_profile_floor` in [`policy_floor.rs`](../crates/ah-config-types/src/policy_floor.rs), `ProfileRequest::with_connector_listener_tcp_port` and the `confined-v2` probe role in [`sandbox-third-party-profile`](../crates/sandbox-third-party-profile) |
| `third_party_native_minimal_v2`: applied to an approved call                    | ☐      | No approved-call executor applies it yet (M8 slice I); it is never a configured profile                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `third_party_native_minimal_v1`: macOS and Windows                              | 🚧     | The gate is implemented for all three platforms, but no Seatbelt profile and no Hyper-V/VM container is measured yet, so neither platform can produce a conformance artifact and native third-party routing stays disabled there. That is the fail-closed behaviour the gate specifies                                                                                                                                                                                                                         |

Known gaps in the Linux realization, stated here rather than left to be discovered:

- **No PID namespace, and therefore no private `/proc`.** `CLONE_NEWPID` takes effect only
  for children created after the `unshare`, so a process that unshares it is not itself in
  the new namespace; obtaining one correctly needs a `clone`-then-`exec` that belongs to the
  launcher. `/proc` is consequently granted read-only, which lets a confined process read
  `/proc/<pid>/*` for processes **at its own uid**. Cross-uid `/proc` is still refused by the
  kernel.
- **The `seccomp` filter is a deny filter, not a default-deny allowlist.** It refuses the
  escape-relevant syscall surface (`ptrace`, `process_vm_readv`, `setns`, `mount`, `bpf`, the
  keyring calls, …) with a default of `ALLOW`. On `x86_64` it kills a process that issues an
  x32 syscall number, as it kills one that issues another architecture's. A true allowlist
  must enumerate every syscall a modern language runtime issues, and a missing entry is a
  `SIGSYS` in production rather than a refused operation. The filter is defence-in-depth _inside_ the boundary; the
  boundary itself is Landlock plus the network namespace, both of which are default-deny by
  construction.

## Requirements

Stated and confirmed by the developer on 2026-10-09 (SBP-REQ1 to SBP-REQ6); SBP-REQ7 is the operator's decision of 2026-12-09.
SBP-REQ8 rests on that decision. The default sandbox's network is the operator's decision of 2026-12-04.

### SBP-REQ1: Define a sandbox configuration once, reuse it by name

A user defines a named sandbox configuration once and selects it by name from
every launch surface: CLI commands, scheduled tasks, trigger bindings, execution
profiles and delegated agents (for example, agents reacting to user-submitted
issues, news, or social posts about the product). Rationale: the same isolation
policy is otherwise re-entered, and drifts, per consumer. Observed: one name
selected from two surfaces yields the same effective sandbox.

### SBP-REQ2: Profiles can be stored in the database through the existing configuration layer

Non-negotiable constraint: database-held profiles use the existing
[database configuration source](Configuration.md#database-configuration-source),
not a dedicated store. Rationale: that layer already provides scopes,
precedence, pins and provenance. Observed: a profile defined at the org layer
resolves for a workspace with no file defining it.

### SBP-REQ3: Users edit profiles through UI projections with a known write target

A user edits profiles in the UI and, before saving, sees where each value is
defined and which layer the edit will be written to. Rationale: in a layered
configuration the hard part of editing is deciding where the write goes.
Observed: the editor names the target layer before every save.

### SBP-REQ4: Commands behave consistently

The same sandbox selection and settings produce the same effective sandbox on
every command that launches work (`ah sandbox`, `ah agent start`, the direct
launchers, `ah task`). A setting that a backend cannot enforce is refused, never
ignored. Rationale: today each command accepts its own values with its own
defaults. Observed: a cross-command parity test.

### SBP-REQ5: Sandbox settings are domain types, separate from the configuration system

Non-negotiable constraint: CLI flags and configuration are reduced at the edge
to validated domain data structures, and the core sandbox and execution modules
operate only on those, without depending on the configuration system.
Rationale: keeps the core testable and stops configuration details leaking into
it. Observed: a dependency-boundary test over `cargo metadata`.

### SBP-REQ6: No external sandbox tools

Non-goal / non-negotiable constraint: no sandbox kind or backend wraps an
external sandbox tool (Firejail, bubblewrap). On Linux, `local` is the native
sandbox tailored for Agent Harbor (`sandbox-core`). Operator's decision of
2026-10-09: bubblewrap was retired by
[Bwrap-Retirement](../milestones/2026-09-29-Bwrap-Retirement.milestones.org)
and Firejail is likewise not wanted, so a `firejail` or `bwrap` kind or backend
still named by a spec or milestone is something to remove, not to implement.
Rationale: the native sandbox is purpose-built for this threat model, and
external, often setuid, tools add dependencies and attack surface. Observed: no
such kind in the schema or code.

### SBP-REQ7: Whether a sandboxed process may use Agent Harbor's own surfaces is a permission of its profile

The operator's decision of 2026-12-09 (relayed by ah-status-row): "I'm not
fully sure that agents should be restricted. Giving them the right to fully
interact with agent harbor may be desirable. I think these security settings
belong in the named sandbox profiles that we allow the user to configure and
maintain. The user may restrict implementer agents one way while allowing more
freedom for the manager agent, etc. We should ship reasonable defaults, but the
system should remain flexible through the configurable sandbox profiles."
☐ Planned: milestone M9k of the status-row plan.

- **A profile setting, on every platform.** Whether a process that runs under a
  sandbox may register with the user's daemon as a session viewer or a
  dashboard, and so receive the popups, account switches and intents delivered
  to viewers and dashboards, is the profile's `agent-harbor-ui` field
  ([catalog](Sandboxing/Sandbox-Profile-Catalog.md#configuration-representation)):
  `allowed` or `refused`. It is the same rule on Linux, macOS and Windows.
- **Unsandboxed peers of the user are allowed**, as today.
- **The daemon knows the profile from the launcher, not from the peer.** The
  process that starts a sandbox (the recorder, `ah agent start`, the task
  runner) tells the daemon, on its attested connection, the profile the
  sandbox runs under and how to recognize its processes: on Linux its PID
  namespace, on macOS its root process, on Windows its job object (the
  launcher names it `ah-sandbox-<session>`). The daemon attributes a peer to
  the sandbox those identify. Platform evidence (on Windows: the token's user,
  AppContainer, restricted and integrity marks and the interpose DLL) is kept
  as corroboration; a peer the evidence shows sandboxed but no launcher
  claimed is treated as running under a profile whose `agent-harbor-ui` is
  `refused`.
- **Defaults.** Agent Harbor's built-in profiles keep today's refusal:
  `agent-harbor-ui = "refused"` in `local`, `devcontainer`, `vm`,
  `default-tight` and `third_party_native_minimal_v1` (the policy floor pins it
  there), so a profile the user did not write changes nothing. A user profile
  allows it by writing `agent-harbor-ui = "allowed"`, for example for a manager
  agent. `allowed` → `refused` is the tightening direction.

Rationale: an agent's use of Agent Harbor is a property of the work it does, so
the user decides it once per profile instead of the product deciding it once
for all. Observed: a session launched under a profile with
`agent-harbor-ui = "allowed"` registers its viewer and receives a popup; the
same session under a built-in profile is refused `not-authorized`, as before.

### SBP-REQ8: Whether a sandboxed agent may start or steer sessions is a permission of its profile

The operator's decision of 2026-12-09 (quoted at SBP-REQ7): what an agent may
do with Agent Harbor is set in the named sandbox profiles the user maintains,
strict for one role and freer for another, with reasonable defaults shipped.
☐ Planned: milestone M9m of the status-row plan. The bullets marked _Design_
are design decisions, reversible, each with its reason.

- **Three profile fields** ([catalog](Sandboxing/Sandbox-Profile-Catalog.md#configuration-representation)):

  | Field              | Values                                   | Default        |
  | ------------------ | ---------------------------------------- | -------------- |
  | `start-sessions`   | `refused` \| `sub-sessions` \| `allowed` | `sub-sessions` |
  | `steer-sessions`   | `refused` \| `sub-sessions` \| `allowed` | `refused`      |
  | `session-profiles` | names of sandbox profiles                | `[]`           |

  _Design:_ starting and steering are separate fields, because a role can need
  one without the other: a manager starts work and answers it, a reviewer may
  start helpers and steer nobody.

- **The role is the profile.** A launch gives an agent its role by the profile it
  selects; there is no role field and no rule in code for a manager or an
  implementer. The user writes, for example:

  ```toml
  [sandbox-profiles.manager]
  extends = "local"
  start-sessions = "allowed"
  steer-sessions = "allowed"
  session-profiles = ["implementer"]

  [sandbox-profiles.implementer]
  extends = "local"
  start-sessions = "refused"
  ```

- **`start-sessions`.**
  - `refused`: the sandbox starts no session through the daemon.
  - `sub-sessions`: a sub-session under its own session's authority, as
    [Agent Session Supervision, "Callers"](Agent-Session-Supervision.md#32-the-daemon-launches-supervised-sessions)
    states: the parent's organization, sandbox, tool allow-list and model
    provider, and nothing wider.
  - `allowed`: also a session under a profile that `session-profiles` names, in
    the parent's workspace or in a new working copy of the parent's repository.
    Everything else stays as for a sub-session.
    _Design:_ the profile is the one thing the user has decided about in
    advance, by listing it. The organization, account, model provider and tool
    allow-list are not in the list, so they stay the parent's; fetching another
    repository would use the user's credentials, so it is not offered.
    _Design:_ the daemon makes a new working copy only in a way that runs nothing
    the repository brings (no hook, no filter), and otherwise refuses it, since
    the daemon works outside the sandbox.
- **`steer-sessions`.** Steering is sending a session a prompt, interrupting it or
  ending it. It reaches only sessions of this host that run in the caller's own
  sandbox settings or under a profile that `session-profiles` names.
  - `refused`: none.
  - `sub-sessions`: of those, the sessions this one started, and those they
    started, as the daemon itself recorded when it launched them.
  - `allowed`: any of those.
    _Design:_ one list bounds both permissions. To steer a session is to act
    with what that session may do, so it needs the same consent as to start one
    like it. Every other session, an unsandboxed one included, is out of reach.
- **What counts as a listed profile.** A name in `session-profiles` stands for the
  profile as the user's trusted layers define it. A session that was launched
  under that name with a contribution of an untrusted layer does not count, and
  none is started so. The caller's own sandbox settings are the ones its launch
  resolved, with every tightening of that launch, not its profile's name; the
  session's record holds a digest of them, and two sessions run in the same
  settings when the digests are equal.
- **No session steers itself or one it comes from.** Under every value a process is
  refused steering its own session and every session that one descends from, by
  any parent its record names, one only a REST request named included.
  _Design:_ input to a session counts as the person's, and an agent does not speak
  for the person to itself, nor through a session it started. _Design:_ sessions
  that do not descend from each other may prompt each other when both profiles
  allow it, since managers of the same user may work together; each prompt names
  its sender.
- **A prompt says who sent it.** The steered session records the sending session
  with the prompt. A session that takes no prompts answers as it does for the
  user's own client.
- **These fields give no right to answer a waiting item.** Who may answer a
  question, a permission gate or a feedback request for a person is decided by the
  Manager's mandate and by nothing here
  ([the consent rule](Manager-Agent.md#the-consent-rule),
  [Answering Policy](Agent-Question-Automation.md#answering-policy-the-mandates-category-set)).
  A sandboxed Manager answers within its mandate's categories, by the mandate's
  own path: the decision the server delivers, or `ah inbox answer`,
  `ah inbox approve` and `ah session prompt` with the Manager's credential, where
  its sandbox lets it reach the server. No value of these fields closes or opens
  that path, `refused` included.
  - A prompt or an interrupt a sandboxed client sends over the daemon's control
    socket is refused
    `waiting-for-person` while the target session is held on a question, a
    permission gate or a blocking feedback request; the check and the delivery are
    one step.
    _Design:_ a held session takes whatever reaches it as the reply
    ([Delivering to a held question](Agent-Question-Automation.md#delivering-to-a-held-question)),
    and an interrupt may dismiss the question, so either would decide it without the
    mandate being asked. No Manager
    answer takes this route.
  - What a Manager starts with its credential over the REST routes follows that
    credential ([FM-REQ52](Manager-Agent.md#fm-req52-the-manager-uses-the-ordinary-cli-with-credentials-the-ordinary-cli-accepts)),
    not `start-sessions`.
  - A Manager session gets no act from these fields that its mandate does not
    cover: a prompt it sends over the control socket needs `continue` as well, and
    interrupting or ending a session stays the operator's
    ([FM-REQ52](Manager-Agent.md#fm-req52-the-manager-uses-the-ordinary-cli-with-credentials-the-ordinary-cli-accepts)).
    _Design:_ otherwise the profile would be a second, wider mandate. An agent the
    user merely launches under a profile named `manager` is no Manager session and
    has the fields alone.
- **What no value allows.** Attaching to a session's terminal, its socket tunnel,
  its recorder's and background-process endpoints, workspace preparation and
  clean-up, session and queue records, the daemon's MCP configuration, drafts,
  and work on a connected server stay with the user's unsandboxed clients.
  _Design:_ these carry raw input or change state no single session owns, so the
  rules above could not be applied to them. Work on another host waits for a
  rule both hosts apply.
- **An unsandboxed profile in `session-profiles`** (one whose resolved `kind` is
  `disabled`, whatever its name) lets the agent start and steer unsandboxed
  sessions, which have the user's own authority. A launch whose profile lists one
  prints a warning that names it. _Design:_ warned about and not refused, because
  the user's own configuration asks for it by name.
- **Only the control socket.** The fields govern requests to the daemon's control
  socket. The REST routes keep their own credentials and rules.
- **How the daemon knows.** From the launcher, as for SBP-REQ7: its claim carries
  the resolved fields, and the session's own record holds the same fields as its
  launch resolved them, so a later edit of the profile changes later launches
  only. The caller's own statement never counts. More than the defaults needs
  both, and where they differ the stricter value holds, for the list the names in
  both. A sandbox nobody claimed has the defaults, or less when its session's
  record says so; one started inside a claimed sandbox is judged as that one.
  _Design:_ a daemon that has just restarted knows no claims; the record keeps a
  `refused` in force meanwhile.
- **Reaching the daemon.** The sandbox hides the daemon's control socket
  ([Sensitive-Data-Sources.md](Sensitive-Data-Sources.md), SDS1). A launch whose
  profile allows any of this gives the agent a socket of the launcher's own, over
  which only the requests this requirement names pass to the daemon, judged as
  the sandboxed process's and never as the launcher's. _Design:_ uncovering the
  daemon's socket would also hand the agent every request the gate leaves open to
  readers.
- **A started session is judged by its own profile.** What it may start or steer
  follows from the profile it runs under, not from its parent's. _Design:_ the
  user listed that profile, with its fields; computing an intersection along the
  chain would make one profile mean different things.
- **Defaults.** Every built-in profile has the defaults above, except
  `third_party_native_minimal_v1`, where both fields are `refused`. They grant what
  the daemon already decides on Linux: it accepts a sub-session when the calling
  session is supervised and its record has a sandbox, and refuses steering. New is
  the launcher's socket, through which such a launch reaches the daemon at all.
  _Design:_ sub-sessions stay on by default, because
  [launches from inside a session](Agent-Session-Supervision.md#32-the-daemon-launches-supervised-sessions)
  are already specified.
- **A sub-session is no wider than its parent.** It inherits the parent's secret
  shielding, its sudo setting and every tightening of the parent's launch, or it is
  refused. No launch gets the launcher's socket before that is so.
- **No built-in profile allows more.** Whether Agent Harbor ships a `manager`
  profile that does is an open question for the operator; until it is answered
  none ships, and the documentation carries the example above.
- **The investigation of a silent session** ([Halt-Discovery.md](Halt-Discovery.md))
  sets both fields to `refused`, whatever the profile says.
- **Stricter direction.** `allowed` → `sub-sessions` → `refused`, and
  `session-profiles` to a subset. These are profile fields only: no `[sandbox]`
  key, flag or environment variable sets them. A repository, or another
  untrusted layer, may neither set them wider nor select a profile that is wider
  than the defaults.
- **Refusals name the field.** A refused request answers `not-authorized` with the
  field and the profile, so the user knows what to change, and is logged with
  the calling session.
- **Platforms.** Linux first. Until a platform has it, a launch whose profile sets
  one of these fields away from its default warns that it has no effect.
  - macOS today: the daemon refuses a sandboxed client both starting and steering.
    ☐ Planned: steering with milestone M9o; starting with M9q, once the daemon
    launches supervised sessions there.
  - Windows today: the daemon launches no supervised session, and does not yet
    tell a sandboxed client apart; for its other requests the pipe's owner-only
    access is the boundary. ☐ Planned: steering with milestone M9p, starting with
    M9q.

Rationale: managing other sessions is ordinary work for some agents and out of
place for others; which is which is the user's to say. Observed: under the
`manager` profile above an agent starts a session under `implementer`, prompts it
and stops it, and is refused a session under `local`, a prompt to the user's own
session and an attach; under `implementer` it is refused all of them; under
`local` it starts a sub-session and steers nothing.

### The default sandbox has the internet on

The operator's decision of 2026-12-04: "The default in agent harbor should be
using the local sandbox with internet on." When nothing selects another profile,
a session that a person starts runs under the built-in `local` profile, and that profile has the
network open (`network = "host"`). ☐ Not implemented yet: the code still gives
`local` no network
([issue](../issues/2026-12-30-the-default-local-sandbox-starts-without-the-internet.org)).
The bullets marked _Design_ are design decisions, reversible, each with its reason.

- **Only `local` changes.** `network` stays `none` for a profile that neither sets
  it nor inherits it through `extends`, and `default-tight` and
  `third_party_native_minimal_v1` keep their values. _Design:_ a profile for
  untrusted content that forgets the field stays closed.
- **Turning it off** takes `--allow-network no` for one launch or
  `allow-network = false` in `[sandbox]` for all. The policy floor, a third-party
  Extension's limits and, on Linux, `--allow-dynamic-domains` restrict it as before.
- ☐ **Open: a profile that only a repository defines and that extends `local`.**
  Until it is decided whether it takes over the open network, it has none, and it is
  not refused for that.
- **Outbound only.** The setting is for outbound connections; inbound ones need a
  setting of their own. On Linux the host's loopback stays closed except for the
  ports that [§ 7](Sandboxing/Local-Sandboxing-on-Linux.md#7-networking-requirements)
  lists. The macOS and Windows specifications state what holds there.
- **Work on untrusted content names a stricter profile.** With the network open, a
  session can send out whatever it can read. A trigger binding, a scheduled task
  or a delegated agent that reads input from outside the team therefore selects a
  profile without open egress, such as `default-tight` or one that extends it.
- ☐ **Triggers and scheduled tasks never get `local` by omission.** A trigger binding
  or a scheduled task that names no profile runs under `default-tight`, or is
  refused where the launch cannot run under it.

Rationale: ordinary development fetches packages, documentation and repositories,
and a default that blocks them makes people turn the sandbox off altogether.
Observed: with no sandbox setting anywhere, a launched session opens a connection
to a public host; the same launch with `--allow-network no`, or under
`default-tight`, does not.

## Vocabulary

- **Sandbox kind**: the backend that hosts an execution: `disabled`, `local`,
  `devcontainer` or `vm`.
- **Sandbox profile**: a named preset of a kind plus isolation settings
  ([catalog](Sandboxing/Sandbox-Profile-Catalog.md)).
- **Sandbox spec**: the resolved, validated `SandboxSpec` one execution runs
  under ([Sandbox Spec](Sandboxing/Sandbox-Spec.md)).
- **Confinement profile**: a named, versioned, conformance-gated profile, such
  as `third_party_native_minimal_v1` (below).

## Why sandboxes

Threats and safety:

- Accidental breakage of the host (e.g., `rm -rf /`, package manager changes, daemon starts).
- Prompt‑injection induced exfiltration or persistence beyond the per‑task workspace.
- Network egress controls and secret hygiene (limit where credentials are visible and what endpoints are reachable).
- Determinism: immutable base layers with copy‑on‑write upper layers make runs reproducible and easy to clean up.

Baseline requirements:

- Per‑task workspace must be isolated from the real working tree (snapshot + CoW or equivalent).
- No writes outside the workspace; only approved read‑only mounts (e.g., credential stores) when needed.
- Non‑root execution whenever possible; explicit elevation required and audited when unavoidable.

## Sandbox kinds

- `local`: the platform's native sandbox. On Linux this is `sandbox-core` (user,
  mount, PID, network and IPC namespaces, cgroups v2, seccomp, dynamic file
  access control; see [Local-Sandboxing-on-Linux](Sandboxing/Local-Sandboxing-on-Linux.md)).
  macOS uses Seatbelt and Windows uses AppContainer plus Job Objects
  ([macOS](Sandboxing/Local-Sandboxing-on-macOS.md), [Windows](Sandboxing/Local-Sandboxing-on-Windows.md)).
- `devcontainer`: an OCI dev container (Docker or Podman), with an image.
  A session fork can target a new container of this kind
  ([Devcontainer-Forking.md](Devcontainer-Forking.md)).
- `vm`: a virtual machine through `VmOrchestrator` (Tart, Lima, QEMU, Hyper-V,
  cloud adapters; see [Dev-VM-Sessions](Dev-VM-Sessions.md)).
- `disabled`: runs on the host. Policy-gated, for already-isolated environments
  such as dedicated VMs.

No kind wraps an external sandbox tool (SBP-REQ6).

### Selection per command

✓ (SBP-M3) Every launching command — `ah sandbox`, `ah agent start`, the direct
launchers (`ah claude`, `ah codex`, …), `ah task create` and the remote-session
commands `ah ssh` / `ah winrm` — accepts the same selection flags
(`--sandbox-profile`, `--sandbox[=NAME]`, `--no-sandbox`, the deprecated
`--sandbox-type`) and the same override group, reads `AH_SANDBOX_PROFILE` and the
documented `AH_SANDBOX_*` variables, defaults to the built-in `local` profile
(`ah ssh` / `ah winrm` to `disabled`, as a remote session is in place with no
sandbox by default), and reduces them through `resolve_sandbox_spec` to one `SandboxSpec`
([CLI/sandbox.md § Sandbox Profile Selection and Shared Flags](CLI/sandbox.md#sandbox-profile-selection-and-shared-flags)).
Before SBP-M3 each command had its own flag, value set and default (`ah agent
start` and `ah task` ran unsandboxed by default), which is the inconsistency
SBP-REQ4 removes.

## Third-party grants in this release

This release starts no session under a third-party grant. A launch is refused,
before anything of its session starts, when:

- a third-party grant is in force for it: `AH_THIRD_PARTY_GRANT`, or the
  `third-party-no-store` session trust class; or
- any of its inputs names `third_party_native_minimal_v1` or
  `third_party_native_minimal_v2`, in any letter case: a flag
  (`--sandbox-profile`, `--sandbox=`), `AH_SANDBOX_PROFILE`, any key or value of
  a configuration layer, a handed-over spec (`--resolved-sandbox-spec`), or the
  `sandbox.profile` of a REST task or session request.

The refusal names the profile in one sentence:

```text
third_party_launch_refused: third_party_native_minimal_v1: this release can't start a session under a third-party grant.
```

No other profile is offered, and no setting switches the refusal off.

One decision, `ah_config_types::third_party_launch::admit_launch`, is made at
every way in:

| Way in                                                                                                                                                                   | Where it is refused                                                                          |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------- |
| `ah agent start`, the direct launchers (`ah claude`, …), `ah task`, the TUI, `--supervised`, and the `ah agent start` that a server, a schedule, a fork or a resume runs | the sandbox reduction (`sandbox_selection::resolve_invocation_on`); `ah` exits 2             |
| `ah agent record`, which `ah session resume --agent` and `--native` run, and a remote executor's `execute_agent`                                                         | the recorder (`PtyRecorder::spawn`, `PassthroughRecorder::start`), before its command starts |
| a REST server, and with it its tasks, scheduled tasks, forks and resumes                                                                                                 | the server does not start                                                                    |
| `POST /api/v1/tasks` (which scheduled tasks also take) and `POST /api/v1/sessions`                                                                                       | `400`                                                                                        |
| `llm-api-proxy raw-tls-mitm-launch`, with or without `--remote-proxy`                                                                                                    | before the launch creates anything                                                           |

This release has no provider credential broker either.
`llm-api-proxy credential-broker-serve` refuses before it reads its secret file
or binds anything, and `llm-api-proxy raw-tls-mitm-launch` refuses
`--credential-broker` and `--credential-broker-dir` in every session trust
class, before the launch creates anything:

```text
credential_broker_refused: <command or flag>: this release has no provider credential broker.
```

The profiles below, their conformance probes and the grant router stay as they
are specified; no session of this release runs under them.

## Named, versioned confinement profiles

- `third_party_native_minimal_v1`: with `third_party_native_minimal_v2`, one of the
  **only** two profiles a third-party BYOS grant may use for local/native execution:
  `_v1` for every session under the grant, and `_v2` only for the confinement of an
  approved department SaaS connector call under the router's rule in the note below
  (Department SaaS Connectors M8, approved 2026-11-29 by operator (relayed by
  fm-mgr)). The generic `local`, `devcontainer`, and `disabled` profiles
  are **explicitly rejected** for third-party grants (they permit host-home mounts, ambient
  network, or ptrace and are therefore not a sufficient boundary for untrusted-site-driven
  prompts). This is a **named, versioned** profile with **exact per-OS implementations** and
  a **required conformance artifact**; it enforces the concrete minimum profile mandated by
  [Third-Party-Web-Integration.md → Host-execution confinement for third-party grants](../platform/specs/Third-Party-Web-Integration.md#host-execution-confinement-for-third-party-grants):
  - **No host home / user-profile mount** — `$HOME`, `~/.ssh`, `~/.aws`, keychains and
    other user profiles are not present in the sandbox filesystem view.
  - **Scratch-only filesystem** — fresh ephemeral writable scratch + read-only minimal
    runtime; no host-path passthrough except an explicitly consented, narrowly-scoped
    project mount.
  - **Brokered egress only** — no direct network; all outbound traffic goes through the
    credential broker/egress proxy allowlist; no local-network/link-local/loopback
    reachability. On Linux, the per-host slice of this design is already realized for
    third-party Extensions via a **DNS-informed dynamic egress allowlist** running inside the
    session network namespace: an in-netns filtering DNS resolver admits only the Extension's
    declared MCP hosts and populates an nftables deny-by-default `output` chain's dynamic
    timeout sets on each resolution (tracking CDN IP rotation) — the `toFQDN` / `dns+nft`
    pattern; see [Extensions.md](Extensions.md) §"Network egress for third-party Extensions" and EX8b
    in [Extensions milestones](../milestones/2026-09-25-Extensions.milestones.org). The full brokered-egress tier
    remains the transparent **SNI-inspecting proxy** in the netns, which closes the residual
    (DNS-based filtering does not verify the TLS SNI actually sent).
    _(Department SaaS Connectors M8, agent-proposed 2026-11-28, approved 2026-11-29
    by operator (relayed by fm-mgr). ✓ Built 2026-12-04 (M8 slice D): the `_v2`
    Linux realization, its conformance probe and artifact test, the router's
    selection rule and exact `profile_name` match, and the policy floor's
    per-confinement pin; ☐ no approved call runs under `_v2` yet (slice I). Operator decisions of 2026-11-27 (relayed by
    fm-mgr): "a second outbound port in the third-party profile for the connector
    listener"; and of 2026-11-28 (relayed by fm-mgr): the widened profile is a new
    version with its own conformance artifact, and `_v1` stays as it is; and, also of
    2026-11-28 (relayed by fm-mgr): under a third-party grant the session's own connector
    credentials are bound nowhere, and only approved connector calls use the second
    port.)_ The Linux
    realization grants a confined process exactly one outbound TCP connect port today,
    the provider credential broker's (`ProfileRequest::broker_tcp_port` in
    `sandbox-third-party-profile`; `None` grants none). That stays
    `third_party_native_minimal_v1`, unchanged. This amendment adds a second named,
    versioned profile, **`third_party_native_minimal_v2`**: every requirement of this
    list, plus exactly one more outbound TCP connect port, the listener of the
    connector broker service. Both ports are listeners of the broker service account;
    no other port, host or address becomes reachable. `_v2` has its own conformance
    artifact (`"profile_name": "third_party_native_minimal_v2"`), whose probe proves the
    same denials with both ports granted and that a connect to any third port is
    refused. The grant router chooses between the two:
    - it selects `_v2` only for the confinement of an approved department SaaS connector
      call of a third-party-grant session that binds at least one connector credential,
      and `_v1` for every third-party-grant session itself, whatever connectors it
      enables: the session's agent, tools and connector servers never reach the
      connector listener, and its connector servers run without credentials; the
      selection follows the session's frozen binding list and whether the confinement is
      an approved call's, not configuration;
    - its exact match on `profile_name` (condition 2 of the gate below) means a `_v1`
      artifact never satisfies a `_v2` selection and a `_v2` artifact never satisfies a
      `_v1` one; an approved call that needs `_v2` on a host without a passing, matching
      `_v2` artifact is refused before anything is sent, and is never run under `_v1` or
      outside the confinement;
    - `[sandbox-conformance.profile-aliases]` maps a generic kind to a `_v1` version
      only; nothing in configuration selects `_v2`.

    The connector listener's own rules (frozen bindings, the destination lock, one
    approved call's placeholders only) are in
    [Third-Party-Web-Integration.md → Department SaaS connector hosts through the out-of-uid broker](../platform/specs/Third-Party-Web-Integration.md#department-saas-connector-hosts-through-the-out-of-uid-broker),
    rules 5 and 7, which are the governing text and are approved with this note. This
    list's opening sentence names both profiles, `_v2` only for approved connector calls
    under the router's rule above, and the gate's sentence on generic aliases keeps naming
    `_v1`.

  - **No inherited credentials or ambient authority**; **no cross-process reach** — no
    `ptrace`, no shared PID/IPC/mount namespace with host or broker, no host clipboard,
    keychain/keyring, ssh-agent socket, or host D-Bus.
  - **Per-OS realization (pinned by the conformance artifact):** Linux = user namespaces +
    `seccomp` allowlist + **Landlock** filesystem rules + a network namespace with
    brokered-egress-only routing (or a microVM/gVisor); macOS = App Sandbox / a maintained
    `sandbox-exec` profile with the above denials (or a VM where the OS version's profile is
    insufficient); Windows = a **VM or container with an actual fs/network sandbox** (job
    objects alone are **insufficient** and MUST NOT be presented as the isolation boundary).
  - **Conformance artifact + grant-router gate.** Each supported OS/build ships a
    **versioned conformance artifact** (the profile + a test that proves it drops host-fs,
    local-network, and non-brokered syscalls, and blocks ptrace/host-home/keychain). The
    **grant router requires a matching, non-stale artifact** for the exact OS/build/profile
    before routing a third-party grant to native/local execution; if the artifact is absent
    or failing, **native/local routing for third-party grants is disabled on that platform**
    (the grant falls back to a stronger executor or is refused — never silently downgraded).
    A generic `local`/`devcontainer`/`disabled` selection for a third-party grant is rejected
    unless it is aliased to a **passing** `third_party_native_minimal_v1` conformance
    artifact.

### Operator inputs to the gate

☐ Planned (SBP-M10). The grant router's operator inputs come from a top-level
`[sandbox-conformance]` configuration section, which is not part of the
profile schema:

```toml
[sandbox-conformance]
trusted-keys = ["ed25519:…"]          # signing keys of the operator trust root
max-artifact-age = "30d"              # staleness bound, in addition to expires_at
artifact-dir = "/var/lib/agent-harbor/conformance"   # this host's artifacts
fallbacks = ["local-micro-vm", "remote-operator-plane"]  # stronger executors, in order

[sandbox-conformance.accepted-suites."sha256:…"]
isolation-mechanism = "linux-namespaces-seccomp-landlock"
demonstrated-denials = ["host-home-read", "keychain-read", "ptrace-other-process",
  "direct-network-egress", "loopback-reach", "link-local-reach",
  "ssh-agent-socket", "abstract-unix-socket", "cross-process-signal"]

[sandbox-conformance.profile-aliases]  # generic kind → third_party_native_minimal_v1 version;
local = "1.0.0"                        # the alias still has to pass every gate condition
```

The section maps one-to-one onto `GrantRouterPolicy` (trust root, accepted
suites, maximum age, profile aliases, fallbacks). Its spellings are the serde
names of `IsolationMechanism`, `DemonstratedDenial` and `StrongerExecutor`. These
keys may be set only at the system and org scopes, where they are pinned, so no
repo, workspace or user layer can widen the trust root. A key set at any other
scope is a validation error.

### Conformance artifact format (`SandboxConformanceArtifact`)

The "versioned conformance artifact" above is a **signed, machine-readable**
object — JSON or its CBOR encoding — that the grant router consumes as the
gate for third-party native/local routing. It is not free-form prose; the
router matches on its fields exactly.

```jsonc
{
  "profile_name": "third_party_native_minimal_v1",
  "profile_version": "1.0.0",
  "os": "linux", // "linux" | "macos" | "windows"
  "kernel_build": "6.12.85-1-ah", // exact OS/kernel build the suite ran on
  "sandbox_impl_digest": "sha256:…", // digest of the profile implementation under test
  "test_suite_digest": "sha256:…", // digest of the conformance test suite that produced this result
  "result": "pass", // "pass" | "fail"
  "produced_at": "2026-07-01T00:00:00Z",
  "expires_at": "2026-10-01T00:00:00Z", // staleness horizon; router treats an expired artifact as absent
}
```

The object is signed by the build/CI signing key in the operator's trust
root (a detached signature or COSE_Sign1 for the CBOR encoding); the grant
router **verifies the signature before reading any field**.

That ordering is enforced structurally rather than by convention: the implementation's
`UnverifiedArtifact` holds the payload as opaque bytes and exposes **no accessor for any
field**, so the only way to reach `os` or `result` is through the verification step, which
returns a `VerifiedArtifact`. Reading a field before verifying the signature does not
typecheck.

**What the artifact does NOT say about itself.** The artifact carries a
`test_suite_digest` and nothing about what that suite demonstrates. The mapping from a
digest to its **isolation mechanism** and its **demonstrated denials** lives in the
operator's trust root (the "accepted-suite list"), not in the artifact — because a field
an artifact populates about its own coverage is a field whoever produced the artifact
chooses. The strongest thing a hostile or merely incompetent suite can do is name a digest
the operator has never accepted, which is a refusal.

The isolation mechanism is a **closed** set, and `windows-job-object-only` is a member of
it. That is deliberate: a job-object-only deployment occurs in the field, and leaving it
out of the set would make such a configuration arrive as "the record did not parse" rather
than as a refusal naming what is wrong with it. It is the one member for which
`is_structural_boundary()` is false, and the gate refuses it by name.

**Grant-router gate (exact-match, fail-closed).** Before routing a
third-party grant to native/local execution the router requires an artifact
that is **all** of:

1. **signature-valid** against the operator trust root;
2. **exact-match** on `(profile_name, profile_version, os, kernel_build)`
   for the host it is about to run on — a different kernel build, OS, or
   profile version does **not** satisfy the gate;
3. `result == "pass"`;
4. **non-expired** (`now < expires_at`) and non-stale relative to the
   configured maximum artifact age;
5. produced by a `test_suite_digest` on the operator's accepted-suite list
   and describing the `sandbox_impl_digest` actually deployed on that host.

If any condition fails — artifact absent, signature invalid, mismatched
OS/build/profile, `result == "fail"`, expired, or stale — native/local
routing for the third-party grant is **disabled on that platform**: the
grant falls back to a stronger executor or is refused, never silently
downgraded (matching the gate described above). A generic
`local`/`devcontainer`/`disabled` selection is accepted for a third-party grant
only when it aliases to a **passing, matching, non-stale**
`third_party_native_minimal_v1` artifact.

**Negative tests (required).** The conformance suite that emits a `pass`
MUST include negative cases that fail the build if the profile does **not**
block them: an attempt to read host `$HOME`/keychain, a `ptrace` of another
process, a direct (non-brokered) network egress, and a loopback/link-local
reach. A suite that cannot demonstrate these denials MUST emit
`result: "fail"`, and the router MUST NOT treat a `pass` artifact lacking
the negative-test coverage (per `test_suite_digest`) as acceptable.

## Planned Changes

- 🚧 `SandboxSpec` domain type (✓ SBP-M1), reduction at the edge (✓ SBP-M2;
  every launching command calls it, ✓ SBP-M3), backend admission (☐):
  [Sandbox Spec](Sandboxing/Sandbox-Spec.md).
- 🚧 Named profile catalog (`[sandbox-profiles.<name>]`) and built-ins (✓
  SBP-M2), database fragment and editing projections (☐):
  [Sandbox Profile Catalog](Sandboxing/Sandbox-Profile-Catalog.md).
- ✓ One selection flag set across commands, with `local` as the default
  everywhere but `ah ssh` / `ah winrm` (`disabled`), and for a launch through
  `ah-core` or REST that names no profile (SBP-M3):
  [CLI/sandbox.md § Sandbox Profile Selection and Shared Flags](CLI/sandbox.md#sandbox-profile-selection-and-shared-flags).
- ☐ `ah sandbox` runs on every sandbox kind, with starting-point provisioning:
  [CLI/sandbox.md § Planned Changes](CLI/sandbox.md#planned-changes-ah-sandbox-on-every-sandbox-kind).
- ☐ Launchers route third-party grant sessions through `route_third_party_grant`
  and the Linux realization, with a launcher-owned `clone`-then-`exec` that gives
  the profile a PID namespace.
- ✓ `GenericProfile` in `grant_router.rs` aligns with the kind set (`devcontainer`
  in place of `container`; `firejail` removed) (SBP-M2).

Notes:

- Snapshot preference and workspace mounting are described in [FS-Snapshots/FS-Snapshots-Overview](FS-Snapshots/FS-Snapshots-Overview.md). In fleets, snapshots are taken on the leader host only.

---

## Implementation

- [`crates/ah-sandbox/src/conformance.rs`](../crates/ah-sandbox/src/conformance.rs): the `SandboxConformanceArtifact`, its Ed25519 detached signature over a domain-separated payload, and the closed `ConformanceOs` / `ConformanceResult` / `IsolationMechanism` / `DemonstratedDenial` domains.
- [`crates/ah-sandbox/src/grant_router.rs`](../crates/ah-sandbox/src/grant_router.rs): the fail-closed gate. `NativeRoutingWitness` has a private field and no public constructor, and `RoutingDecision` has no variant that runs natively without one — so "never silently downgraded" is the absence of a representation rather than a check.
- [`crates/sandbox-landlock/src/lib.rs`](../crates/sandbox-landlock/src/lib.rs): Landlock via the three raw syscalls, with the ABI negotiated from the kernel and every access mask masked down to what it supports.
- [`crates/sandbox-third-party-profile/src/lib.rs`](../crates/sandbox-third-party-profile/src/lib.rs): the Linux realization, composing a user namespace, a network namespace, a `seccomp` filter and a Landlock ruleset into one irreversible `establish` call. Its conformance probe ([`src/bin/conformance_probe.rs`](../crates/sandbox-third-party-profile/src/bin/conformance_probe.rs)) runs inside the confinement.
- [`crates/ah-sandbox`](../crates/ah-sandbox): Cross-platform path classification, policy builder, and provider traits.
- [`crates/sandbox-core`](../crates/sandbox-core): the native Linux sandbox (namespaces, mounts, cgroups, seccomp).
- [`crates/ah-sandbox-macos`](../crates/ah-sandbox-macos): macOS Seatbelt sandboxing profile provider.
- [`crates/ah-sandbox-windows`](../crates/ah-sandbox-windows): Windows AppContainer, Job Object, and token-based sandboxing.
- [`crates/ah-domain-types/src/sandbox.rs`](../crates/ah-domain-types/src/sandbox.rs): the `SandboxSpec` domain type ([Sandbox Spec](Sandboxing/Sandbox-Spec.md)).
- [`crates/ah-config-types/src/sandbox_profiles.rs`](../crates/ah-config-types/src/sandbox_profiles.rs): the profile catalog and `resolve_sandbox_spec` ([catalog](Sandboxing/Sandbox-Profile-Catalog.md)).
- [`crates/ah-config-types/src/server.rs`](../crates/ah-config-types/src/server.rs): the legacy `[[sandbox-profile]]` `{name, type}` entry, read by the catalog as the keyed form with a deprecation warning.

## Key Integration Tests

- [`crates/sandbox-third-party-profile/tests/t_third_party_native_profile_conformance_linux.rs`](../crates/sandbox-third-party-profile/tests/t_third_party_native_profile_conformance_linux.rs): a real confined process attempts every denial in the minimum profile, each paired against an unconfined run of the identical sequence; the measured result is then signed into a real artifact and driven through the gate.
- [`crates/sandbox-third-party-profile/tests/t_host_exfil_redteam.rs`](../crates/sandbox-third-party-profile/tests/t_host_exfil_redteam.rs): the parent binds a listener on every egress class and counts received bytes, so "nothing escaped" is a measurement at the far end rather than a verdict at the near one.
- [`crates/ah-sandbox/tests/t_third_party_native_profile_conformance.rs`](../crates/ah-sandbox/tests/t_third_party_native_profile_conformance.rs): the macOS and Windows gate decisions, including the requirement that a job-object-only configuration fails the gate.
- [`crates/ah-cli/tests/sandbox_path_classes.rs`](../crates/ah-cli/tests/sandbox_path_classes.rs): Asserts cross-platform path classification rules across sandbox profiles.
- [`crates/ah-sandbox-windows-e2e-tests/tests/smoke_tests.rs`](../crates/ah-sandbox-windows-e2e-tests/tests/smoke_tests.rs): Tests Windows sandbox profile launch and isolation invariants.
