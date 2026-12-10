---
title: Privileged Session Prerequisites
status: Draft
last_updated: 2026-10-18
---

<!-- cspell:words bootid cgroupfs reapproval reapproved STONITH systemd -->
<!-- cspell:words runelevated -->

# Privileged Session Prerequisites

## Summary

Some projects require shared development-environment services or setup steps
before an agent session can run. Agent Harbor itself, for example, may require
the privileged filesystem snapshot daemon ensured by the developer-facing
`just start-ah-fs-snapshots-daemon` target on Linux or macOS. The requirement returns
after a host reboot, a VM boot, a devcontainer recreation, or loss of the
service, even though the branch and session records remain durable.

Projects declare these prerequisites as
`[[branch.ensure-privileged-session-prerequisites]]` entries in AH
configuration. Before AH launches or resumes an agent for a branch, it proves
that every applicable entry is ready. If necessary, the supervising daemon asks
a dedicated privileged-prerequisite executor to invoke the exact approved entry
and then verifies its readiness probe. The filesystem snapshot daemon never
accepts arbitrary privileged commands. The same lifecycle applies on the local
host, inside a VM, and inside a devcontainer.

Every entry is an idempotent privileged bootstrap. Agent Harbor deliberately
treats its command as opaque: AH records, displays, approves, and replays the
exact command and execution context, but does not decide whether the command is
safe or verify the executable closure it reaches. That responsibility belongs
to the developer or administrator who approves it. A typical safety-conscious
command is self-describing and self-verifying, for example by carrying an
expected closure checksum as a CLI argument and refusing to run if its live
closure differs. Reprobuild execution profiles are one possible project-level
implementation of that pattern; Agent Harbor does not depend on Reprobuild or
require any particular verification tool.

Changing a checksum carried by the command, any other command field, or another
approval-bound field changes the AH approval digest and requires approval again.
A background daemon or agent never invents consent or answers its own approval
prompt.

This specification defines the lifecycle, crash behavior, approval contract,
and integration with session supervision. The exact configuration fields are
defined in
[Configuration](Configuration.md#branch-ensure-privileged-session-prerequisites).

## Relationship to other branch hooks

`branch.ensure-privileged-session-prerequisites` is not another spelling of
`branch.pre-create` or `branch.post-create`:

| Hook                                             | Lifecycle                                                                                                               | Failure result                                                                                                |
| ------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| `branch.pre-create`                              | Runs once before allocating a new branch.                                                                               | Abort creation; no branch obligation exists.                                                                  |
| `branch.post-create`                             | Runs once inside a newly allocated branch.                                                                              | Fail creation and clean up the new branch.                                                                    |
| `branch.ensure-privileged-session-prerequisites` | Reconciled before every new or recovered session execution and after each relevant host/VM/container generation change. | Keep the branch and session obligations; block dependent sessions until prerequisites are ready and approved. |

A host-target preparation may run before a branch provider is attached or
re-established, because that command may start the provider itself. An
execution-environment-target preparation runs after the VM or container and
branch workspace are available but before the agent process starts.

## Goals

- Restore project prerequisites before launching or resuming agent sessions
  after daemon, service, host, VM, or devcontainer failure.
- Use one configuration and lifecycle contract for local, VM, devcontainer,
  and fleet execution.
- Require explicit human approval of the exact resolved command and context
  before project-configured code executes automatically with bootstrap
  privilege.
- Stay command-agnostic so projects can choose their own integrity mechanism,
  including a self-verifying command with a checksum in its argv.
- Make preparation crash-safe, idempotent or reconcilable, exclusive across
  concurrent sessions, observable, and testable.
- Keep a preparation or approval failure from being mistaken for session
  completion or branch abandonment.

## Non-goals

- Installing sudo, administrator, or service-manager authority merely because
  a command was approved. Invocation consent and OS privilege enrollment are
  separate, even though an enrolled broker executes the approved bootstrap with
  initial privilege.
- Replacing dev-shell activation for every agent command. Preparation may make
  a dev environment ready, while the session launch capsule still selects the
  shell/runtime used to execute the agent.
- Treating one successful command exit as permanent readiness across reboots.
- Running arbitrary repository hooks under third-party grants whose policy
  floor forbids them.
- Certifying that an approved command, its transitive executable closure, or its
  external side effects are safe. Approval records informed consent, not an AH
  security endorsement.
- Depending on Reprobuild, Nix, or another project-selected command verifier.
- Automatically stopping machine-wide services when one session or branch
  ends. Teardown remains a separately specified resource-lifecycle action.

## 1. Preparation contract

### BP-1: Preparation gates execution

AH MUST NOT spawn, submit, or resume an agent execution until all preparation
entries applicable to its branch and execution target have a current
`PreparationReadyProof`. It may salvage and adopt an already-running execution
after a supervisor restart without rerunning preparation, but it cannot launch
a replacement or deliver resume-triggering input until the prerequisites are
ready.

Initial local execution follows this order:

1. resolve the project and effective configuration;
2. prepare host-target prerequisites needed by the branch provider;
3. allocate, attach, or re-establish the branch;
4. run the new branch's one-time `post-create` hook, when applicable;
5. prepare execution-environment-target prerequisites; and
6. launch the agent session.

Recovery follows the same dependency order, omitting one-time branch creation
hooks. Host preparation therefore precedes a filesystem-provider restore when
the provider depends on a host daemon.

### BP-2: Readiness is level-triggered

Preparation is a reconciliation loop, not an unconditional startup script. For
each approved entry, AH runs its readiness probe first. A successful probe
records a ready proof and avoids executing the bring-up command. A failed probe
starts or resumes a preparation attempt, then the probe must succeed before AH
unblocks sessions.

Readiness is keyed to an `EnvironmentGeneration`:

- host target — stable machine identity plus host boot identity;
- VM target — VM identity plus boot/generation identity;
- devcontainer target — container identity plus creation/start generation;
- other remote executor — executor identity plus the substrate generation its
  provider declares.

A proof from an older generation is evidence, not current readiness. AH probes
again after reboot, recreation, restore, or migration.

### BP-3: Preparation failure is non-terminal

Missing approval, unavailable elevation, failed command, failed readiness,
timeout, incompatible target, or ambiguous prior execution moves dependent
sessions to
`recovery_blocked(privileged_session_prerequisite_<reason>)`. AH preserves the
branch, session obligation, history, runtime reference, and preparation
evidence. Unrelated projects and already-independent sessions continue.

The blocker clears when a developer approves the current digest, required OS
authority becomes available, the environment becomes ready, configuration is
corrected, or an authorized retry succeeds.

## 2. Approval contract

### BP-4: Approval is explicit and durable

Except for the explicitly pre-enrolled disposable-CI policy in BP-5b, the first
use of every effective `branch.ensure-privileged-session-prerequisites` entry
requires a local interactive approval by the developer or an authorized
administrator.
The approval UI shows:

- project and branch/workspace identity;
- entry identifier and introducing configuration scope;
- exact shell text or argv, readiness command, and approval-input files;
- host versus execution-environment target and working directory;
- declared privilege requirement, timeout, dependencies, and environment key
  names, privileged bootstrap mechanism, drop-to identity, and retained
  capabilities; and
- the machine/executor trust domain in which it will run.

Approval is stored in trusted AH state outside the repository. It survives
daemon and host restart. Agents, Manager Agents, repository code, background
services, session capabilities, and non-interactive environment variables cannot
grant it. The daemon reports `approval_required` and waits for an explicit
command such as
`ah branch ensure-privileged-session-prerequisites --approve <id>` from an
authenticated interactive client.

The approval record is integrity-authenticated by a user-presence/administrator
authority whose signing or sealing key is unavailable inside agent sandboxes.
Possession of the developer UID, write access to a user database, a copied record
id, or an inherited descriptor is insufficient to mint, alter, or replay an
approval. The privileged-prerequisite executor verifies that protection and the
record's project/trust-domain scope before doing privileged work.

### BP-5: Any effective change invalidates approval

AH canonicalizes the full resolved entry and hashes it with:

- project identity;
- target kind and local machine/executor trust-domain identity;
- command and readiness-command representation;
- working-directory policy, privileged broker, drop-to identity, retained
  capabilities, timeout, dependencies, and environment key names;
- introducing scope and applicable security-policy digest; and
- content digests of declared `approval-inputs`.

Approval is keyed by this digest. Any changed security-relevant configuration
or declared approval input produces a new digest and fails closed until
reapproved. Old approval records remain only for audit and cannot authorize the
new entry.

An indirect command such as `just target` may change meaning without its argv
changing. Project entries may declare `approval-inputs` for additional files
whose content changes should invalidate consent (for example a `justfile` and a
called script). This is an optional convenience, not a claim that AH has found
or verified the command's complete closure. AH may auto-discover well-known
runner definitions only as approval information. An entry with mutable
indirection receives a prominent limited-integrity warning unless the command
self-verifies or the developer has supplied appropriate additional inputs.

Approval on one machine, executor trust domain, target kind, or project does
not silently authorize another. Hosted/fleet execution needs an approval or
administrator policy valid for that executor trust domain.

### BP-5a: Updating and blessing remain a human operation

Project tooling may compute a new checksum, update a self-describing command,
and open AH's approval UI as one workflow. AH MUST resolve the post-update
configuration, show the exact old/new command and digest, and bind approval to
those bytes. The single gesture that accepts that display is the blessing; an
earlier tool invocation, file write, agent request, or API proposal is not.

The approval action requires authenticated user presence and is not exposed to
an agent's session capability. A developer-authenticated REST/TUI/CLI client may
approve, but agent-initiated transition/fork APIs and processes launched inside
the project can only propose or report `approval_required`.

### BP-5b: Disposable CI is an explicit trust policy

An administrator may configure an executor as disposable CI and authorize
unattended prerequisite approval for that executor's job. The resulting policy
approval is scoped to the project, exact resolved entry, executor trust domain,
and job lifetime; it is audited distinctly from human approval and expires when
the disposable environment is destroyed.

Repository configuration, an agent, and ambient markers such as `CI=true`
cannot grant or select this policy. A CI control plane or pre-enrolled runner
policy outside the workspace establishes the disposable trust class. This mode
may deliberately accept a mutable or otherwise less strongly verified command
because the machine is disposable, but AH still records that it did not certify
the command's closure or safety.

### BP-6: Bootstrap privileged, then drop immediately

Every preparation command MUST be idempotent and MUST run through AH's audited
privileged-bootstrap boundary. The dedicated privileged-prerequisite executor's
API accepts an approval-record id, stable operation id, and transport handles;
it MUST NOT accept replacement argv, shell text, environment, working directory,
or target identity from the invoking supervisor. It loads the exact sealed entry
authorized by that approval record and rejects a stale, revoked, wrong-project,
wrong-trust-domain, or already-conflicting operation.

The approved command may itself be shell text or structured argv. AH does not
rewrite or interpret it and does not claim that structured argv makes an unsafe
command safe. The executor supplies only the enrolled bootstrap authority. The
command's author is responsible for using that authority briefly and reducing
immediately to the service's required identity and minimal capabilities or
opened handles. A long-running service MUST NOT retain broad root/administrator
authority when a dedicated account, group, capability, entitlement, or opened
resource handle is sufficient.

Approval means “the enrolled privileged-prerequisite executor may invoke this
exact bootstrap specification.” It does not mean “Agent Harbor verified that
this command is safe,” and it does not install or broaden root, sudo, administrator,
service-manager, or secret access. That narrow non-interactive broker or OS
policy is enrolled separately by the developer/administrator. AH never stores a
sudo password or feeds one to a background command, and repository configuration
cannot choose a more privileged drop-to identity than host policy permits.

The executor records the effective initial identity, observable final identity,
retained capabilities/handles, approval record, and operation identity. The
readiness contract or platform adapter supplies any required steady-state
privilege evidence; AH does not infer that evidence by analyzing the command. If
the executor is not installed, its authorization does not match, or a policy-
required privilege drop cannot be proved, preparation blocks with
`privilege_required` or
`privilege_drop_unconfirmed`; it never launches the agent or leaves a broadly
privileged helper running.

The privileged-prerequisite executor is a separate component whose explicit
duty is replaying approved prerequisite operations. It is not
`ah-fs-snapshots-daemon`. The filesystem daemon's public protocol remains
limited to filesystem and sandbox duties and MUST NOT expose `RunElevated`,
`RegisterDecisionToken`, or another generic command-execution request.

> ☐ Proposed, 2026-12-10, awaiting the owner's approval (security finding
> `issues/2026-12-10-privileged-session-prerequisites-forbids-runelevated-on-the-snapshot-daemon-while-the-sudo-broker-is-built-on-it.org`).
> The sudo broker's daemon backend sends exactly these two requests to this
> daemon, and the daemon serves them today
> ([Sudo-Broker.md → Reconciliation](Sandboxing/Sudo-Broker.md#reconciliation-with-the-privileged-session-prerequisites)).
> The reconciliation recommends keeping this prohibition and withdrawing that
> backend. The prohibition covers every build of the daemon, the per-worktree
> test daemon below included: that daemon runs as root from the worktree's own
> build, so a generic command-execution request there would have a root
> process built from the worktree's code execute whatever its callers name. No
> mode, socket or test flag re-enables the requests on any build.

For Agent Harbor's own checkouts the filesystem snapshot daemon is a
**per-worktree** prerequisite, not a per-host one. While developing Agent Harbor,
every code path is rewired to a local instance of the daemon built from the
worktree (each worktree has its own socket), and a worktree may carry local
changes to the daemon code, so one host-wide daemon cannot satisfy all of them.
The repository therefore declares a `host`-target entry whose readiness command
is `just check-ah-fs-snapshots-daemon` (which probes that worktree's socket) and
whose bring-up command is `just clean-restart-ah-fs-snapshots-daemon` (stop,
recreate the test filesystems, and start the worktree's daemon; the narrower
`just start-ah-fs-snapshots-daemon` is one of its steps). Each worktree is its
own approval and readiness subject: the entry resolves to a distinct working
directory and approval-input digests per checkout, and restoring N Agent Harbor
sessions after a reboot prepares N daemons. A deployment advertising unattended
reboot recovery must ensure the bring-up can complete idempotently through an
explicitly enrolled non-interactive bootstrap that drops to the filesystem
daemon's minimum runtime authority. See
[Configuration](Configuration.md#branch-ensure-privileged-session-prerequisites)
for the entry's fields.

## 3. Durable state and crash recovery

Each effective entry has a durable `PrivilegedSessionPrerequisite` record
containing:

- project, workspace, branch, entry, target, and environment-generation ids;
- resolved-entry and approval digests plus approval record identity;
- desired and observed state;
- exclusive owner claim, lease, attempt, and monotonic generation;
- command process/runner identity, start time, timeout, and disposition;
- readiness observations and resulting ready proof;
- blocked reason, retry/backoff state, and redacted diagnostic locations; and
- immutable event links for approval, claim, start, observation, completion,
  invalidation, and failure.

Secrets are references only. Command output follows the project test/log policy
and is stored in an owner-only unique log; ordinary status output is compact and
redacted.

### BP-7: The supervisor may crash at every boundary

Preparation uses write-ahead attempts and compare-and-swap claims. A daemon or
host can fail before or after approval lookup, claim, command spawn, readiness
change, ready-proof publication, or session launch without losing the ability
to reconcile.

On restart the supervisor:

1. loads open session and preparation obligations;
2. resolves current configuration and recomputes approval digests;
3. adopts any live preparation runner/process whose identity and claim remain
   valid;
4. otherwise runs the approved readiness probe;
5. if ready, records the proof without rerunning the command;
6. if not ready and the prior attempt is confirmed absent, safely retries the
   mandatory idempotent command with the same stable operation identity; and
7. if the prior process or privilege-drop outcome is ambiguous, queries the
   broker and readiness state before retrying and blocks rather than allowing a
   possibly privileged duplicate to run concurrently.

Short preparation processes SHOULD run under a manifest-bearing runner or
service-manager operation that survives or can be queried after daemon loss.
Correctness never depends on a daemon shutdown hook.

### BP-8: Concurrent sessions share exclusive preparation

Sessions needing the same project entry and target generation share one
preparation state. One supervisor owns the current attempt; other local or HA
supervisors observe it and wait. They do not run duplicate commands. A ready
proof unblocks all dependent sessions whose approval/config digest matches.

Entries form a dependency DAG. AH rejects missing ids and cycles during config
validation, claims entries in deterministic dependency order, and bounds
parallel work across unrelated entries and projects.

## 4. Daemon crash and smooth-upgrade behavior

Unplanned daemon replacement and smooth upgrade use the same durable state,
runner adoption, and reconciliation machinery:

- **Daemon crash, same host generation:** adopt surviving session and
  preparation runners first. Reuse a current ready proof. Probe and prepare only
  a prerequisite that is no longer ready.
- **Host reboot:** invalidate host-generation proofs, run approved host
  preparation, re-establish branch resources, boot/prepare execution
  environments, then resume progressing sessions.
- **VM/devcontainer restart:** retain host proofs when still valid, invalidate
  the changed execution-environment proof, prepare inside the new generation,
  then launch there.
- **Smooth daemon upgrade:** the successor adopts ready proofs, open attempts,
  and surviving runners. A daemon generation change alone never reruns a
  preparation command or injects a recovery message.
- **Configuration change during upgrade:** the changed entry invalidates
  approval for future preparation and session launches. Existing live runners
  are adopted uninterrupted; if one later needs replacement, recovery remains
  blocked until the new digest is approved and ready.
- **Successor crash:** the durable upgrade transaction decides which daemon
  generation restarts. The restarted owner then reconciles preparation and
  session obligations; the predecessor cannot resume ownership after a
  committed handoff.

Smooth upgrade may commit while a changed, unapproved project entry blocks
future launches; it does not roll back a healthy daemon upgrade or kill an
already-running session merely because project configuration changed.

## 5. VM and devcontainer integration

The high-level AH environment adapter, not the low-level VM/container API, owns
preparation:

1. resolve and approve host-target entries;
2. make host providers ready;
3. create/start/resume the VM or devcontainer;
4. materialize or attach the branch workspace;
5. execute approved `target = "execution-environment"` entries through the
   environment's normal command channel;
6. prove readiness inside that environment generation; and
7. dispatch the agent through the normal executor/session channel.

Images and devcontainer lifecycle hooks may install stable prerequisites, but
they do not bypass the AH approval record for repository-configured commands.
Preparation output and approval never enter reusable images, snapshots, or
container layers containing user secrets.

## 6. Observability and controls

AH exposes per entry:

- resolved digest, approval status, approver and approval time;
- target, environment generation, readiness and last probe time;
- current owner/attempt, next retry, blocked reason, and log path; and
- dependent session ids and whether each is adopted, waiting, or ready to
  launch.

The cohesive CLI/API surface supports list, explain, approve, revoke, probe,
run/retry, and logs. Revocation prevents future execution immediately but does
not kill an already-running project service without a separate authorized stop
operation. `ah config --explain-security` includes the resolved preparation
entries and approval state.

## 7. Verification requirements

Integration tests use real AH daemons, service managers, project configuration,
VM/devcontainer runtimes, branches, preparation commands, and third-party agent
binaries. Only the LLM API is mocked when an agent is involved.

### 7.1 Layered boot and privilege evidence

Exhaustive reconciliation testing must not imply that every test reboots a host
or that the normal suite has general `sudo`. Verification is composed from
these layers:

1. **Model and state-machine tests** enumerate same/new boot generation, same/new
   daemon generation, approval/config digests, ready proofs, live/absent/
   ambiguous broker operations, and crashes before and after every durable
   transition. A deterministic boot/environment-generation source and broker
   result port are test seams, not production evidence.
2. **Unprivileged process integration** runs real daemon processes, durable
   SQLite/PostgreSQL state, reconciliation, REST/SSE, approval, and the broker
   protocol. A constrained same-UID fixture proves ordering and denial behavior;
   an optional rootless Linux user namespace proves an actual UID/capability
   drop within that namespace. These tests must be labelled contract evidence,
   not host-root or reboot E2E evidence.
3. **Opt-in host-kernel integration** uses a separately approved test-substrate
   broker to allocate only typed, bounded fixtures: delegated cgroup subtrees,
   isolated namespaces, owned process/link handles, resource limits, fixed
   installed services, and kernel evidence. This layer proves real cgroup OOM,
   delegation, process/service failure, network partition, privilege reduction
   by the fixed fixture, and cleanup without paying guest startup cost. It does
   not prove host reboot or package installation/autostart. It never runs a
   caller-selected or developer-writable artifact as host root; a current build
   can run only as an immutable artifact under a separate per-artifact approval
   and hardened fixed profile on a host that explicitly accepts that risk.
4. **Disposable-guest integration** proves production boot identity,
   service-manager autostart, broker authority, execution of current privileged
   components, immediate privilege reduction, readiness, and launch ordering.
   The immutable guest image independently installs the service and an exact,
   narrow test broker profile. The host-side controller runs unprivileged,
   survives the target, and owns guest power and evidence collection. It never
   obtains `sudo` through AH.

The host test-substrate broker is not the session sudo broker or the
privileged-prerequisite executor. It MUST NOT recreate the filesystem daemon's
prohibited `RunElevated` request. It accepts operation-specific schemas rather
than a caller-selected executable, argv, environment, working directory, PID,
service name, path, or shell. It cannot reboot the host, mutate unrelated
services, or run a caller-selected/developer-writable build artifact as host
root. An optional operation may name one immutable artifact digest and fixed
execution profile only after a distinct per-artifact approval; approving the
broker does not approve that artifact. Each returned handle is unforgeable,
names one broker-owned resource, is confined beneath fixed resource and path
limits, and is revoked and cleaned on lease expiry or explicit release. Process
operations use a stable process handle rather than a reusable numeric PID.

Starting this broker is a separate explicit developer action, such as a dedicated
`just start-ah-test-substrate-broker` prerequisite. That exact command may use a
project-selected self-verifying execution profile, or another mechanism chosen
by the developer, before installing the narrow broker. AH treats it like any
other opaque approved prerequisite and gains no dependency on that verifier.
Enrollment binds the broker's typed policy manifest, repository/trust domain,
caller security domain, and boot generation. No root password, general sudo
rule, reusable root bearer token, or developer-writable privileged policy is
retained by the broker.

Because an agent and the test command may share the developer's UID, filesystem
socket mode and peer UID alone are not an authorization boundary. The broker
requires a dedicated OS identity/security domain and a private capability
channel held only by the surviving test controller. The channel is not inherited
by agent processes and is absent from their mount/IPC namespace; no credential is
placed in an environment variable or developer-readable file. Tests MUST prove
that a hostile process running as the developer and from an agent sandbox cannot
connect, steal/replay authority, widen an operation, substitute a path, exploit
PID reuse, or affect resources outside its issued handles.

The tested prerequisite may use that pre-enrolled guest profile to bring up
only target-side fixture resources: for example, a delegated cgroup subtree,
isolated network namespace, mount/daemon socket, or the real filesystem snapshot
daemon. It may then return narrow handles/delegation or run as the declared
unprivileged fixture identity. For this fixture, the independently installed
profile fixes executable identity, permitted
argv, working-root constraints, drop-to identity, capabilities/handles, and
resource limits. Repository configuration cannot turn it into a root shell,
elevate the outer test runner, or widen it to arbitrary paths. The test asserts
that unrelated `sudo`/broker requests fail.

This is not circular. Guest image construction/enrollment is the independent OS
trust anchor; the outer controller remains able to stop and delete the guest if
AH never starts. Inside the guest, the test still drives the real AH interactive
approval surface, verifies the resolved digest, and then exercises the real
prerequisite path. A changed command selects either another pre-enrolled safe
fixture variant or denial, and always requires a new AH approval.

Trusted CI may instead declare a disposable-executor policy in advance as described by
BP-5b. Tests MUST prove that the same workspace on a non-disposable executor,
an agent-set `CI=true`, or a copied policy receipt cannot enable that relaxation.

The host broker is the normal fast path for real Linux kernel fault campaigns;
its absence is an explicit capability skip, never a pass. Prepared guest images
and copy-on-write overlays place the smaller boot/candidate-root matrix
immediately before the fault barrier. Exhaustive crash-boundary cases use layers
1 and 2. The real guest matrix contains a small representative set: autostart
after abrupt guest stop/restart with a new boot identity, execution of the
current privileged prerequisite, crash during that bootstrap, and reboot after
ready-proof publication. A dedicated disposable host may additionally exercise
an exact current artifact after separate per-artifact approval, but it does not
replace boot evidence. Linux/NixOS may be a pull-request smoke lane; slower
macOS and Windows reboot cells are scheduled/nightly and required for releases
advertising those platforms. Skipped privileged cells are coverage gaps, never
passes.

The executable model required by
[Agent Session Supervision §12](Agent-Session-Supervision.md#12-formal-failure-model-and-assurance-contract)
includes the prerequisite approval/readiness gate, readiness invalidation on
host reboot, supervisor replacement, finite failure, and eventual preparation
under stable recovery assumptions. Its invariant requires every authoritative
execution to have both approval and a current ready proof. The model begins
after the exact digest has a valid human or pre-enrolled disposable-CI policy
approval because granting that authority is an external trust decision, not a
fair system action. Concrete trace refinement and the scenarios below remain
responsible for digest-change invalidation, privilege reduction, trust-domain
binding, and exact command behavior.

Required scenarios include:

- first approval, unchanged reuse, command/config change, optional approval-input
  change, revocation, wrong project, and wrong machine/executor trust domain;
- a self-describing checksum change proposed by project tooling and blessed only
  by one authenticated developer gesture over the resolved old/new command;
- denial of blessing from an agent/session capability, and narrowly scoped
  unattended approval from a pre-enrolled disposable-CI policy;
- daemon crash before/after every durable preparation boundary;
- a command still running during daemon crash and an ambiguous external effect;
- multiple sessions and supervisors contending for one preparation entry;
- host reboot ordering with the real filesystem snapshot daemon command and
  readiness check on supported Linux/macOS lanes;
- VM and devcontainer recreation with host and in-environment entries;
- smooth daemon upgrade with a current ready proof, live preparation attempt,
  changed configuration, and successor crash before/after commit;
- unavailable non-interactive bootstrap authorization and failed privilege-drop
  proof blocking without password capture;
- preparation failure preserving branch/session obligations; and
- unique full logs, compact success output, and log paths/sizes on failure.

## 8. Acceptance invariants

1. No new or recovered agent execution launches before every applicable
   preparation entry has an approved, current ready proof.
2. No project-configured preparation command or command-based probe runs before
   human approval or an explicitly pre-enrolled disposable-CI policy approval of
   its current resolved digest.
3. Any security-relevant entry or declared approval-input change invalidates
   prior approval and blocks background execution until reapproval.
4. A daemon, supervisor, host, VM, or devcontainer crash cannot lose or falsely
   complete a preparation obligation.
5. At most one valid preparation attempt runs for an entry and target
   generation.
6. Smooth daemon upgrade and same-boot daemon restart reuse current readiness
   and adopt surviving work without unconditional command reruns.
7. Every command is idempotent, begins at the enrolled privileged-bootstrap
   boundary, and is authored to reduce immediately to the minimum runtime
   identity/capabilities. Where policy requires observable drop proof, missing
   authority or proof blocks visibly; AH does not certify arbitrary command
   safety or closure integrity.
8. Preparation failure never completes or deletes a dependent session or
   branch obligation.
9. Local, VM, devcontainer, and fleet paths use the same approval and readiness
   semantics.
10. Advertised unattended reboot recovery has a real integration proof for its
    privileged and unprivileged preparation paths.
11. No build of `ah-fs-snapshots-daemon`, the per-worktree test daemon
    included, serves `RunElevated`, `RegisterDecisionToken` or another generic
    command-execution request, and an agent's approved elevation never reaches
    the snapshot daemon (☐ Proposed, 2026-12-10;
    [Sudo-Broker.md → Reconciliation](Sandboxing/Sudo-Broker.md#reconciliation-with-the-privileged-session-prerequisites),
    acceptance criteria ELEV-AC1 and ELEV-AC2).

## References

- [Configuration](Configuration.md#branch-ensure-privileged-session-prerequisites)
  — exact `[[branch.ensure-privileged-session-prerequisites]]` configuration
  schema.
- [Agent Session Supervision](Agent-Session-Supervision.md) — durable session
  obligation and recovery ordering.
- [Agent Session Supervision formal model](Formal/Agent-Session-Supervision/README.md)
  — executable prerequisite gate and crash/reboot recovery abstraction.
- [Task & Branch Resource Management](Task-Resource-Management.md) — durable
  branch/provider obligations and restart reconciliation.
- [Daemon Hot Upgrades](Daemon-Hot-Upgrades.md) — generation handoff and
  survivable session-runner adoption.
- [Session Starting Points](Session-Starting-Points.md) — workspace
  materialization inside local, VM, and devcontainer environments.
- [VM Orchestration Overview](VM-Orchestration/VM-Orchestration-Overview.md) —
  low-level VM lifecycle and high-level AH adapter boundary.
- [Devcontainer Design](Nix-Devcontainer/Devcontainer-Design.md) — project
  environment and container bootstrap design.
