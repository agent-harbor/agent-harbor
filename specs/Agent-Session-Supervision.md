---
title: Agent Session Supervision
status: Draft
last_updated: 2026-10-21
---

<!-- cspell:words Apalache bootid Byzantine cgroupfs pidfd reapproval rediscoverable STONITH systemd TLAPS SIGFPE -->

# Agent Session Supervision

## Summary

Starting a third-party agent through Agent Harbor (AH) creates a **durable
session obligation**. AH must keep that session capable of making progress
until the session produces durable completion evidence or an authorized actor
chooses a terminal outcome. The operating-system process is only one temporary
execution of the session. Its disappearance after an out-of-memory (OOM) kill,
agent crash, daemon crash, planned maintenance, host reboot, network partition,
or executor loss does not complete the session and does not release the
obligation.

The AH daemon is the session's supervisor. It starts automatically with the
installed AH environment, reconciles open obligations at startup and
periodically, adopts executions that survived a daemon restart, and otherwise
fences and resumes the same durable session. Resumption is capability-driven:
some agents need a cause-specific continuation instruction, some resume an
unfinished turn from their native history without input, and remote jobs may
only need AH to reconnect.

This specification defines the desired behavior. The implementation and
verification sequence lives in
[Agent-Session-Supervision.milestones.org](../milestones/Agent-Session-Supervision.milestones.org).

## Relationship to resource and session lifetime

[Task & Branch Resource Management](Task-Resource-Management.md) establishes
that creating a branch or substrate resource creates a durable cleanup
obligation. Session supervision is the complementary **continuity obligation**:

- a branch remains present until authorized cleanup; and
- an open, progressing session remains managed until confirmed terminal.

The two obligations share persist-before-create, reconcile-after-crash,
confirm-before-terminal, and fence-before-replace rules. Closing a session may
release session-scoped processes, sandboxes, mounts, and runtime references,
but it does not delete the durable branch unless a separate branch policy
authorizes that cleanup.

[Session Lifecycle](Session-Lifecycle.md) owns the durable `Session` identity
and message-delivery abstraction. [RunningAgent](RunningAgent.md) is an
ephemeral handle to one live process or remote transport. This specification
owns the desired progress state, supervision lease, recovery decision, and
proof that permits the durable session obligation to close.

## Goals

- Make process, daemon, and host failure recoverable without silently
  converting active work into `stopped`, `failed`, or completed work.
- Preserve the same AH session identity, history, branch, agent-native or
  remote continuation identity, and launch policy across executions.
- Prevent split-brain execution and duplicate remote jobs, prompts, tool calls,
  or authoritative outputs during recovery.
- Select recovery mechanics and continuation input from proven capabilities of
  the exact agent, integration, and version being run.
- Make inability to recover durable, visible, retryable, and operable rather
  than manufacturing a terminal outcome.
- Verify the end-to-end promise with real AH components and real third-party
  agent binaries while mocking only the LLM API.

## Non-goals

- Supervising a vendor process that was started outside an AH launch surface
  and was never enrolled as an AH session.
- Promising that every vendor, version, or remote provider is resumable. AH
  fails closed or obtains an explicit best-effort choice when it cannot prove a
  recovery strategy before launch.
- Hiding provider outages, revoked credentials, corrupted native state, or
  irrecoverable branch data. These block recovery and require escalation; they
  do not make the obligation disappear.
- Providing global exactly-once execution across APIs that expose neither
  idempotency nor request-status lookup. AH provides exclusive ownership,
  stable instruction identities, reconciliation, and honest ambiguity states.
- Keeping an OS process running while a session is intentionally awaiting
  input, suspended, or backed by an already-running remote job.

## 1. Durable obligation contract

The following requirements are normative.

### SS-1: Persist before launch

Before AH starts a process, submits a remote job, or makes another externally
visible allocation for a supervised session, it commits a `SessionObligation`
and a redacted `LaunchCapsule`. A crash after that commit leaves recoverable
intent. AH must never create an untracked execution and attempt to record it
afterward.

A workspace the launch allocates for itself (an isolated working copy, a
branch) is such an allocation. Before the workspace exists the launch cannot
know its path, and so cannot know its complete capsule. It therefore commits the
obligation first, naming the branch the workspace will be created as, with a
provisional capsule, and replaces that capsule once the workspace exists and
before anything else is allocated (section 3.1, rule 7).

The obligation covers sessions started by AH task, ask, direct agent, TUI,
REST, ACP, GUI-automation, and cloud-job surfaces. Every surface must use the
same library-owned admission and start transaction. A process launched directly
through a vendor CLI, without AH enrollment, is outside this contract.

**Surfaces that stay unmanaged.** The production launch inventory
(`PRODUCTION_LAUNCH_INVENTORY`, `crates/ah-session-supervision/src/production_inventory.rs`)
classifies every surface. A launch through a surface not yet admitted is
unmanaged and claims no ledger row; its session row, once `stopped` or
`interrupted`, is labelled `legacy_unmanaged` as SS-2 says.
_Operator decisions 2026-12-10:_

- **Unmanaged for now.** VM, in-VM and cloud-VM launches
  (`RestVmOrContainerSession`, `InVmExecuteAgent`, `CloudVmOutbox`) and
  `ah ask` / `ah research` (`AskOrResearchLocalAgent`).
- **Which ledgers M4 admits.** Milestone M4 (deliverable 3) admits the
  launches of a single-owner daemon and of a self-hosted daemon whose ledger
  is PostgreSQL. A hosted server that runs no session itself waits for M5's
  executor assignments; until then its launches stay unmanaged or
  `legacy_unmanaged`, with no ledger row.
- **Direct launchers** are supervised by default on Linux once §3.2
  "Supervised by default" holds; until then, and when opted out, they are
  unmanaged.

_Operator decision 2026-12-19 (a manager decision of 2026-12-10, now
operator-approved):_ the low-level spawn primitives, `AgentExecutor::spawn_agent_process_with_env` and
`PtyRunningAgent::spawn`, start nothing without one of two witnesses: an
`AttestedManagedLaunch` (the launch adapter committed the obligation and
consumed the launch fence, §3.1 rule 4), or an
`UnmanagedLaunch::declare(surface)` naming a surface the inventory classifies
as unmanaged. Every unmanaged launch is therefore declared and attributed to
an inventory surface.

_Operator decisions 2026-12-19:_

- **Container sessions.** The inventory's `RestVmOrContainerSession` covers
  container sessions as well as VM sessions. Container sessions stay
  unmanaged with it, since one handler serves both.
- **Declaring a surface that may be managed.** A direct launch is managed by
  default and unmanaged when opted out. `declare` accepts a surface whose
  launch can be unmanaged (not yet routed, or managed only on request), and
  refuses one the inventory classifies `Managed`, so a managed surface cannot
  bypass admission by declaring itself unmanaged.

### SS-2: Remain open until proven terminal

An obligation remains open while its desired state is `progressing`,
`awaiting_input`, or `suspended`. It closes only after AH durably commits one of
these facts:

1. **Completion proof** — the integration's capability-specific protocol
   proves that the session reached an explicit terminal result.
2. **Authorized cancellation** — the owner, an authorized manager, or policy
   cancels the session and AH confirms that no execution remains able to
   produce authoritative output.
3. **Authorized abandonment or deletion** — an actor with the required
   permission explicitly accepts loss of continuity and AH applies the same
   fencing and confirmation rule.

A process exit, closed PTY, lost recorder connection, stale heartbeat,
non-zero exit code, retry limit, missing credential, daemon shutdown, or host
reboot is not completion proof by itself.

### SS-3: Blocked recovery is non-terminal

If AH cannot resume safely, it records `recovery_blocked`, preserves the
obligation and durable resources, explains the blocking condition, alerts the
owner, and retries when policy or evidence permits. Backoff may reduce retry
frequency, but exhaustion of an automatic retry budget does not close the
obligation.

### SS-4: Preserve identity and continuity

A recovered execution belongs to the same AH session and continues the same
history. It must reuse a proven native, protocol, thread, conversation, or
remote-job identity. If an integration can only create a fork, AH labels the
result as a fork and does not claim that the original obligation was resumed.

This native-identity preservation rule applies to automatic recovery with an
unchanged execution profile. An authorized agent/model transition under §7
may deliberately create a new agent-native identity from a durable AHR
continuation checkpoint while preserving the AH session identity. It is
recorded as an execution-profile transition, never misreported as native
resume. The same rule applies whether a developer or the running agent
initiated the request.

### SS-5: The supervisor and its prerequisites are recoverable

The supervising daemon may crash or be replaced at every transition. All state
needed to salvage, fence, prepare the branch environment, resume, and adopt a
session is durable or rediscoverable; no correctness decision depends on daemon
memory or a shutdown hook.

Before any new or recovered agent execution launches, AH satisfies the branch's
approved `branch.ensure-privileged-session-prerequisites` contract from
[Privileged Session Prerequisites](Privileged-Session-Prerequisites.md). A
missing approval, unavailable privileged bootstrap, failed privilege drop, or
unready prerequisite blocks recovery without closing the session obligation.

### SS-6: A lost or stopped execution does not close the obligation

An execution ends dormant in one of two ways, and neither is a fact SS-2
accepts as closing an obligation
([§2.1](#21-the-persisted-status-taxonomy-and-why-the-terminal-end-has-two-axes)):

- A **lost** execution is recorded `interrupted`. The causes are a crash of
  the agent by a signal, a non-zero exit code that no stop explains, a
  recorder that vanished or that no one restarted within the adoption grace
  period, a daemon restart or host reboot that left the row `running`, a
  launch that lost its terminal, and a `SIGTERM` that a recorder or launch
  receives at a reboot or logout.
- A **deliberate** stop is recorded `stopped`. The evidence that tells the two
  apart is the stop record written before or without any signal, such as the
  `stopping` row or the task-manager stop of
  [Session-Activity-States.md § How an execution ends](Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12).
  A non-zero exit that has such a stop record stays `stopped`; one that has
  none is `interrupted`.

Neither status, and no exit code, signal, or classification of a status string
(including the conservative classification of a pre-ledger session row),
commits terminal desired state, completes the obligation, or releases the
session's activation payload pins or other resources. A pre-ledger row whose
status is `stopped` or `interrupted` is labelled `legacy_unmanaged` and stays
open, and every in-use guard that decides whether a starting point or an
image artifact may be tombstoned counts a `stopped` or `interrupted` session as
holding it. A lost execution leaves the obligation selectable and claimable by a
supervisor. When a completion proof races a lost execution or a recovery
claim, the obligation closes only through the §8 compare-and-swap, with a
proof for the current execution epoch; an `interrupted` status is never that
proof. How a `stopped` session is resumed is NI-OD5's and §5's to specify; this
requirement forbids only closing it.

## 2. State model

Desired progress and observed execution are independent dimensions.

| Dimension | State            | Meaning                                                                          |
| --------- | ---------------- | -------------------------------------------------------------------------------- |
| Desired   | `progressing`    | AH must ensure exactly one authoritative execution is active or being recovered. |
| Desired   | `awaiting_input` | The session is deliberately dormant until durable input arrives.                 |
| Desired   | `suspended`      | An authorized actor or policy has parked the session without closing it.         |
| Desired   | `terminal`       | A completion proof or authorized terminal action has been committed.             |
| Observed  | `absent`         | No valid execution is currently observed.                                        |
| Observed  | `salvaging`      | AH is allowing a prior execution to reconnect or be rediscovered.                |
| Observed  | `live`           | A validated execution under the current epoch is attached.                       |
| Observed  | `fencing`        | AH is invalidating and stopping a prior or ambiguous execution.                  |
| Observed  | `recovering`     | A claimed recovery attempt is restoring or resuming the session.                 |
| Observed  | `blocked`        | Recovery cannot proceed safely until a recorded condition changes.               |

`Dormant` in the Session abstraction is a projection of no current live
process; it is not a terminal result. For example, both `awaiting_input +
absent` and `progressing + absent` are dormant at the process layer, but only
the second requires automatic recovery.

### 2.1 The persisted status taxonomy, and why the terminal end has two axes

`sessions.status` — the column every `ah session` command and every monitor
reads, projected over REST as `SessionStatus`
(`crates/ah-rest-api-contract/src/types.rs`) — answers two questions at once,
and until it had words for both it could only answer one of them truthfully at
a time.

|                        | the work is still going | the work has ended                                   |
| ---------------------- | ----------------------- | ---------------------------------------------------- |
| **resources held**     | `running`               | `finished`                                           |
| **resources released** | —                       | `reclaimed`, or `completed` / `failed` / `cancelled` |

The outcome statuses (`completed`, `failed`, `cancelled`) say **how** the
work ended, and carry the claim that nothing of that session's is still
allocated. (`stopped` was once counted among them; it is a dormant status,
below.) They were, for a long time, the whole terminal end of the
taxonomy, which left the top-right cell empty:

- `finished` — **the work ended and this session's resources have not been
  released.** A sub-session whose agent has exited while its workspace clone
  is deliberately preserved. Terminal on the work axis; still holding on the
  resource axis.
- `reclaimed` — **this session's resources have been released, and no outcome
  is claimed for it.** Reached from `finished` when teardown lets the substrate
  go without a verdict ever having been produced. A session that _does_ have a
  verdict records it as `completed` / `failed` / `cancelled`, which already
  imply nothing of theirs is held.

This is the axis [Task & Branch Resource Management](Task-Resource-Management.md)
and `ResourceIntentState` (`crates/ah-local-db/src/resource_intents.rs`,
`Creating → Running → Terminating → terminal`) already model one layer down.
Sessions conflated the two, and the cost was measured: a reviewer that had
exited with status 0 had to keep claiming `running`, together with both its
siblings, for the thirty minutes until its run ended, because `running` was
false about the agent and `completed` was false about the clone. The only way
to avoid saying something false was to say nothing until the end.

Three consequences of `finished` and `reclaimed` are normative.

1. **Both new statuses are terminal.** No further events arrive for a session
   whose work has ended; the teardown that releases a `finished` session's
   resources is its _parent's_ work and publishes in the parent's stream. Every
   terminal check must admit both, because a monitor or waiter that does not
   recognize one does not report an error — it waits for ever on a session that
   will never change again. The predicate is
   `SessionStatus::is_terminal`, and the raw-column classifier the
   notification channel exits on is
   `ah_notification_routing::lifecycle_of_status`; the two must agree.
2. **`finished` is terminal and NOT released.** It is the one terminal status
   whose session still holds its substrate, so every in-use guard must count
   it — in particular the guards that stop a starting point or an image
   artifact being tombstoned while a clone taken from it is still on disk
   (`ah_local_db`'s `starting_point_in_use` and the tombstone claims beside
   it). `reclaimed` must not be counted by those guards, because it means the
   substrate went back.
3. **Neither carries an outcome.** `TerminalOutcome::from_status` answers
   `None` for both, deliberately: the outcome set is a strict subset of the
   terminal set. A caller that needs the verdict reads the run's report. A
   caller that needs to know whether to keep watching asks the terminal
   predicate, never the outcome mapping.

The status `finished` is not the event `session.finished`. The event
([Agent Notification Channel](Agent-Notification-Channel.md)) is one
notification about a whole unit of work reaching its outcome; the status is one
session's statement that its own work has stopped. A fan-out publishes one
event and settles N child statuses.

Two dormant statuses sit outside the two-axis table above, because they
end an execution and not the session (operator decision NI-OD5, 2026-11-10;
[Session-Activity-States.md § A stop or a lost execution does not end a session](Session-Activity-States.md#a-stop-or-a-lost-execution-does-not-end-a-session)):

- `stopped` — **someone decided the session stops**: an operator, a manager
  or policy. It is resumed on request.
- `interrupted` — **the execution was lost and nobody decided it**: a crash
  of the agent process (by a signal, or with a non-zero exit code no stop
  explains), a recorder that vanished, a daemon restart or host
  reboot that left the row `running`, a launch that lost its terminal, a
  recorder or launch that received the `SIGTERM` of a reboot or logout
  (operator decisions, 2026-11-12,
  [Session-Activity-States.md § How an execution ends](Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12)). It is
  the evidence the recovery rules of §5 restore and resume from (SS-2: a
  process exit, a lost recorder connection or a host reboot is not
  completion proof). Before NI-OD5 every one of these causes wrote
  `stopped`. A supervised execution that exits with status 0 without a
  completion proof is published `interrupted` too, so that its wait for the
  manager stays open (SS-15). Recovery acts on its §5 evidence, which is a
  wait, not on the status, so it is kept dormant and not restored.

Both are in `SessionStatus::is_terminal`'s set, because no further event of
that execution arrives, and both are `Dormant` and resumable; neither
releases the session's resources nor claims an outcome.

### 2.2 Children before parents, on both axes

§6 of [Task & Branch Resource Management](Task-Resource-Management.md) requires
children to be destroyed before parents. With two axes that obligation splits,
and both halves are enforced in
`crates/ah-notification-routing/src/fan_out_parent.rs`:

- a parent may not reach a terminal status, and may not publish its one
  `session.finished`, while any child's **work** is still going
  (`FanOutParent::all_children_terminal`; `finished_run` answers `None` until
  then, so the value a publisher needs does not exist before the ordering is
  satisfied);
- a parent's own **resources** may not be released while any child's are still
  held or failed to release (`FanOutParent::parent_may_be_released`). A parent
  marked done over an unreleased child resource is how that resource becomes an
  orphan: the parent row was the only thing that named it.

Keeping the two apart is what lets a fan-out publish its report and its event
_before_ tearing its children's workspaces down — which it must, because a
worker workspace is ephemeral by construction and a report assembled after
teardown is a report that is sometimes gone — while still refusing to call the
parent released over a clone that is still there.

The supervisor is level-triggered. It repeatedly drives observed state toward
desired state; it does not rely on receiving the one event that originally
announced a failure.

## 3. Durable supervision record

Each `SessionObligation` stores enough information for a different daemon on a
different boot or executor to recover it without relying on lost memory:

- AH session, task, branch, tenant, owner, and launch-surface identities;
- desired state, observed state, terminal outcome, and completion proof;
- agent software, integration kind, exact version or version constraint, and
  selected recovery-capability revision;
- native session, ACP session, remote thread, conversation, or job identity;
- the reference to its current redacted launch capsule ("Launch capsules"
  below): executable/runtime identity, working directory,
  arguments and policy settings, environment allowlist, sandbox and approval
  policy, model selection, workspace provider, and activation payload identity;
- process or remote-execution identity, process-tree containment identity,
  executor identity, host boot identity, start time, and latest heartbeat;
- monotonic session execution epoch, current supervision claim, lease deadline,
  and owner identity;
- recovery cause, attempt number, backoff state, stable recovery-instruction
  identity, request disposition, and captured provider response identity;
- the resolved privileged-session-prerequisite digest and ready-proof
  generation on which the execution launch depends; and
- timestamps and immutable event links sufficient to audit every transition.

Secrets are stored only as references to the existing secret system. Logs,
events, API projections, and recovery messages never expose secret values.

**Launch capsules.** _Manager decision 2026-12-10, approved by the operator
on 2026-12-18._ A launch capsule is a record of its own, one per profile generation
and execution epoch of the obligation, immutable once written; the
obligation names its current capsule, and "the launch capsule" elsewhere in
this specification means that one. A target launch writes the capsule of its
generation and epoch before it spawns (SS-1); no capsule is rewritten. The
one replacement is the first launch's: its provisional capsule is replaced
by the final one exactly once (§3.1 rule 7).

**`ContinuationLaunchSpec`.** _Manager decision 2026-12-10, approved by the
operator on 2026-12-18._ What a target launch consumes: a recovery relaunch (crash,
OOM, host reboot, maintenance, dormant resume) and the target launch of an
admitted profile or version transition (§7.5). It is read from the ledger,
never from the launching process's configuration:

- For an automatic relaunch it is the obligation's current capsule: agent
  software, integration, exact version, the recorded agent executable (its
  `sha256:` digest and canonical path, recorded at admission, SS-7), model
  selection, provider account and credential references, policy digests,
  AHR import mode and context policy, workspace provider, bound workspace
  and working directory.
- For a transition it is the admitted, open operation's target profile
  (§7.3) at the next profile generation; its executable is the one the
  target's own probe selects within the target's version constraint.
- Not pinned: the Agent Harbor runner of an automatic relaunch, which
  [Live-Upgrades.md](Live-Upgrades.md) OD-10 decides (the current runner,
  the recorded one when the current capability revision does not admit the
  recorded agent version); the capability revision, which SS-8 re-resolves;
  argv and environment names, rendered from the selected registry entry.

Before it spawns, a target launch compares the capsule projection of its
prepared launch with the spec (`ContinuationLaunchSpec::check`) and starts
nothing when any pinned field differs. Only an admitted profile transition,
or a `version_transition` for a newer executable of the same agent (§7.5),
changes the agent's identity; ambient drift is refused, not followed.

The runtime or installed-version payload named by an open obligation is a live
resource reference. Activation cleanup cannot remove it until the obligation is
terminal or a compatible migration has atomically replaced the reference. The
payload is the runtime the launching process loaded (section 3.1, rule 8).
The recorded agent executable is a live reference in the same way wherever
Agent Harbor can hold it (a Nix GC root for a store path; self-updating and
`npm -g` installs cannot be held, and Live-Upgrades.md says what a restart
does when such an executable is gone), and which executable and runner payload each restart uses is
specified in [Live-Upgrades.md § Which Binaries a Restart Uses](Live-Upgrades.md#which-binaries-a-restart-uses),
by restart cause and agent upgrade policy (`new-sessions` or `eager`). That
section also states when an old version may be collected.

All transition, claim, epoch, attempt, and terminal writes use database
compare-and-swap or equivalent transaction isolation. A stale supervisor cannot
overwrite a newer claim or a terminal proof.

### 3.1 What a launch records, and when it becomes live

A production launch adapter builds the capsule from the final launch values,
never from a copy it keeps for the purpose, and the library owns the redaction
so no adapter invents its own:

1. **Arguments.** Every option that takes a credential (`--api-key`,
   `--llm-api-key`, `--token`, a `bearer` scheme, an `Authorization` header,
   `-u` credentials, and any option whose name ends in `apikey`, `token`,
   `password`, `passwd` or `secret` and is followed by a value rather than by
   another long option) is removed together with its value, unless the value is
   a credential reference, a digest or an `env://` reference. A quantity such
   as `--max-token 4096` and a boolean flag such as `--show-token` are not
   credentials and are kept. An `--env NAME=value` keeps `NAME` and drops
   `value`. Secrets stay out of the capsule by being absent: a masked
   placeholder would fail the validator that guards the ledger. A launch
   whose projection the validator still refuses is itself refused before
   anything starts.
2. **Prompt.** The task prompt is user content of unbounded size that may
   itself contain secrets. The capsule records its SHA-256
   (`prompt:sha256:<hex>`) in the prompt's place; recovery reads the recorded
   prompt snapshot, not the launch argv.
3. **Environment.** Variable names only, sorted and de-duplicated; values are
   never read into the capsule. A credential with no registered reference (an
   explicit one-off key, a key supplied in the environment) is held in the
   vault as an entry associated with the session, and the capsule records the
   variable name and a `vault://` reference to the entry, never the value,
   because §3 allows a secret to be stored only as a reference. Recovery of
   the session reads the entry through the reference. _Operator decisions
   2026-12-10 (this wording pending the operator's review):_
   - **Deletion.** The entry is deleted when the session's obligation becomes
     terminal (SS-2) or the session is removed, so no key outlives its
     session. A REST status of `Failed` or `Cancelled` does not delete it: a
     session that looks failed may still hold an open obligation (SS-3), and
     its recovery needs the key. _Operator decisions 2026-12-18:_ as long as
     no relaunch of milestone M5 exists, a REST status of `Completed` deletes
     the entry at once; once one exists, `Completed` keeps the entry as `Failed` and `Cancelled` do, until the
     obligation's terminal commit or the session's removal. _Manager decision
     2026-12-19, open to the operator's veto:_ the relaunch that starts this
     second phase is M5's deliverable "Recover a session whose launch held a
     one-off provider key"; no other relaunch of M5 or M5a starts it. A session with no
     managed obligation row (one that never launched, or a `legacy_unmanaged`
     or `legacy_terminal` record) has its entry deleted at `Completed`,
     `Failed` or `Cancelled`.
   - **A key from the environment.** A provider key the user has already
     exported in the launching environment, one of the variables of
     [Credentials-Management.md § Credential Precedence for Proxied Agent Sessions](Credentials-Management.md#credential-precedence-for-proxied-agent-sessions)
     item 2 listed below, is carried to the daemon by a supervised launch and
     held in the vault under this rule like an explicit key. This settles, for
     provider keys, the §3.2 amendment of 2026-12-03 ("a setting the launch
     resolves from its environment ... is not dropped silently"). _Operator
     decision 2026-12-18:_ the provider keys are the API keys
     `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `CODEX_API_KEY`,
     `GEMINI_API_KEY`, `GOOGLE_API_KEY`, `AMP_API_KEY` and
     `COPILOT_PROVIDER_API_KEY`, and the subscription tokens
     `ANTHROPIC_AUTH_TOKEN` and `CLAUDE_CODE_OAUTH_TOKEN`. `GH_TOKEN` and
     `GITHUB_TOKEN` are not provider keys here; they stay with the
     forge-credential path. _Operator decision 2026-12-19:_ a launch carries
     every one of these variables that the launched agent itself reads and
     the environment exports, and no other, and the session's one entry
     holds them all as a versioned name→value map; an entry holding a bare
     key is read as an explicit key.
   - **The permit.** Retaining a one-off key for recovery needs its own
     permit, separate from the checks that govern the launch: the
     configuration key `supervision.retain-one-off-keys`
     ([Configuration.md § `[supervision]`](Configuration.md#supervision-section)),
     on by default, which an administrator can pin off. It is `org-scoped`
     ([Configuration.md § Organization-scoped values](Configuration.md#organization-scoped-values)):
     a launch uses its organization's value (operator decision 2026-12-18).
     When the permit is off, the launch proceeds without holding the key and
     warns that the session cannot recover unattended, with the code
     `one-off-key-retention-disabled` through the channel of the no-vault
     warning below (operator decision 2026-12-18); its recovery then reports
     the missing-credential cause below.
   - **No vault.** On a device with no vault the launch proceeds without
     retention, as with the permit off, and warns that the session cannot
     recover unattended: on stderr for the CLI, in the task-creation response
     for REST ([REST-Service/API.md § Create Task / Session: a one-off provider key](REST-Service/API.md#create-task--session-a-one-off-provider-key)).
     _Operator decision 2026-12-18:_ the warning's code is
     `one-off-key-not-retained`. The `201 Created` body carries it in a
     `warnings` array of `{ code, message }`; `SupervisedLaunchReply` carries
     the same warnings to the CLI, which prints each on stderr. _Manager
     decisions 2026-12-19, open to the operator's veto:_ the `201 Created`
     body leaves out `warnings` when there is nothing to warn about, so a
     launch with no one-off-key warning gets the body without the field; a
     launch with no vault and the permit off warns
     `one-off-key-retention-disabled` only, not `one-off-key-not-retained`.

   A launch with a one-off key is refused, before anything starts, when the
   vault is locked; the error asks the owner to unlock it. _Manager decision 2026-12-19, open to the operator's veto:_ with the
   permit off a locked vault does not refuse the launch: the key will not be
   held, so the launch proceeds and warns `one-off-key-retention-disabled`.
   _Manager decision
   2026-12-10, pending the operator's review:_ the daemon checks the vault
   before the task row is written, so a refused creation leaves no task,
   session, obligation, workspace or process; over REST the refusal is
   `423 Locked` with the error code `vault-locked` and the unlock message in
   its body. When the
   entry is gone or cannot be read, recovery reports the
   missing-credential cause of SS-3: it does not guess a value, and it does
   not reuse another key, such as the credential of a different account. The
   obligation stays open, and the owner can supply the key again.

4. **Order.** The adapter commits the obligation and capsule (for a launch that
   allocates its own workspace, the obligation first and the final capsule once
   the workspace exists: rule 7) and pins the runtime payload; commits the
   allocation fence and the `allocated` phase;
   re-prepares the command independently and requires it to equal the
   committed capsule; then consumes the one-shot launch fence and spawns in the
   same step. A failure before the fence is consumed starts nothing. A failure
   at or after consumption (spawn error, or a spawn whose acknowledgement could
   not be written) leaves the consumed, outstanding fence in `launching`; the
   adapter never retries the spawn and never launches again under it, and
   reconciliation (section 4) resolves it with evidence.
5. **Live.** `launching` becomes `live` only with a verified process identity
   read from the process the executor started: PID, kernel start time, host
   boot id, and the containment identity the executor created (its process
   group). Where a platform cannot yet produce that identity (macOS and
   Windows until M4m and M4w), the obligation stays `launching`; an identity is
   never invented.
6. **Scope.** The start sequence covers a session's first launch. A relaunch
   after a stop, interruption or resume is a recovery attempt under a recovery
   claim (section 4), not a second start.
7. **Workspace.** A launch that allocates its own workspace names the workspace
   before it exists and keeps naming it while the obligation is open:
   - The branch id is derived from the session id, so a retry names the same
     branch. The obligation records it as both `branch_id` and owner identity
     (the branch is the ownership root), and the allocator is handed the same
     id. The allocator accepts a handed id only if an open obligation names it,
     and it looks for that obligation in the ledger the launch committed it to,
     not in a ledger of its own choosing. The launcher says which ledger that
     is. When the ledger is a SQLite file, the launcher sets
     `AH_WORKSPACE_RESERVATION_DB_PATH` to the file's path in the environment
     of the allocator process, and the allocator opens the file read-only. A
     launcher that sets nothing is the daemon's own server, whose ledger is the
     daemon's default database. The path is not a credential, and it never goes
     on a command line. The allocator refuses an id that the named ledger does
     not name, before it allocates anything. That covers another session's id,
     an id no launch reserved and an obligation that is already terminal. A
     launcher whose ledger is not a SQLite file (PostgreSQL, or in memory)
     cannot hand the allocator a file. _Operator decision 2026-12-19 (a
     manager decision of 2026-12-10, now operator-approved):_ the allocator asks the launching server, over that
     server's control socket, whether an open obligation in its ledger names
     the branch id. The server answers from its ledger, and the allocator
     allocates only when the answer is that one does; any other answer is
     refused as above, before anything is allocated. Until this is built,
     such a launcher's allocator accepts only an id that the daemon's
     default database names, so it cannot allocate a workspace this way
     (milestone M4, deliverable 3;
     `issues/2026-11-15-a-rest-server-whose-ledger-is-not-a-sqlite-file-cannot-allocate-a-workspace-through-ah-branch-create.org`).
     _Operator decisions 2026-12-19:_
     - _The request and its answer._ A read-only control request carrying
       the branch id, answered with whether an open obligation names it and
       the session that obligation belongs to. It changes nothing and may be
       repeated without effect; it reserves nothing.
     - _How the allocator finds the socket._ The launcher names it in the
       allocator's environment, as it names a SQLite file with
       `AH_WORKSPACE_RESERVATION_DB_PATH`, never on a command line.
     - _Who may ask._ The control socket is owner-only (§3.2 "Callers").
       The server answers only a peer the kernel attests outside every
       sandbox and refuses a sandboxed peer, as a launch is refused; the
       answer reveals only whether a named id is reserved.
     - _A server that cannot be reached._ The allocator refuses before
       allocating anything and does not fall back to the daemon's default
       database; the obligation stays open and `planned`, as for a failed
       allocator below.
   - Before the allocator runs, the adapter commits the obligation with a
     _provisional_ capsule: everything known without the workspace, with
     `workspaceBinding` = `provisional`, no arguments, and as working directory
     the directory the workspace is derived from. Nothing is launched from a
     provisional capsule.
   - After the allocator returns, the adapter replaces the provisional capsule
     exactly once, by compare-and-swap on its revision, with the final capsule:
     `workspaceBinding` = `bound`, `workspaceBranchId` = the branch, the realized
     working directory and the complete command. The swap is permitted only while
     the obligation is `progressing`, `planned`, without an allocation or launch
     fence and without a payload pin, and only to a capsule that is not itself
     provisional; the database enforces this, so no writer can replace a capsule
     a second time, and it changes nothing else: the obligation, its
     start-effect root and its runtime payload are those the provisional
     capsule named. The one other change is the capability the launch records
     (revision, version constraint and selection, section 6): it comes from
     probing the agent binary in the environment the launcher is handed, which
     does not exist before the workspace does, so the provisional capsule
     records that nothing was probed and recovery never relaunches from it. An
     exact replay returns the stored obligation. This is the only replacement
     of a capsule; a later generation or epoch writes a capsule of its own
     (§3 "Launch capsules").
   - An obligation that names a branch protects it for as long as the
     obligation is open, against two reapers. The death of the process that
     created or owned the workspace, a launcher or the daemon that ran the
     allocator, does not make it an abandoned resource: the owner-death teardown
     of a session-owned workspace and the leak collector leave a branch that an
     open obligation names. Only the obligation becoming terminal returns the
     branch to the ordinary rules. Reclaiming the branch of an obligation that
     stays open (a provisional capsule never bound, a failed allocation) is
     reconciliation (section 4), not owner-death teardown, and it is delivered
     by milestone M5. Until then it does not happen: such an obligation stays
     open and `planned`, and its branch stays, until an authorized action
     closes the obligation. The salvage reaper of the resource-intent
     reconciler does not yet consult the obligation, so the protection above
     does not extend to it.
   - A failed allocator leaves the obligation open and `planned`, with no
     fence: it starts nothing, and nothing can start the session from it.
8. **Runtime payload.** The payload a launch pins is the runtime the launching
   process loaded: the version of the activation store (or the immutable package
   root) its `AH_RUNTIME_ROOT` names, not whichever runtime the store's current
   pointer names when the launch happens. A daemon that still runs version 1
   after an activation made version 2 current starts sessions that run version
   1, and it is version 1 that their obligations keep alive. Only a process that
   names no loaded runtime falls back to the current activation.
   `AH_DAEMON_PAYLOAD_VERSION` is a fingerprint of the daemon executable.
   Whatever starts a daemon computes it, for source-built daemons as well, so it
   is not an installed-runtime marker, and a process with no other marker is an explicit
   development/source runtime. A process with an installed marker and an
   incomplete installation (a loaded runtime root and no activation store, or an
   activation store with no usable runtime) launches nothing.

**Account.** _Manager decision 2026-12-10, pending the operator's review._
The daemon resolves the session's account at admission, whether the launch
named it (`--account`, or `settings.account` over REST) or the selection
chose it, and pins it as an `AccountCredentialReference` bound to the
account's creation (`ah-credentials`). It passes the pinned reference to the
runner; nothing after admission resolves the account again. An account
replaced or recreated since, and a locked or malformed account registry,
refuse the launch before any allocation. A supervised direct launch can name
an account once the request carries `--account`, which §3.2 "The CLI" still
refuses (milestone M4, deliverable 2).

### SS-17: A native launch fixes and records its native session id before the spawn

_Operator decision 2026-12-09 (milestone M5a, Q2); this text approved by the
operator on 2026-12-09._ When a supervised session runs a native CLI whose
selected capability entry declares a launch option that fixes the native
session id (`DiscoveryMethod::FixedAtLaunch`, section 6), the daemon chooses
that id itself and records it before anything starts. Rationale: §3 requires
the obligation to hold the native session identity, and SS-4 requires
recovery to reuse a proven one; an id that only the lost process knew cannot
be resumed, and one AH chose and recorded first can. Satisfaction is observed
in the obligation of a supervised native launch, which names the native
session id before its launch fence is consumed, and in the argv the agent
was started with, which passes that same id.

- **Chosen by the daemon.** The daemon generates a fresh random UUID for the
  launch, in the format the entry's identity accepts.
- **Recorded before the spawn.** The id is committed as the obligation's
  native session id (`native_session_id`) before the one-shot launch fence is
  consumed (§3.1 rule 4, SS-1), so a crash at any later point leaves the id
  with the recoverable intent.
- **Passed with the entry's option.** The launch passes the recorded id with
  the option the entry declares (`claude --session-id <uuid>` for Claude
  Code). The capsule's arguments are the arguments actually passed, so they
  name the same id.
- **Write-once.** A recorded native session id is never replaced. Recording
  the same value again changes nothing; recording a different value is
  refused, and the recorded value stays.
- **No fixed-id option, no recorded-id resume.** An entry that declares no
  such option is not recoverable by resuming a recorded native id. Learning
  the id after the launch (from a hook, the native store or an output
  stream) is not specified here.

### 3.2 The daemon launches supervised sessions

_Operator decision 2026-11-25._ The operator's words: "It is fine if we rely on
the auto-daemonization a bit more and make the CLI front-ends thinner, just
telling the daemon what sessions should be spawned. This would allow the daemon
to manage the runner and do everything necessary." They are authoritative
requirements:

1. **The front-end asks; it does not launch.** A CLI front-end (`ah <agent>`,
   `ah agent start`, `ah task`, `ah ask` and every other launch surface of
   milestone M4) does not commit the launch obligation and does not start the
   runner. It asks the daemon to launch the session, reaching or starting the
   daemon through the existing auto-daemonization
   ([Auto-Daemonization.md § Discovery sequence](Auto-Daemonization.md#discovery-sequence-cli-side)
   and § On-demand spawn).
   _Principles council decision 2026-12-28, reversible:_ this holds for a
   supervised launch. Supervision becomes the default only once the request
   carries every launch option ("Supervised by default" below). A one-shot
   launch behaves as it does today. `ah agent start` asks the daemon only
   with `--supervised`, also from inside a session ("A launch from inside a
   session is a session of its own" below). A launch with `--acp-stdio`
   stays unmanaged and is outside milestone M4.
2. **The daemon commits before it spawns.** The daemon commits the launch
   obligation and capsule before the spawn, in the order of §3.1 rule 4: the
   launch adapter of rule 4 runs in the daemon.
3. **The daemon spawns and owns the runner.** The daemon starts the session's
   runner in the parenting model of
   [Live-Upgrades.md § Who starts the runner](Live-Upgrades.md#who-starts-the-runner)
   (a transient unit of the user manager where there is one, the daemon's
   double fork otherwise), so the runner still outlives the daemon, and the
   daemon manages it from then on.
4. **The daemon answers once the agent is live.** The daemon replies to the
   launch request once the agent has a verified process identity (§3.1
   rule 5).

_Operator decision 2026-11-26._ The request, its callers, its reply and the
older-daemon behaviour are decided (approved as written):

5. **The request.** The launch is a new request of the daemon's control RPC,
   `LaunchSupervisedSession`, carrying a `control_command_id` and a
   `payload_hash`
   ([Daemon-Hot-Upgrades.md § Control RPC](Daemon-Hot-Upgrades.md#control-rpc)).
6. **The callers.** Any process of the user may call it, and so may a
   sub-session's agent, under its parent's authority.
7. **The reply.** The reply carries the session id and an attachable handle.
8. **An older daemon.** An older daemon that cannot serve the request is
   replaced through auto-daemonization. When that is impossible, the CLI
   refuses the supervised launch; it never falls back to an unsupervised one.

How these are built (_amendment, M4 P3b, 2026-11-26_):

- **Request and reply.** `control_command_id` is the caller's identity of one
  launch, the same across its retries (1 to 128 ASCII letters, digits, `-`,
  `_`, `.`, `:`); `payload_hash` is `sha256:<hex>` of the request body, a
  JSON `SupervisedLaunchRequest` whose `task` is the body
  `POST /api/v1/tasks` takes, run on this host; its `providerKeys`, a
  name→value map left out when empty, carries the provider keys of §3.1
  rule 3 "A key from the environment". _Operator decisions 2026-12-19:_ a
  request with `providerKeys` and an explicit `llmProvider.apiKey` is refused
  with `invalid-request`; a sandboxed (sub-session) caller that sends
  `providerKeys` is refused with `unauthorized`. The reply's result is a
  `SupervisedLaunchReply` (task id, session id, execution epoch, the parent
  session for a sub-session, the task creation's `warnings` (§3.1 rule 3),
  and the handle: the session id, the `ah`
  arguments `session attach --launched <id>` and the REST path of its event
  stream) or a `SupervisedLaunchRefusal` with a code: `invalid-request`,
  `unauthorized`, `payload-mismatch`, `refused` and `unconfigured` started
  nothing; `ambiguous` means the launch fence was consumed without a
  verified identity, so the caller must not launch again and reconciliation
  decides (rule 4 of §3.1); `identity-unverifiable` is the answer where no
  identity can be verified (below). Types:
  `crates/ah-core/src/supervised_launch_wire.rs`.
- **The daemon's side.** The task is created in process through the body of
  `POST /api/v1/tasks`, with `supervised-launch:<control_command_id>` as its
  idempotency key, and its session is started by the task executor's managed
  launch (`crates/ah-rest-server/src/executor/managed_launch.rs`), which
  already commits before it spawns and publishes the verified identity. The
  daemon answers once the obligation is `live` with an identity
  (`crates/ah-rest-server/src/supervised_launch.rs`). _Amendment (M4 P3b
  review, 2026-11-26):_ the request must name exactly one agent launched
  once, because the reply names one session; a fan-out is refused
  (`invalid-request`) before the task is created, where it was answered
  for its first session after all of them had started. Where there is a
  user manager the runner is a transient unit of its own, as rule 3 asks
  (built in M4, 2026-12-03, as
  [Live-Upgrades.md § Who starts the runner](Live-Upgrades.md#who-starts-the-runner)
  describes); without one it is the daemon's child, in the daemon's unit (the
  shape §5 "Implementation" describes for a daemon-forked runner).
- **Idempotency.** While the daemon runs, a request under a known
  `control_command_id` with the same hash gets the first request's answer (a
  retry during the launch waits for it), and one with another hash is
  refused unexecuted (`crates/ah-server/src/supervised_launch.rs`). Across a
  daemon restart the idempotency key returns the task the first attempt
  created, and the reply waits for its obligation; nothing is launched twice.
- **Callers.** A peer the kernel attests outside every sandbox launches under
  the user's authority; the control socket is owner-only, so only the user's
  processes reach it. A peer inside a sandbox may launch only a sub-session:
  it names its parent (`parentSessionId`), and the daemon accepts it only
  when that session's live runner (its obligation's identity: PID, start
  time, this boot) is an ancestor of the peer in `/proc`
  (`crates/ah-session-supervision/src/launch_authority.rs`). Naming a
  session is not authority (§7.2). The sub-session takes the parent's
  organization, sandbox, tool allow-list and model provider, and may set no
  field that widens authority (SS-13: any change counts as a widening).
  _Amendment (M4 P3b review, 2026-11-26):_ the fields a sub-session may set
  are an allow-list, not a list of refused ones, so a field added to the
  task contract later is refused until it is judged safe here: `prompt`,
  `agents` (exactly one agent, launched once, with no launch command,
  settings or tier of its own), `output`, `parentSessionId`, `repo` (only
  mode `none`: it fetches nothing), `runtime` (only the parent's),
  `workspace_path` (only the parent's workspace, compared after resolving
  links, and replaced by it) and `working_copy_mode`; any value of any other
  field is refused. A parent that records no sandbox cannot be inherited
  from, so a sandboxed caller under it is refused. The review found that
  the earlier list of fourteen refused fields let a sandboxed agent name
  another workspace, an agent launch command, context files the daemon would
  read, webhooks and delivery, and dropped the parent's tool allow-list.
  This is not yet the parent's admitted execution contract narrowed for a
  child ([Execution-Profiles.md](Execution-Profiles.md) § "Admission"), which
  the SDK's sub-session spawn uses: fields the session record does not keep
  (secret shielding, sudo) fall to the daemon's defaults rather than the
  parent's. A peer whose sandbox state cannot be attested is refused.
  ☐ Planned (milestone M9m of the status-row plan): the caller's sandbox profile
  can refuse a sandboxed peer this, or allow it more
  ([SBP-AREQ8](Sandbox-Profiles.md#sbp-areq8-whether-a-sandboxed-agent-may-start-or-steer-sessions-is-a-permission-of-its-profile)).
- **An older daemon** cannot decode the request and closes the connection.
  The CLI reaches the daemon with the launcher's strict auto-daemonization
  recipe, which already replaces a daemon of another build it may replace;
  a daemon that still cannot serve the request (one the client may not
  replace, [Live-Upgrades.md § Daemon replacement](Live-Upgrades.md)) makes
  the CLI refuse the supervised launch with a message saying nothing was
  started.
- **The CLI.** `ah <agent> --supervised`, or the configuration key
  `supervision.launch` ([Configuration.md § `[supervision]`](Configuration.md#supervision-section)),
  routes a direct launch through this request and then becomes its viewer
  (`--detach` prints the session id instead). Options the request cannot
  carry yet (arguments after `--`, `--server`, `--executor`, `--account`,
  `--working-copy auto`) are refused, never dropped, and never run unmanaged
  instead. A direct launch that is not routed (the key `false` and no
  `--supervised`, or an explicit unmanaged mode, "Supervised by default"
  below) is unmanaged and claims no ledger row. The agent command a runner
  records is never routed again. _Amendment (M4 P3b review, 2026-11-26):_
  the request carries `--model`, `--cwd`, `--working-copy`, `--no-sandbox`
  and the prompt; every other launcher option is compared with its default
  and refused when set, so none is dropped (a dropped `--allowed-tools`,
  `--read-only-workspace` or `--secret-shield` would launch the agent with
  more authority than asked). The launcher's sandbox default is kept: the
  task asks for a sandbox unless `--no-sandbox` is given, as a direct launch
  sandboxes its agent by default and the daemon's task does only when asked.
  A configuration that cannot be loaded refuses the launch rather than
  reading `supervision.launch` as unset. A connection closed without an
  answer is retried once under the same `control_command_id` (a daemon
  replaced or crashed mid-launch closes it as an older daemon does); only a
  second such answer refuses the launch as one the running daemon cannot
  serve, and any other failure of the retry is reported as an unknown
  outcome, not as nothing started. A refusal code the CLI does not know is
  treated as `ambiguous`: only the codes listed above as starting nothing
  may be reported so. _Amendment (M4, 2026-12-03):_ a setting the launch
  resolves from its environment and configuration as well as from a flag is
  not dropped silently either, since the daemon's task sees neither. A
  provider key exported in the environment is carried and held in the vault
  (§3.1 rule 3, operator decision 2026-12-10). A Manager category the launch
  resolves from `--auto-answer` or `AH_AUTO_ANSWER` grants nothing, since the
  mandate is not a launch setting (_Approved 2026-12-27 by ZK (Manager
  mandate)._): the daemon reads the Manager's mandate from the workspace's
  trusted configuration
  ([Manager-Agent.md → The mandate and the consent rule](Manager-Agent.md#the-mandate-and-the-consent-rule)),
  and the launch warns that it is ignored (approval: pending). A priority from `AH_PRIORITY` or `[inbox] default-priority` is
  reported by the warning every launch that cannot store its priority prints
  ([Inbox-Prioritization.md](Inbox-Prioritization.md) § Session Priority),
  and the session is created at the default level (pending the operator's
  review). _Clarification (Sandbox Profiles SBP-M3, 2026-12-05):_ the
  launch's sandbox is the one it resolves from its flags, `AH_SANDBOX_PROFILE`
  and the `AH_SANDBOX_*` overrides, and its configuration's `sandbox.profile`
  and `[sandbox]` keys, since a profile selected by the configuration or the
  environment applies ([CLI/sandbox.md § Sandbox Profile Selection and Shared Flags](CLI/sandbox.md#sandbox-profile-selection-and-shared-flags)).
  The daemon's task sees neither, and its REST `sandbox` honours only
  nothing (the agent's command resolves `local`) and
  `profile = "disabled"` ([REST-Service/API.md](REST-Service/API.md),
  `sandbox`), so the CLI carries what the task can express and refuses the
  rest: a launch that resolved `disabled` (from `--no-sandbox`, a native
  bypass flag, `AH_SANDBOX_PROFILE` or `sandbox.profile`) asks for
  `sandbox.profile = "disabled"`; one whose spec is exactly the built-in
  `local` with nothing changing it asks for a sandbox with no settings; any
  other spec (another profile, or `local` changed by a `[sandbox]` key or an
  `AH_SANDBOX_*` variable) is refused before anything starts, naming the
  profile and whether it came from the environment or the configuration.
  The agent is never run under another sandbox than the launch resolved.
  Before this a supervised launch sent no `sandbox` for `--no-sandbox`
  (which the daemon then ran under `local`) and a plain sandbox for every
  other resolution, dropping a configured or environment profile. Closing
  the viewer's terminal ends only the viewer: the runner,
  its agent and the `live` obligation keep running, and `ah session attach`
  reattaches to the same execution
  ([Live-Upgrades.md](Live-Upgrades.md) OD-1). As built, the daemon runs the
  request's task single-turn and without a terminal: a session created from
  a task keeps no output configuration, so its agent is launched
  non-interactive (Claude with `--print`) and no keystroke a viewer sends
  reaches it. The target is an interactive session ("Supervised by default"
  below).

**Supervised by default.** _Operator decisions 2026-12-10._

- **The target default.** On Linux, `ah <agent>` is supervised by default:
  `supervision.launch` defaults to `true`
  ([Configuration.md § `[supervision]`](Configuration.md#supervision-section)).
  macOS and Windows keep "Where no identity can be verified" below until
  M4m and M4w.
- **An interactive session.** The daemon runs a supervised direct launch as
  an interactive PTY session whose output is retained, the kind of session
  `POST /api/v1/sessions` creates, not as a single-turn task: its agent is
  not launched `--non-interactive` (Claude not with `--print`), and the
  keystrokes a viewer sends reach it.
- **Until the default flips.** The default stays `false` until the request
  carries every launcher option and the interactive session works. The
  request is extended one option at a time, the most-used first. Until an
  option is carried, a supervised launch that sets it is refused before
  anything starts, as above; it is never run unmanaged instead.

_Operator decisions 2026-12-19 (manager decisions of 2026-12-10, now
operator-approved):_

- **Opting out.** `supervision.launch = false`, or `--unsupervised` for one
  launch, makes a direct launch unmanaged. `--no-record` and the passthrough
  modes are explicit unmanaged modes: they are never routed, whatever the
  key says.
- **The Manager.** The task carries the launch's resolved `manager` block
  (its timing, and `safety-prompts` when the launch names it), as
  `CreateTaskRequest.manager` does on `POST /api/v1/tasks`. The daemon's
  Manager answers the session's waiting items under the mandate it reads
  from the workspace's trusted configuration, whatever the block says
  (approval: pending).
- **Workspace-layer settings.** The task carries every other setting the
  launch resolves from layers the daemon's task does not see (the model and
  the sandbox among them). A launch that resolved a setting the task cannot
  carry is refused before anything starts; the setting is never dropped.
- **The surface.** The obligation names the surface that launched it: the
  `launch_surface_id` of a supervised direct launch names the direct
  launcher, not `rest-task`.

_Operator decisions 2026-12-19:_

- **How the request asks for an interactive session.** The request keeps
  the task body (the `manager` block and `completionCriteria` already ride
  it) and adds a field asking the daemon to create the session as
  `POST /api/v1/sessions` does. There is no second request shape.
- **Which modes "the passthrough modes" are.** Each is named by its flag
  in [CLI/direct-launchers.md](CLI/direct-launchers.md) before the default
  flips.
- **Conflicting requests.** `--supervised` together with `--unsupervised`,
  or with an explicit unmanaged mode, refuses the launch before anything
  starts, naming both flags; neither wins.
- **The direct launcher's surface id.** `direct-cli`, after the inventory's
  `DirectCliAgent` (SS-1 "Surfaces that stay unmanaged"), for every
  `ah <agent>` launcher.

_Manager decision 2026-11-26, not yet seen by the operator._ **Where no
identity can be verified** (macOS and Windows until M4m and M4w, §3.1 rule
5), there is no supervised launch yet: the CLI refuses `--supervised` there
and the daemon answers `identity-unverifiable`, launching nothing; launches
without it are unchanged. What a supervised launch answers on those platforms
is an open question for M4m and M4w.

**A launch from inside a session is a session of its own.** _Operator
decision 2026-12-22._ The rules below are authoritative requirements:

1. **Its own obligation.** A launch that a process of a supervised session
   (the parent) makes through a launch surface (`ah <agent>`,
   `ah agent start`, `ah task`, `ah ask` and the other surfaces of rule 1),
   from the parent's agent, its tools or its terminal, is supervised as any
   other launch: the daemon commits an obligation of its own for it (rules 1
   to 4) and starts its runner as a transient unit of its own, with its own
   process group and session cgroup (rule 3). The child is no member of the
   parent's containment.
2. **Independent lifetimes.** The end of the parent, and a stop, cancel,
   pause, fence or recovery of the parent, neither ends nor stops nor
   fences the child, and the reverse holds too. The parent's completion
   does not wait for the child. Each obligation is reconciled and recovered
   on its own (§4).
3. **The parentage is recorded, for display.** The child's session names
   the parent in `parentSessionIds`. The edge carries neither authority
   (§7.2) nor lifetime. _Manager's decision 2026-12-28, reversible:_ the
   daemon records the parent only when it attests that the caller descends
   from the parent's live runner (the `/proc` ancestry check that a
   sandboxed caller passes, `crates/ah-session-supervision/src/launch_authority.rs`).
   A launch whose named parent it cannot attest is launched without a
   parent, not refused, and its answer says that no parent was recorded
   and why, so that a missing edge (for example a launch through a
   terminal server outside the runner's tree) is visible.
4. **The parent lists its children.**
   [`ah session children`](CLI/session.md#ah-session-children--ah-session-tree)
   and `ah session show` (its `Children:` count) list these launches with
   the sub-sessions of a fan-out, and a session can call them for its own
   id from inside itself; from inside its sandbox it may ask for its own id
   only.
5. **The parent's final phase.** Before a session's completion is proposed
   (§8), its final phase reports the uncommitted files of its workspace and
   its children that are still running, so that its agent or its Manager
   decides what becomes of them. Neither blocks the completion, and the
   completion stops no child.
6. **Closing a branch.** Closing a branch that sessions work in (deleting a
   filesystem branch, [CLI/snapshot.md § ah branch](CLI/snapshot.md#ah-branch),
   or retiring a task's branch) first looks for sessions still active in it,
   whether or not they are related by parentage, and names them. What it
   does then is decided with the branch commands.

**How this differs from orchestrated sub-sessions.** The sub-sessions that a
fan-out or the SDK creates through the shared spawn path (`ah review`'s
reviewers, an `ah-lib` loop's workers, an SDK sub-session) keep the rules of
§2.2 "Children before parents": their parent publishes no terminal status
while their work goes on and keeps its resources until theirs are released.
A sandboxed caller keeps the authority rules of "Callers" above, whatever it
launches: it names its parent, the parent's live runner must be its
ancestor, and the child takes the parent's organization, sandbox, tool
allow-list and model provider and may widen none of them. Rules 1 to 6
concern the lifetime and the record of a launch, not its authority.

**Helpers.** ☐ Planned (M4 of the plan). _Principles council decision
2026-12-28, reversible._ A helper is a session that the agent of a sandboxed
session asks the daemon for, as a helper, to work for it: a sandboxed caller
of "Callers" above, which names its parent and runs under the parent's
authority. It is an orchestrated sub-session, not an independent child
(rules 1 to 6 do not apply to it):

- **Named at admission.** The request asks for a helper, and the daemon
  records the session as a helper of its parent when it admits it; the
  record says so wherever the session is shown.
- **Inside the parent's task.** A helper belongs to its parent's task and is
  listed in it; its spend counts on the root task, the task of the session
  that started the chain.
- **Bounded.** An agent starts at most 8 helpers in its lifetime; helpers
  nest at most 3 deep, depth 1 being a helper of the session that started
  the chain; and at most 32 helpers are started beneath one initiating agent
  in all, at every depth together. Only the host configuration changes these
  limits; a narrower limit of the task, its live authority and its spend
  limits apply as well, and a task without a budget still gets bounded
  helpers. The daemon counts at admission, in the ledger and in the same
  transaction that admits the helper, so that parallel requests and a
  restart of the daemon cannot exceed a limit. A request beyond a limit is
  refused before anything is allocated, with an error that names the limit:
  it does not wait, and it is not launched as an independent child instead.
- **Ended with an explicit cancel.** Cancelling the parent, or its task,
  ends its helpers. A fault of the daemon does not: the helpers are
  recovered like any supervised session.
- **Children before parents.** The parent publishes no terminal status while
  a helper's work goes on, and frees no resource before the helpers' release
  is witnessed (§2.2).
- **Sandboxed parents only.** Only a sandboxed session has this channel; it
  is offered to an unsandboxed one by no other route. What an unsandboxed
  session launches is an independent child (rules 1 to 6), and a launch
  whose sandbox state or required ancestry cannot be established is refused
  as "Callers" says.

The same agent's ordinary launches through a launch surface (`ah <agent>`,
`ah task` and the others of rule 1) stay independent children.

**Opting out inside a session.** A session's own supervision mode is not
inherited: `--unsupervised`, `supervision.launch = false`, `--no-record` and
the passthrough modes make a launch from inside a session unmanaged as they
do anywhere ("Opting out" above). An unmanaged launch is no session of its
own: it stays in the parent's session cgroup, ends with the parent and is
not listed as its child.

_As built (2026-12-28):_ a launch from inside a supervised session that the
daemon does not launch runs unmanaged in the parent's session cgroup and is
stopped with the parent. A supervised launch from an unsandboxed caller
records no parent: the daemon keeps `parentSessionId` only for a sandboxed
caller (`crates/ah-rest-server/src/supervised_launch.rs`). M4 of the plan
builds rules 1 to 5.

### 3.3 Runner heartbeats and lifecycle reports

_Operator decision 2026-11-25._ These are authoritative requirements. The
implementation details after them were approved by the operator on
2026-11-26, with the configuration-key condition: every user-facing knob is a
configuration key declared as [Configuration.md](Configuration.md) requires
(its scope, its flag form, its inventory entry, a test), and no ad-hoc
environment variable configures a runner.

1. **Heartbeat.** A runner sends a heartbeat every 5 seconds. It carries the
   runner's execution epoch and the state of its containment: the session
   cgroup, whether it is populated, and its `memory.events` OOM counters
   (`oom_kill`, `oom_group_kill`) as last read.
2. **Staleness.** A runner is stale after 3 missed heartbeats, 15 seconds after
   the last one the daemon stored. 15 seconds is inside the salvage window
   ([Daemon-Hot-Upgrades.md § Phase 4b](Daemon-Hot-Upgrades.md#phase-4b-instance-lease-re-adoption-remote--cloud-executors):
   at least the 120-second `reattach_window`). Read with SS-6 and §4 (this
   reading is an amendment, M4 P3, 2026-11-25), staleness alone never proves
   the runner gone: a stale runner is one that may still reconnect during
   salvage (§4 step 3), not one the supervisor may replace.
3. **Storage.** The daemon stores the latest heartbeat in one column of the
   obligation (`session_obligations.latest_heartbeat_json`, SQLite and
   PostgreSQL), and its arrival time in the existing `latest_heartbeat_at`.
   _Amendment (operator decision 2026-12-14, AD-AREQ9)._ A heartbeat is not
   written when it arrives; the daemon keeps the latest heartbeat of each
   session and its arrival time in memory, and writes the column and
   `latest_heartbeat_at` only when:
   - the report differs from the stored one in anything but its `sent_at_ms`
     (a new epoch, runner, boot or containment state);
   - the stored one is at least 60 seconds old (the coarse liveness mark: the
     column is never more than 60 seconds behind a live runner);
   - the report is an end record, which is always written at once; or
   - the daemon shuts down, which writes each session's latest heartbeat
     first.

   Rule 2's staleness is judged from the in-memory arrival time. A daemon
   with no in-memory heartbeat of a session (it has just started, or has
   replaced a daemon in a hot upgrade) treats that runner as _unknown_, not
   stale: the stored arrival time is at most 60 seconds old, not 5, so it
   cannot show three missed heartbeats. Such a daemon judges the runner only
   after one heartbeat interval has passed since it started, and finds it
   stale only by the in-memory arrival time from then on.
   - _Rationale._ A committed write that syncs to disk (`synchronous = FULL`)
     for every heartbeat of every session cost the idle daemon about
     ten commits a second at fifty sessions, each with the statements around
     it, and woke it at that pace on a host where nothing happened.
   - _Observation._ Satisfaction is observed at N idle sessions (the
     idle-session bench) as the daemon's committed writes of heartbeats per
     second: at most about N/60 (one per session every 60 seconds; N unchanged
     beats cause at most about N/12 writes), not N/5;
     in an end record and a shutdown that are written at once; and in a
     restarted daemon that waits a heartbeat before it calls a runner stale.

4. **The end record.** The runner's end record (the classified end of its
   execution, §5 "Implementation") travels to the daemon through the runner's
   in-memory replay buffer as a never-published carrier frame of sequence
   number 0, as the usage-timing carrier does
   ([Daemon-Hot-Upgrades.md § Daemon Recording Aggregator](Daemon-Hot-Upgrades.md#daemon-recording-aggregator)).
   A daemon that predates it ignores it.
5. **Disk spool.** A runner may also spool its reports to disk, in its runtime
   directory. The spool is optional and off by default, configurable, capped
   in size, and cleaned up.

The details below were settled in implementing these requirements (M4 P3,
2026-11-25); they were amendments, and are now approved by the operator
(2026-11-26, with the configuration-key condition above):

- **One report type.** A heartbeat and the end record are both a _runner
  report_ (`RunnerReport`, `crates/ah-domain-types/src/session_supervision/runner_report.rs`):
  its `kind` is `heartbeat` or `ended`, and both carry the session, the epoch,
  the runner's pid and host boot id, the time it was sent and the containment
  state; an `ended` report also carries the end record. The column holds the
  latest report, so after the end it holds the end record. A stored `ended`
  report of an epoch is never replaced by a heartbeat of that epoch.
- **Only the current epoch writes.** The daemon stores a report only for an
  open obligation whose `execution_epoch` is the report's epoch. A report of
  another epoch, of a session with no obligation, or of a terminal obligation
  is not stored. The runner learns its epoch from its launch arguments
  (`ah agent record --execution-epoch <n>`), which the daemon's launch (§3.2)
  takes from the launch fence it consumed. The epoch is the execution's, not
  the launch's: it is appended at the spawn and is not part of the capsule the
  launch attested (§3.1 rule 4), whose command a relaunch under a later epoch
  reuses. A runner that does not know its epoch (it was not launched through
  §3.2) reports none, and its reports are not stored. _Amendment (M4 P3b,
  2026-11-26): the environment variable is replaced by the argument, since
  [Configuration.md](Configuration.md) provides no internal handshake
  variables._ Storing a report
  changes neither the obligation's `revision` nor its observed state: it is
  evidence for reconciliation (§4), not a transition, and it must not make the
  compare-and-swap of a concurrent claim fail.
- **Only the runner reports.** The carrier travels on the runner's recorder
  control connection, which the kernel attests outside every sandbox
  ([Auto-Daemonization.md § The two-process model](Auto-Daemonization.md#the-two-process-model)).
  The daemon ignores a report on an event-producer connection, which any
  process may open in a session's name: a forged heartbeat would keep a dead
  runner looking alive. A report outside its carrier (an event of its own, or
  under a sequence number of its own) is dropped on any connection, never
  stored, written, uploaded or served: it carries PIDs and a cgroup path,
  which product events keep out. _Amendment (M4 P3 review, 2026-11-25)._
  A daemon stores no report of a runner it refused to adopt (§4,
  "Validating a reconnecting runner"): a runner that is not the obligation's
  validated execution must not keep it looking alive. _Amendment (M4
  deliverable 4, 2026-12-06), approved by the operator on 2026-12-06._
- **Replay.** The runner keeps its latest report (an `ended` one is never
  replaced by a heartbeat) and sends it again after every registration of its
  control connection; storing the same report twice changes nothing.
- **Storing on a busy ledger.** _Amendment (M5a step 5, 2026-12-12),
  proposed, pending the operator's review._ A report the daemon receives is
  not lost to a busy ledger: the runner sends it again only after its next
  registration, and an `ended` report that is not stored leaves its lost
  session without recovery (§4, "When the supervisor runs"). Storing a
  report takes the ledger's write lock before it reads
  the obligation (on SQLite a write as its transaction's first statement,
  as `BEGIN IMMEDIATE` would), so another writer that commits meanwhile is
  waited out on the busy timeout instead of failing the store at once with
  `SQLITE_BUSY_SNAPSHOT`; PostgreSQL's store is unchanged. A store that
  still fails because the ledger is busy is tried again, at most four
  attempts in all, 100 ms before the first retry and twice the previous
  pause before each later one. Each attempt itself waits on the ledger's
  busy timeout (60 s on the daemon's runtime connections) before it fails
  busy, so the bound is four such waits with 100, 200 and 400 ms between
  them, about four minutes in the worst case; the pauses only space the
  attempts. A report stored with its age (one the daemon held in memory and
  writes later, rule 3) keeps that age on a retry, plus the time the earlier
  attempts took, so a retry does not move its arrival time forward. A
  report still not stored after the last
  attempt is logged as an error naming its session, its epoch and its kind,
  and its error is returned to the connection's handler; it is not stored
  and no ledger record says so (the ledger is the busy resource). An `ended`
  report lost this way is the case of a gone runner ("What the spool is
  for", below): its end record stays in the runner's manifest (§3.4) for
  M5's reconciliation. Whether the daemon must instead keep such a report and
  store it later is open (milestone M5a, Q18).
  (`ah_session_supervision::runner_reports::store_carried_report` and
  `store_carried_report_aged`, `SessionObligationStore::record_runner_report`
  and `record_runner_report_aged`.)
- **Settings.** The knobs are the host-scoped keys of
  [Configuration.md § `[supervision]`](Configuration.md#supervision-section):
  `supervision.report-spool` (default `false`),
  `supervision.report-spool-max-bytes` (default 64 KiB),
  `supervision.report-spool-dir` (default: beside the runner manifest),
  `supervision.heartbeat-interval` (default 5 s),
  `supervision.stale-after` (default three intervals, 15 s) and
  `supervision.report-spool-retention` (default 7 days). The daemon reads
  them from the host's own layers when it starts and passes the runner's
  ones as its flags (`--report-spool`, `--report-spool-max-bytes`,
  `--report-spool-dir`, `--heartbeat-interval`); a runner reads only its
  flags. Rule 1's 5 seconds and rule 2's three missed heartbeats are the
  defaults. Bounds keep rule 2 true: the interval is 1 to 30 s, and the stale
  threshold at least two intervals and under 120 s, inside the salvage
  window. A value out of bounds is logged and its default kept.
  (`crates/ah-session-supervision/src/runner_settings.rs`.) _Amendment (M4
  P3b, 2026-11-26), under the operator's configuration-key condition._
- **Spool.** `supervision.report-spool` enables it, and
  `supervision.report-spool-max-bytes` caps it. It is the file
  `{session_id}.reports.jsonl` in `supervision.report-spool-dir`, or beside
  the runner manifest (the id encoded as
  in the manifest's own file name, so the file never leaves that directory),
  created `0600`, one report per line, written through a temporary file
  renamed into place. A report is appended when it is made; once a report is
  written to a connection the spool is emptied, since the latest report
  supersedes the ones before it. When an append would pass the cap the spool
  keeps the newest reports that fit, an `ended` one first; a single report
  larger than the cap is still kept, alone, so the cap never costs the latest
  report. A runner that starts finds its session's spool and replays its
  latest report first. A spool whose last report was delivered is gone when
  the runner exits; one whose last report never reached a daemon stays, as
  evidence only (next paragraph). _Amendments (M4 P3 review, 2026-11-25): the
  encoded name, the single-report case and the undelivered spool._
  **What the spool is for.** _Operator decision 2026-12-09; this text
  approved by the operator on 2026-12-09._ The spool covers only the
  daemon's absences while the runner is alive: a runner that is still running
  when a daemon comes back delivers its kept report through Replay. It is not
  the path by which the end record of a runner that has exited reaches the
  daemon: a later runner runs under a later epoch and stores nothing of an
  earlier one. The end record of a gone runner is the `ExecutionEndRecord` the
  runner writes in its manifest (§3.4), which recovery (milestone M5) reads
  from there. An undelivered spool that outlives its runner is evidence only,
  removed by the spool cleanup below. Rationale: the manifest already holds
  that record, and a second store of it would have to agree with the first.
  Observation: an agent that ends while no daemon runs leaves its end record
  in the manifest, and a daemon that returns while the runner is still alive
  stores the runner's kept report.
- **Spool cleanup.** _Manager decision 2026-11-26, not yet seen by the
  operator._ Rehydration removes the spool of a session whose obligation is
  terminal when the file holds no report or its latest report was delivered
  (the stored report is that report, or the end record of its epoch). It
  removes an undelivered spool only once the file is older than
  `supervision.report-spool-retention` (default 7 days). A spool of an open
  obligation, or of a session no obligation names, stays. Each spool it
  considers is recorded (removed and why, kept and why, or a failed removal),
  as the cgroup removals of §3.4 rule 4 are
  (`ah_session_supervision::runner_reports::clean_spool_directory`). No
  production rehydration path calls it yet, as for the cgroup removals.

### 3.4 What a supervisor reads from a runner's containment after its memory is lost

The fence of §4 step 6 and the cleanup of an ended execution follow these
rules (_operator decisions 2026-11-25_; the limits after rule 4 are
amendments):

1. **A zombie is not gone.** A member of the execution that has exited and
   not been reaped still counts as present; the confirmation that the tree is
   gone waits for its reap. This can delay a replacement, never permit an
   early one.
2. **The process-group fallback may confirm a replacement.** Where no session
   cgroup can be had, a confirmation from the root's process group and the
   remembered members (tier `ProcessGroupOnly`) is accepted for a replacement.
   That tier cannot see a member that double-forked out of the process group
   between two observations (an escapee): such a process is outside what the
   confirmation proves absent.
3. **The fence says which tier proved absence.** A confirmation that the
   execution is gone reports the tier that proved it: the session cgroup, or
   the process group.
4. **Rehydration removes the empty cgroups of ended executions.** When
   rehydration (milestone M4, deliverable 7) classifies a recorded execution
   as ended, it removes the empty runner and session cgroups of that
   execution, and records each removal.

The limits of rule 4, settled in implementing it (_amendment, M4 P3,
2026-11-25_): an execution is ended when its root is gone and its session
cgroup empty. The runner's cgroups are its empty leaf and its subtree
(`ah-runner-<session>-<pid>`), removed only once the runner is gone too.
Nothing that holds a process is removed: the kernel refuses to remove a
populated cgroup, and rehydration also leaves a session cgroup alone while its
runner still runs, since that runner removes it itself. A subtree that is a
systemd unit (a runner started as its own transient unit) is not removed: its
unit's stop removes it.

_Manager decision 2026-11-26, not yet seen by the operator._ Removing the
empty session cgroup inside a runner's own systemd unit is not touching the
unit's cgroup: rehydration removes the session cgroup the runner created
there (and the runner's empty leaf), and leaves the unit's own directory for
the unit's stop. This is what the implementation does.

## 4. Reconciliation and exclusive recovery

The daemon runs the supervisor before accepting new work at startup, then
periodically and on relevant events. For every open obligation it performs this
sequence:

1. **Read desired state and durable evidence.** Terminal, awaiting-input, and
   suspended sessions do not receive an automatic continuation prompt.
2. **Inventory the execution substrate.** Check the process tree, sandbox,
   executor, provider, native session, or remote job by durable identity.
3. **Salvage before replace.** During the bounded salvage window, permit a
   surviving current-epoch execution to reconnect. Validate process start time,
   boot identity, executable, containment, session identity, and epoch before
   adoption.
4. **Classify evidence.** Choose a typed recovery cause; do not infer OOM or
   planned maintenance from a generic disconnect.
5. **Claim recovery.** Acquire the session supervision lease and atomically
   advance the execution epoch. Only the current claim and epoch may launch,
   attach, publish results, snapshot, or inject recovery input.
6. **Fence and stop the old execution.** Reject its AH-mediated outputs, stop
   its whole local process tree or remote/VM execution through the substrate,
   and confirm it gone. An unreachable execution is not assumed dead.
7. **Ensure host prerequisites.** Reconcile the branch's approved, idempotent
   host-target `ensure-privileged-session-prerequisites` entries before asking a
   branch provider to attach or restore resources.
8. **Restore a safe state.** Resume from the last fenced branch snapshot and
   durable session history. Writes from a stale execution after the fence are
   discarded rather than merged.
9. **Ensure execution-environment prerequisites.** After the VM/devcontainer
   and branch are available, prove its approved in-environment entries ready.
10. **Select a proven strategy.** Probe the exact agent/integration version and
    execute the recorded compatible recovery capability. A mismatch moves the
    obligation to `recovery_blocked`; it never falls back to a blind fresh start.
11. **Attach or launch idempotently.** Reconcile an ambiguous prior request by
    stable request/session identity before issuing another request.
12. **Verify and adopt.** Confirm the recovered actor represents the expected
    session identity and current epoch, persist the new execution identity, and
    only then report the session as live.

**When the supervisor runs.** _Operator decision 2026-12-09 (milestone M5a,
Q6); this text approved by the operator on 2026-12-09._ Besides its pass at
startup, the daemon runs a supervisor pass whenever it stores an `ended`
runner report (§3.3), and a periodic pass every `supervision.reconcile-interval`
([Configuration.md § `[supervision]` Section](Configuration.md#supervision-section);
default 30 s, from 5 s to 10 min). The triggers of §10 that start an
immediate eligible reconciliation are additional to these.

**No snapshot restore after a confirmed local loss.** _Operator decision
2026-12-09 (milestone M5a, Q4); this text approved by the operator on
2026-12-09._ Step 8's restore of the last fenced branch snapshot is not
required when step 6 confirmed the old execution gone through the
session-cgroup tier (§3.4 rule 3) and the session's workspace is a local
working copy on the host where that confirmation was made. Recovery then
resumes on the workspace as it is, with the durable session history.
Rationale: after that confirmation no process of the old execution exists to
write to the workspace, so there is no stale write after the fence to
discard. Any other confirmation tier, and any workspace that is not such a
local working copy (on another host or inside a VM, for example), still
restores as step 8 states. Satisfaction is
observed in a recovery after a session-cgroup confirmation, whose relaunch
runs on the unchanged workspace with no snapshot selected or restored.

A surviving current-epoch runner may be adopted without launching a process or
rerunning a prerequisite command. Its readiness is reconciled independently;
any later replacement remains gated on a current ready proof.

_Operator decision 2026-12-06._ These three are authoritative requirements
for a runner that survives the loss of its daemon:

1. **Finding a surviving runner.** The obligation's `runner_manifest_id`
   records the path of its runner's manifest. The path is keyed by the
   session and stable across daemon restarts: it never names a daemon's
   process. A restarted daemon finds a surviving runner through the ledger
   and reads its manifest at that path, and the fence keeps cross-checking
   the ledger's identity against the manifest. The manifest stays the
   runner's own write-ahead evidence (its baseline, its identity and the
   result it collected) and is not removed when the runner exits;
   rehydration removes it. Rationale: the ledger is what a supervisor that
   lost its memory reads first, so it must lead to the evidence, and the
   evidence must outlive the daemon and the runner until it is consumed.
   Satisfaction is observed in a restarted daemon that reads the surviving
   runner's manifest at the path its obligation records, and in a manifest
   that remains after its runner exits until rehydration consumes it.
2. **Reconnect address.** The daemon gives every supervised runner it
   launches the address of its stable task-manager socket, whose path does not
   depend on the daemon's process id, and the runner reconnects to that
   address. Rationale: a restarted daemon listens at the same path, so a
   surviving runner reaches it, and the runner's reports reach the socket the
   daemon stores them from (§3.3). Satisfaction is observed in a runner that
   survives the daemon's `SIGKILL` and whose next heartbeat the restarted
   daemon stores.
3. **Adoption record.** Adopting a surviving execution (step 3) appends the
   `execution_adopted` event (§10.1) and records the adopting daemon's boot
   identity as the obligation's `daemon_boot_id`, in one transaction.
   Rationale: a supervisor that lost its memory reads from the ledger which
   daemon owns the execution, and the event and that ownership never disagree.
   Satisfaction is observed in the ledger after an adoption: the event and the
   new `daemon_boot_id` are both present, or neither is.

**Validating a reconnecting runner (implementation, Linux).** _Amendment (M4
deliverable 4, 2026-12-06), approved by the operator on 2026-12-06._ A runner
writes its manifest before its agent starts
([Daemon-Hot-Upgrades.md § Session Runner Manifest](Daemon-Hot-Upgrades.md#session-runner-manifest)),
at the path its obligation records (requirement 1): its PID, start time and
host boot, the session, and the execution epoch and execution id the
daemon's launch hands it (`--execution-epoch`, `--execution-id`), with the
daemon's stable task-manager socket as the address its control link
reconnects to (requirement 2). When a runner's recorder control link
registers with a daemon that did not launch it (the obligation's
`daemon_boot_id` names another daemon boot, or none is published for a
session the daemon found at its start), the daemon validates the runner
before treating it as the obligation's execution
(`ah_session_supervision::runner_adoption`): the manifest at the recorded
path is a regular, owner-only file of this user; it names the obligation's
session, its current epoch and its published execution id; its PID and
start time are the published `process_id` and `process_birth_identity`, the
process holding that PID has that start time, and it is the process the
kernel attests on the connection; the manifest's and the obligation's boot
are this boot; the process runs the executable the manifest names; and the
recorded agent execution, when there is one, is not outside its session
cgroup or unreadable (§3.4). Adoption keeps the epoch and the execution
identity as they are and makes no recovery instruction (§5, "Same
current-epoch execution reconnects during salvage"); it writes the adoption
record of requirement 3. A refused runner is logged
(`execution_not_adopted`), its reports are not stored (§3.3), and its
connection is still served: fencing it is the reconciliation's decision
(milestone M5). A runner of a hand-over's later generation is not the
identity the obligation published, so a daemon that restarted after a
hand-over refuses it until the hand-over publishes its successor's identity.

**Pausing and resuming a daemon-launched session.** _Operator decisions
2026-12-08 (the first, which refused a session without a session cgroup, was
changed the same day: pause must work on every operating system, also where
cgroups cannot be used); this text approved by the operator on 2026-12-08,
the per-thread reading marked below by the manager._ This is an authoritative
requirement for every supervised session the daemon launched or adopted, on
every platform:

- **Outcome.** A pause stops every process of the session's containment, the
  agent and the builds and helpers it started, and a resume lets all of them
  continue. The session's containment controller (§9) performs both, behind
  the same `ProcessContainer` pause contract on every platform, with the first
  mechanism below that it can use for this session:
  - **Linux, session cgroup.** The controller freezes the session cgroup of
    §3.4 through the cgroup v2 `cgroup.freeze` interface, and thaws it on
    resume. This is the preferred mechanism.
  - **Linux, process tree.** Where the session cgroup cannot be used (no
    cgroup v2, no delegated cgroup, a cgroup this user cannot write, or a
    runner started without the containment of §3.4), the controller stops
    the exact process tree with signals: `SIGSTOP` to the execution's
    recorded process group and to every descendant of the recorded root,
    found through pidfd or `/proc` and each checked against its birth
    identity, repeated until a pass finds no member left running so that a
    process forked during the pass is stopped too. A resume sends `SIGCONT`
    to the same members. A member that has left both the process group and
    the root's descendants cannot be found, the same limit as the
    process-group tier of §3.4 rule 2.
  - **macOS.** The macOS controller stops the same process tree the same way,
    through its process-group and birth-identity containment (milestone M4m).
  - **Windows.** The controller suspends every process of the session's Job
    Object and resumes them on resume (milestone M4w).
- **Answered only once verified.** A pause is answered as paused only after
  the controller has observed every process of the containment stopped: the
  kernel reports the cgroup frozen (`frozen 1` in its `cgroup.events`), every
  thread of every member found reads as stopped (state `T` in
  `/proc/<pid>/task/<tid>/stat` on Linux; _amendment (M4 review, 2026-12-08),
  approved by the manager on the operator's decision of 2026-12-08, checked
  against the diff: every thread, not only the main thread_,
  where a thread stopped by its tracer (`t`) or exited (`Z`) cannot run
  either; a process's own `/proc/<pid>/stat` shows only its main thread,
  which can read `T` while another thread has not stopped; the equivalent
  state on macOS), or every thread of every process
  of the Job Object is suspended. A resume is answered as running only after
  the controller has observed the same processes running again. The answer,
  and the paused state the daemon records, name the mechanism used
  (`cgroup-freeze`, `signal-stop` or `job-suspend`), and a resume, also one
  after a daemon restart, undoes the mechanism the pause used.
- **Refused only when nothing works.** Where no mechanism can stop the
  containment, for example every signal is refused, or the processes are not
  all observed stopped within the bound, the controller undoes what it did
  (thaws the cgroup, sends `SIGCONT` to the members it stopped, resumes the
  threads it suspended) and the pause is refused with an error that says why;
  the session's recorded state is not changed. The daemon never answers that
  a session is paused while any of its processes keeps running.
- **Only the session's containment.** A pause touches nothing outside the
  session's containment: not the runner's own unit or process, not the
  daemon, not a process outside the recorded tree (a PID reused by another
  process fails its birth-identity check and is not signalled), and not a
  shared service prepared outside the session's containment (§9.1).
- **Rationale.** A session's work is every process in its containment, so
  signalling only the agent lets its builds and helpers run on, and a pause
  that reports success while the work goes on misleads the operator. A pause
  that works only where a cgroup can be written would leave sessions on
  macOS, Windows and restricted Linux hosts without one.
- **Observation.** Satisfaction is observed in a paused session whose whole
  process tree, a child the agent started included, makes no progress while
  it is paused and continues after the resume, once through the session
  cgroup and once on Linux with the session cgroup made unusable (the
  process-tree mechanism), each answer naming its mechanism; and in a pause
  that no mechanism can perform, which is refused while the session keeps
  running and its recorded state is unchanged.

No replacement may run while a previous execution can still mutate shared
state or produce authoritative output. This is the same epoch fencing plus
STONITH rule defined by [Task & Branch Resource Management](Task-Resource-Management.md#8-actor-liveness-fencing-and-split-brain-safe-restart).

### SS-18: A relaunched execution is verified as the expected session before it is live

_Operator decision 2026-12-09 (milestone M5a, Q3); this text approved by the
operator on 2026-12-09._ Step 12's "the recovered actor represents the
expected session identity and current epoch" is established, for a native
CLI execution that resumed a recorded native session id (SS-17), by all of
the following:

- the runner's verified process identity (§3.1 rule 5) is reported at the new
  execution epoch the recovery claim advanced to;
- the argv rendered for the relaunch, from the entry recovery selected (SS-8),
  names the recorded native session id in the entry's resume operation; and
- where the capability entry declares a hook that reports the agent's own
  session id, that report, received from the relaunched execution, names the
  recorded id. Whether an entry declares such a hook is recorded per entry in
  the capability registry (section 6). Where it declares none, the first two
  suffice.

Until all that apply hold, the execution identity is not persisted as the
obligation's and the session is not reported live; a check that fails is a
failed recovery attempt (SS-19). Rationale: a process at the right epoch
running the right argv may still have started a fresh native session (for
example when the native store of the id was missing), and only the agent's
own report can show that; an entry without such a report gives no stronger
evidence than its argv. Satisfaction is observed in a relaunch whose hook
report names another id, which is refused and never reported live, and in
one whose checks all hold, which is.

## 5. Recovery classification and continuation input

The supervisor selects one action from durable and substrate evidence.

| Evidence                                                                                       | Required action                                                                                        | Recovery input                                            |
| ---------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ | --------------------------------------------------------- |
| Completion proof or authorized terminal action                                                 | Commit terminal state; confirm execution stopped when required; release only session-scoped resources. | None                                                      |
| Awaiting input or suspended                                                                    | Keep the session dormant and addressable.                                                              | None until authorized input arrives                       |
| Same current-epoch execution reconnects during salvage                                         | Validate and adopt it.                                                                                 | None                                                      |
| Planned daemon upgrade with a surviving execution                                              | Adopt through the handoff/reconnect protocol.                                                          | None                                                      |
| Provider proves the same remote job or thread is active                                        | Reconnect or poll that identity.                                                                       | None                                                      |
| Host boot identity changed and a local execution could not survive                             | Fence the old record, restore, and resume.                                                             | System-restart instruction only if the strategy needs one |
| Kernel, cgroup, Job Object, or provider evidence proves OOM                                    | Fence, apply resource/backoff policy, restore, and resume.                                             | OOM-specific instruction only if needed                   |
| Crash signal, panic evidence, or explicit abnormal process result                              | Fence, restore, and resume.                                                                            | Crash-specific instruction only if needed                 |
| Process vanished without stronger evidence                                                     | After salvage, treat as unexpected termination and recover.                                            | Generic unexpected-termination instruction only if needed |
| Planned maintenance checkpoint stopped the execution                                           | Resume from the checkpoint after maintenance.                                                          | Maintenance instruction only if needed                    |
| Liveness or request outcome is ambiguous                                                       | Preserve state, reconcile, fence, and confirm exclusivity before replacement.                          | None while ambiguous                                      |
| An admitted in-place continuation operation fenced the source generation (§7.8)                | Recover nothing for the fenced generation; the operation launches its target or rolls back durably.    | None; the target consumes the operation's launch spec     |
| A completion proof names a generation a transition superseded, or a fork child's parent (§7.8) | Refuse the proof and record it; it closes nothing.                                                     | None                                                      |

Every "restore and resume" row above (crash, OOM, vanished process, host
reboot, maintenance) resumes with the binaries
[Live-Upgrades.md § Which Binaries a Restart Uses](Live-Upgrades.md#which-binaries-a-restart-uses)
selects: the recorded agent executable under `new-sessions`, the current one
under `eager`. A planned daemon upgrade with a surviving execution changes no
binary in the runner.

**The OOM row's resource policy is the backoff.** _Operator decision
2026-12-09 (milestone M5a, Q9); this text approved by the operator on
2026-12-09._ "Apply resource/backoff policy" in the OOM row means the
recovery backoff of SS-19 and nothing else: the relaunch keeps the launch
capsule as recorded, its resource settings included. Giving a relaunch other
resources (a memory limit, for example) changes the capsule, and needs a
requirement of its own before any recovery does it.

OOM-specific wording is forbidden without authoritative OOM evidence. A host
boot change is durable evidence of restart, not of OOM. Planned-maintenance
classification requires a committed maintenance intent or checkpoint event.

A raw termination is classified conservatively, and only evidence attributed
to the execution counts:

- **OOM.** A kernel OOM-kill record names the execution's process; a cgroup
  v2 `memory.events` read before and after the execution shows an
  `oom_group_kill` increase, or an `oom_kill` increase while the execution
  itself ended by `SIGKILL` (an `oom_kill` alone may be a tool the agent ran);
  the service manager reports the `oom-kill` result for the execution's unit;
  the execution's Job Object reports a memory-limit notification; or the
  provider states its job ran out of memory. The source is recorded with the
  cause.
- **Crash.** A crash signal (`SIGSEGV`, `SIGBUS`, `SIGABRT`, `SIGILL`,
  `SIGFPE`, `SIGTRAP` or `SIGSYS`, delivered or reported as exit status
  `128 + N`), panic evidence, or a non-zero exit status that names no signal.
- **Unexpected termination.** Everything else except a zero exit: `SIGKILL`
  or exit status 137 without OOM evidence, another signal sent from outside
  (`SIGTERM`, `SIGHUP`, `SIGINT`, `SIGQUIT`), and a process that vanished
  without a status.
- **Zero exit without proof.** An exit with status 0 and no completion proof
  is neither completion (SS-2, §8) nor OOM or crash evidence. It is a wait
  for the manager, kept dormant like a session awaiting input (SS-15).
- **Ambiguous liveness.** The end of a recorder's stream, a lost recorder and
  a daemon restart observe nothing of the process itself.

A deliberate stop is decided by its stop record (SS-6), before any of these.

**Transition and fork evidence.** Two evidence classes record the races of
§7.8, so the supervisor and the terminal write judge them from the same typed
record as every other row:

- **Continuation source fenced** (`ContinuationSourceFenced`). An admitted
  in-place continuation operation (§7.5) fenced the session's source
  generation. Its execution ending, vanishing or being lost is not a
  recovery incident: the operation owns the session until it commits its
  target or rolls back durably (a cancellation after fencing, §7.8), and
  the record names the operation and the fenced generation. It proves no
  `RecoveryCause` and selects no instruction.
- **Stale continuation proof** (`StaleContinuationProof`). A completion
  proof, or a terminal end observed of an execution, names a generation that
  an admitted transition superseded, or names the parent's identities for a
  fork child (§7.6). It is refused and recorded with the generation or child
  it was presented for; it never closes the transitioned generation or the
  child, and it proves no `RecoveryCause`.

A terminal proof committed before an operation's admission is not one of
these classes: it is an ordinary completion proof, and the operation's
admission is what it rejects (§7.8).

**Persistence.** Every `RecoveryEvidence` the supervisor acts on is stored as
its own durable, append-only record of the session (its class, epoch or
generation, the identities it names and its source), before the action it
selects is taken, whether or not that action has an instruction; a
`RecoveryInstruction` refers to the record instead of carrying the only copy.
A supervisor that lost its memory then reads the evidence behind a dormant,
blocked, refused or fenced outcome as well as behind a resume.

_Amendment (M3 closure, 2026-12-03), approved by the operator on 2026-12-05:
the two classes above, their rows in the table, and the persistence rule._

**Implementation.** The evidence classes and the classification are
`RecoveryEvidence` and `classify_termination` in
`crates/ah-domain-types/src/session_supervision/recovery_evidence.rs`; the
cgroup reader is `crates/ah-session-supervision/src/oom_evidence.rs`. Collection
is milestone M4's on Linux, M4w's for the Job Object and M4m's on macOS. On
Linux, `crates/ah-session-supervision/src/session_oom.rs` takes the baseline of
the session cgroup that the containment controller
(`crates/ah-proc-contain/src/linux/session.rs`) creates, before the execution
starts, reads it again when the execution ends or is lost, and, only when a
counter moved, reads the kernel's `oom-kill:` record for that cgroup from
`/dev/kmsg` or the system journal, where this user may read either. A session
cgroup is not a systemd unit, so no service result applies to it. No path
reads a Job Object notification yet.

The runner of a recorded session creates the session cgroup
(`crates/ah-tui/src/record/session_containment.rs`). It runs in a systemd unit
with `Delegate=yes`: its own transient unit
([Live-Upgrades.md § Who starts the runner](Live-Upgrades.md#who-starts-the-runner)),
or the daemon's unit when the daemon forks it; the daemon's per-user unit
(the CLI's registration, the NixOS and Home Manager modules) declares
`Delegate=yes`, and the daemon moves itself into the unit's `daemon` leaf at
startup. Delegation is read from the unit's manager, never assumed from
ownership of the cgroup files. The runner makes its own subtree in the unit
(the unit itself when the unit is the runner's), moves into its `runner`
leaf, and creates the session cgroup beside the leaf with the memory
controller. Before the agent starts, it confirms the session cgroup empty,
takes the OOM baseline and writes both to its manifest. The agent's PTY child
joins the session cgroup before it executes anything
(`crates/ah-proc-contain/src/session_join.rs`) and starts nothing when the
join fails. The runner then records the agent's PID and start time. When the
agent ends, the runner collects the evidence against the baseline, classifies
it, records the result in its manifest, kills what the session left in its
cgroup and removes the cgroup once it is confirmed empty. It signals nothing
for an agent it never saw in the session cgroup, whose recorded PID may by
then name another process. Where no delegated
unit exists (another platform, no systemd, a unit without `Delegate=yes`),
the agent runs as before and the manifest says why. A runner that is lost
leaves the baseline and the identity in its manifest, from which a
supervisor collects the evidence. _Amendment (M4 P2, 2026-11-24), approved by the operator on 2026-11-25._

From that record alone a supervisor that lost its memory tells the execution
(§4 step 3, the containment part) and fences it (§4 step 6)
(`crates/ah-session-supervision/src/recorded_execution.rs`, through the
controller's `SessionContainer::reattach_cgroup` and `adopt_recorded_root`):

- An execution recorded in another boot is gone, and nothing is signalled:
  no process or cgroup survives a reboot, and whatever now holds its PID or
  its cgroup path belongs to this boot.
- The root is the process with the recorded PID and start time. A process
  that holds the PID with another start time is not the root and is never
  signalled; the root then counts as gone.
- A root present under its identity outside the recorded session cgroup (it
  never joined, or it moved out), and an execution whose `/proc` entry or
  cgroup cannot be read, are not fenced and not confirmed gone: the boundary
  the confirmation reads would not cover the tree, so replacement stays
  blocked (§12.1).
- The recorded cgroup path is read from a file, so before anything is read
  or signalled through it, it must be under the cgroup v2 mount, normalized,
  end in a plain name that is not a systemd unit or slice, and not be the
  supervisor's own cgroup or an ancestor of it; when the supervisor's own
  cgroup cannot be read, the path is refused. Before a fence signals through
  it, the path must also be its own canonical form (nothing on it is a link),
  and a cgroup whose existence cannot be read is not taken as removed.
- The fence kills the session cgroup's members and the root by identity and
  confirms the tree gone as for any execution; it leaves the cgroup in place.
  Its confirmation names the tier that proved absence (§3.4 rule 3): for a
  recorded execution that is always the session cgroup, since a runner records
  an execution only when it has one.
- Removing the empty cgroups of an execution classified as ended is
  rehydration's (§3.4 rule 4): `ExecutionContainmentRecord::remove_ended_cgroups`
  removes the session cgroup, then the runner's leaf and its
  `ah-runner-<session>-<pid>` subtree, each only when it holds no process and
  only while the runner's leaf is empty, and returns a record of each removal
  or why it was not made. _Amendment (M4 P3, 2026-11-25)._

Deciding to fence is not part of this: the recovery claim and epoch advance
come first (§4 step 5). _Amendment (M4 P2b, 2026-11-24)._

Recovery messages are system-authored instructions, not anonymous user input.
They carry a stable instruction identity, cause, recovery generation, and
participant attribution. Prompt-based agents receive at most one AH recovery
instruction per generation. If delivery acknowledgement is lost, AH first
queries or reconstructs request history; it does not blindly send the message
again.

The default semantic templates are:

- **System restart:** explain that the system restarted, ask the agent to
  inspect its durable context and continue incomplete work, and forbid repeating
  work whose completion is already recorded.
- **Confirmed OOM:** identify the confirmed OOM termination, ask the agent to
  continue from durable context, and encourage a lower-memory approach where
  appropriate.
- **Agent crash:** identify the prior execution crash and ask the agent to
  inspect durable state and continue.
- **Unexpected termination:** state only that the previous execution ended
  unexpectedly; do not invent a cause.
- **Planned maintenance:** identify the maintenance interruption and ask the
  agent to continue from the recorded checkpoint.

Exact phrasing may be agent-specific, but these facts and trust attribution are
stable product semantics.

Before every restart, planned or not, AH captures what the session was
running (background shells and their commands, monitors and watches,
scheduled wakeups and crons, open menus, queued prompts, and what the agent's
integration reports). When that capture is not empty, the generation's one
recovery instruction is always sent (even where the table above needs none)
and carries a short summary of it, so the agent can re-arm what it needs. The capture record,
its sources, redaction, the summary's format and size cap, and the
safe-checkpoint definition are specified once, for upgrades and recoveries
alike, in
[Live-Upgrades.md § Session Activity, Checkpoints and Restart Capture](Live-Upgrades.md#session-activity-checkpoints-and-restart-capture)
(LU-AREQ8, LU-AREQ9).

**Known gap: no restart capture yet.** _Operator decision 2026-12-09
(milestone M5a, Q8); this text approved by the operator on 2026-12-09._ No
producer of the capture exists until Live-Upgrades' capture (LU-AREQ8) is
implemented. Until then recovery passes no restart capture to the recovery
decision (`decide_recovery`), so no capture forces an instruction or adds a
summary to one. The requirement above is unchanged: it is unmet until the
capture exists, and every recovery then passes it.

### SS-10: A recovery instruction is a typed, versioned, system-attributed record

A recovery instruction is recorded as facts, and its text is rendered from
them. Rationale: the paragraphs above fix the facts and the attribution of an
instruction while letting its phrasing vary by agent, so only a record of the
facts can keep them stable. Satisfaction is observed in the record's
validation and in the selection the supervisor makes.

- **Identity.** The instruction's identity is the AH session id and the
  recovery generation, and nothing else. A second instruction for the same
  generation therefore has the same identity.
- **Template.** It names one of the five templates above by a stable
  template id and a template version. A change of wording is a new version.
  A stored instruction of a version the build cannot render is refused.
- **Cause.** It carries the classified evidence of this section that proved
  its cause, and its template is the template of that cause. Evidence that
  proves no cause carries no instruction. So OOM wording needs confirmed OOM
  evidence, and maintenance wording needs a committed maintenance intent or
  checkpoint event.
- **Attribution.** It is attributed to the Agent Harbor system (the session
  supervisor). It is never attributed to a person, a manager or anonymous
  input.
- **Capture.** It carries the summary of the restart capture when the capture
  is not empty, and none when it is empty.

The instruction is selected only for a row whose action restores and resumes
the session, or continues a remote session under SS-9. Adopting or
reconnecting a surviving execution is not a restart, and selects none. For
such a row, "only if needed" means that the capability's `WakeBehavior` is
`ResumeWithPrompt` (§6). `NativeAutoContinue` and `AttachOnly` need none, and
`ResumeAwaitingInput` waits for authorized input. A non-empty restart capture
selects the instruction whatever the wake behavior. An attach-only capability
cannot restore and resume a lost execution.

- **Delivery while awaiting input.** When a non-empty restart capture
  selects the instruction for a capability whose `WakeBehavior` is
  `ResumeAwaitingInput`, the instruction is delivered just before the next
  authorized input, and never at once: it never starts a turn by itself.
  Rationale: operator decision, 2026-12-05. An agent resumed into a wait for
  input is idle, and an upgrade at an idle prompt delivers its summary the
  same way
  ([Live-Upgrades.md § Session Activity, Checkpoints and Restart Capture](Live-Upgrades.md#session-activity-checkpoints-and-restart-capture)),
  so the agent reads the summary with the input that starts its next turn.
  Satisfaction is observed in the recovery decision, which names the next
  authorized input as the instruction's delivery point, and in the
  instruction's delivery record (SS-12), which is consumed no earlier than
  that input, with no turn between the resume and it.
- **No prompt transport.** When the instruction is required (the
  `WakeBehavior` is `ResumeWithPrompt`, or the restart capture is not empty)
  but the capability declares no prompt transport, the session is resumed
  without the instruction, and the drop is recorded as evidence of the
  session: the instruction that would have been selected (its template, its
  cause and the capture summary) and the reason, no prompt transport.
  Rationale: operator decision, 2026-12-05. Resuming keeps the obligation
  progressing instead of blocking it on a capability gap nobody can close at
  recovery time, and the recorded drop keeps the missing instruction
  visible. Satisfaction is observed in the recovery decision, which resumes
  and selects no instruction to send, and in the durable record of the drop,
  written before the resume (§5, "Persistence").

### SS-11: A turn end is a wait for the operator, never a completion

A turn end is a wait for the operator. This includes an ACP prompt turn that
ends with a `stopReason`. AH never publishes `completed`, `finished` or any
other terminal status because a turn ended, and it starts no recovery for one.
Rationale: operator decision, 2026-11-21. What counts as finished differs
between sessions and between agents, so the end of a turn cannot say that the
work is done. Satisfaction is observed in the status and the wait that a turn
end publishes, and in the obligation that stays open after it.

- The session waits for the operator and has an inbox item. This is the turn
  end of kind (b) in
  [Session-Activity-States.md § States](Session-Activity-States.md#states).
  The wait lasts and ends as
  [§ A stop or a lost execution does not end a session](Session-Activity-States.md#a-stop-or-a-lost-execution-does-not-end-a-session)
  and
  [§ How an execution ends](Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12)
  specify.
- The Manager Agent or the operator examines the session and decides how to
  proceed. They can answer it, continue it, or close it through an
  authorized terminal action (SS-2).
- The supervision obligation stays open. A turn end is evidence of a session
  awaiting input (the table above), and only a completion proof or an
  authorized terminal action closes the obligation (SS-2).

An execution that ends after a turn end with no stop requested, by a
non-zero exit or by a signal AH did not send, is published `interrupted` and
never `failed`, so the wait outlives it (operator decision 2026-11-21;
[Session-Activity-States.md § How an execution ends](Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12),
decision 2).

An exit with status 0 without a completion proof is the same kind of wait
(SS-15, operator decision 2026-11-23).

**Implementation.** The record is `RecoveryInstruction` in
`crates/ah-domain-types/src/session_supervision/recovery_instruction.rs`. The
pure classification and selection is `decide_recovery` in
`crates/ah-session-supervision/src/recovery_decision.rs`. The version 1 wording
is `render_recovery_instruction` in `recovery_instruction_text.rs`.
Persistence and at-most-once delivery are SS-12's, and no production path
calls `decide_recovery` yet (milestone M5). For SS-11, `decide_recovery` keeps
a session whose evidence is a turn end dormant, with no instruction
(`RecoveryEvidenceClass::waits_for_operator`). The REST server's ACP
bridge (`crates/ah-rest-server/src/acp_bridge.rs`) parks the session on the
turn end with the awaiting-input pair every recorder publishes for one, and
keeps the agent running. The end of the agent's execution is then published
by the bridge's own rules (`classify_acp_execution_end`), in which the turn
end plays no part.

### SS-15: An exit with status 0 without a completion proof is a wait for the manager

A supervised session whose execution exits with status 0 without a
completion proof waits for the main manager or the operator. AH does not
count it as completed and does not restart it automatically. Rationale:
operator decision, 2026-11-23. An exit is not completion proof (SS-2, §8),
and an agent that ended by itself may have finished, given up or failed
quietly, which only someone who examines the session can tell. So the
session is handed to whoever decides what it needs, as a turn end is (SS-11,
the same family of decision). Satisfaction is observed in the status and the
wait that the exit publishes, in the obligation that stays open after it, and
in the recovery decision, which starts nothing.

- **Published awaiting input, with an inbox item.** The session parks with
  the awaiting-input pair under the request
  `supervision:exited-0-without-completion-proof` and the kind `turn_ended`:
  the wait of kind (b) in
  [Session-Activity-States.md § States](Session-Activity-States.md#states),
  whose inbox item carries that request. The reason
  `exited 0 without a completion proof` is recorded as the session's error,
  which the session shows as its failure reason. Its status is
  `interrupted`, the dormant status that nobody decided, under which that
  wait stays open, as SS-11 publishes an unasked exit after a turn end. It is
  never `completed`: §2.1 has `completed` claim that nothing of the session is
  still allocated, which is false while the obligation stays open.
- **Open, not restarted, not completed.** The obligation stays open. It is
  evidence of a session awaiting input (the table above), so recovery keeps it
  dormant awaiting input: nothing is fenced, restored or resumed, and no
  recovery instruction is selected.
- **The manager or the operator decides.** The main manager or the operator
  then resumes the session with an instruction, or closes it as completed
  through an authorized terminal action (SS-2 items 2 and 3). Nothing turns
  such a close into a committed terminal action yet, as for SS-11 (Outstanding
  Tasks of milestone M3).
- **Unless the task declared completion criteria.** A session whose task
  declared completion criteria
  ([Task-Completion-Criteria.md](Task-Completion-Criteria.md)) has them
  evaluated at that exit before this wait is published. A met verdict is the
  authorized terminal action `complete`, decided in advance by the task's
  creator: AH commits it and publishes `completed` (TCC-AREQ6). A verdict of
  not met, or a validator that cannot run, publishes this wait under its own
  request and reason (TCC-AREQ7, TCC-AREQ8). _Amendment (2026-12-05,
  implemented): the first production caller of `commit_terminal`._
- **Supervised sessions only.** It applies to a session with a managed
  obligation (§1). An unsupervised session's exit 0 stays `completed`
  ([Session-Activity-States.md § How an execution ends](Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12),
  decision 2). A requested stop is decided by its stop record first (SS-6):
  an execution stopped on request that exits 0 is `stopped`.

**Implementation.** The evidence is
`RecoveryEvidenceClass::ZeroExitWithoutProof`, which proves no recovery cause
and `waits_for_operator`; `decide_recovery` keeps it dormant awaiting input.
The request and the reason are `ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST` and
`ZERO_EXIT_WITHOUT_PROOF_REASON` in
`crates/ah-domain-types/src/session_supervision/recovery_evidence.rs`, and
`SessionEvent::zero_exit_without_proof_wait` builds the wait's events (the
reason as the error, then the awaiting-input pair), which precede the
`interrupted` status. Every path that settles an execution's end publishes the
wait and `interrupted` for a supervised session: the REST server's ACP bridge
(`classify_acp_execution_end`, `waits_for_manager`); the recorder's terminal
status (`settle_terminal_status`, `crates/ah-tui/src/record/terminal_status.rs`),
when its launch handed it an execution epoch (§3.3), which only a supervised
launch does; and the REST executor's settlement of the launcher's exit
(`cleanup_completed_tasks`), which reads the obligation
(`SessionObligationStore::supervises`). The REST executor's publication of a
recorder's status and a launch's own settlement (`LaunchSettlement`) publish
the status that recorder sent, so the session row and the event stream agree.
A runner given no epoch cannot tell that its session is supervised: on macOS
and Windows a managed launch withholds the epoch until milestones M4m and M4w,
and there a supervised session's exit 0 is still published `completed`
(Outstanding Tasks of milestone M3). _Amendment (M3 P5, 2026-12-02): the
paragraph named the recorder and the executor's publication of its status
without saying how they know the session is supervised._

### SS-12: A recovery instruction is persisted before delivery and consumed at most once per generation

A recovery generation is the obligation's recovery attempt number. A won
claim advances it together with the execution epoch (§4 step 5), so a
generation has one claim, at most one recovery attempt and at most one
instruction (SS-10). Rationale: the paragraphs above allow at most one AH
recovery instruction per generation and forbid sending one again blindly
after a lost acknowledgement, and AH cannot prove a global exactly-once
boundary across a crash. Satisfaction is observed in the states of the
recovery attempt ledger and in the sends the store grants.

- **Persist first.** The instruction is committed with its recovery attempt,
  under the generation's current claim, before the replacement launches and
  before anything is sent. It must be this session's and this generation's,
  state the claimed cause, and be attributed to the session supervisor. A
  retry with the same effect key returns the stored record, and a second
  instruction for the generation is refused.
- **Launch once.** Beginning the replacement launch is a one-shot
  compare-and-swap, committed before the spawn. A retry finds the launch
  begun and reconciles or adopts the replacement; it does not spawn again.
  No launch begins while an earlier attempt's replacement may exist without
  a recorded fence (§4 step 6, SS-14).
- **Consume once.** Sending requires consuming the instruction: a
  compare-and-swap from persisted to consumed that only the current claim can
  win, after the launch began (an argv transport consumes it just before the
  spawn) and while the replacement is not fenced. Only the winner sends.
  No later call, after a crash or a lost reply, is granted.
- **Reconcile, never resend.** The outcome of a consumed instruction is
  recorded from evidence. A transport acceptance, or a record of the
  instruction in a request history (AH's own session history, the agent's
  native transcript, a provider query), makes it delivered. When nothing can
  tell, it is recorded ambiguous, with the evidence. A delivered instruction
  never becomes ambiguous again, and no evidence re-arms an instruction for a
  second consumption in its generation. Proving that a request was not
  delivered needs a request history the capability declares authoritative
  (§6). While no registry entry declares one, a lost acknowledgement resolves
  only to delivered or stays ambiguous.
- **Before the next generation.** A later generation's instruction is
  persisted only when every earlier consumed instruction of the session is
  proven delivered. One that is consumed and not reconciled holds it back
  until it is reconciled, because AH reconstructs a request's outcome before
  it sends again. One reconciled as ambiguous blocks the next generation
  altogether (operator decision, 2026-11-23): the table above sends no
  recovery input while a request outcome is ambiguous, and a generation that
  launched without its instruction would continue as if the earlier one had
  not been sent. The generation goes to `recovery_blocked` (SS-3) with the
  reason `ambiguous_instruction_delivery`, shown to the user. It records no
  attempt, launches nothing and sends nothing, the block is not retried
  automatically, and the obligation stays open until someone resolves the
  ambiguity. The ledger keeps the ambiguity visible. An authorized session
  control resolves it (§14 invariant 9): it records the resolution, delivered
  or accepted as not delivered, and clears the block under the claim's
  revision fence, after which the next generation proceeds as above.
- **Cancelled before sending.** A winning terminal commit, or a fence of the
  attempt's replacement, cancels an instruction that was not consumed
  (SS-14).

When an instruction is delivered relative to the resumed agent's turn is not
decided here (Outstanding Tasks of milestone M3: a capture-forced instruction
under `ResumeAwaitingInput`); the store only grants the one send.

**Implementation.** `SessionObligationStore` in
`crates/ah-local-db/src/session_obligations.rs`: `record_recovery_attempt`,
`begin_recovery_launch`, `consume_recovery_instruction`,
`record_instruction_delivery` and `fence_recovery_replacement`, on the
`session_recovery_attempts` ledger (migration
`20261122000100_session_recovery_instruction_delivery`). The states are
`RecoveryAttemptState` and `InstructionDeliveryState` in
`crates/ah-domain-types/src/session_supervision/recovery_attempt.rs`. The
block of the next generation is `ambiguous_instruction_generation` and the
refusal of `record_recovery_attempt` in the store, `BlockReason::
AmbiguousInstructionDelivery` in `decide_recovery`, and the blocker kind
`BlockedRecoveryKind::AmbiguousInstructionDelivery`, which the supervisor
records with `update_recovery_status`.

## 6. Versioned recovery capability contract

Resume support is a property of the exact agent integration and version, not a
timeless Boolean on an agent enum. A versioned `RecoveryCapability` defines:

- durable identity kind and discovery method;
- whether a hook of the agent reports its own session id, which recovery
  verification checks (SS-18);
- native-state export/import or provider-query method;
- resume, attach, and request-status operations;
- `WakeBehavior`: `AttachOnly`, `NativeAutoContinue`,
  `ResumeAwaitingInput`, or `ResumeWithPrompt`;
- argument construction and required model, working-directory, sandbox,
  approval, credential, and environment preservation;
- completion and active-execution proof;
- idempotency/request-history support and known ambiguous boundaries;
- the agent's Live-upgrade declaration for that version range (resume,
  quit, idle prompt, turn-end and sub-agent reports, background store,
  watcher classes, re-arm, quirks), whose fields are defined in
  [Live-Upgrades.md § Per-agent declarations](Live-Upgrades.md#per-agent-declarations)
  and kept in each agent's spec under `specs/3rd-Party-Agents/`;
- supported platforms and minimum/maximum tested versions; and
- a probe that must succeed before AH promises supervision.

AH stores the selected capability revision in the obligation. Recovery uses
that revision unless a compatible migration is explicitly proven. If no
capability matches, AH either refuses the supervised launch or presents an
explicit best-effort mode whose weaker behavior is visible before consent.

### SS-7: Select the capability from a probe of the actual binary

Before AH promises supervision of a launch, and again before a recovery
relaunches anything, it probes the binary or backend that launch will run and
selects the registry entry from that probe. Rationale: a capability is a
property of an exact integration and version (this section), so only the
binary actually run can prove one. Satisfaction is observed in the
obligation and by the registry's typed refusals.

- The probe resolves the executable exactly as the launch does, from the
  environment the launch hands the agent, and returns the exact version
  output and the `sha256:<hex>` digest of the resolved file. An ACP adapter
  is probed by the ACP `initialize` handshake; it must negotiate every
  capability the entry requires, and its version output is the `agentInfo`
  it declares.
- Selection refuses, with a typed refusal and without falling back to any
  other entry, when the probe failed, the digest is not `sha256:<64 hex>`,
  no version can be read, the version is outside the tested range (SemVer
  precedence: a pre-release of the minimum is outside), the entry declares
  no tested range, or the entry declares no probe. An entry that declares no
  probe or no tested range is refused before anything is run.
- A selected launch records the entry's revision id as
  `capability_revision`, `=<version>` as `agent_version_constraint`, and in
  the capsule's policy settings `capabilitySelection = selected` and
  `agentExecutableDigest = <digest>`. The capsule's `executable_identity`
  remains the Agent Harbor runtime that starts the agent.
  _Amendment (2026-12-09, approved by the operator on 2026-12-18)._ A
  native-CLI launch also records `agentExecutablePath = <canonical path>` of
  the executable its resolution found, but only when the digest of the file at
  that path is the probed `agentExecutableDigest`; otherwise it records no
  path. The two settings are the "recorded agent executable" of
  [Live-Upgrades.md § Which Binaries a Restart Uses](Live-Upgrades.md#which-binaries-a-restart-uses).
  A relaunch that runs the recorded executable points the agent's own
  resolution at that path and is held to the digest by its own probe; a
  capsule recorded without a path is still read, and its relaunch can only
  compare the digest of what it resolves.
- Supervision is promised only by an entry that is `Supported` and names its
  evidence test. A generated capability report or matrix cell renders every
  other entry (`Unproven`, `Blocked`, or `Supported` without a test) as not
  supported, so it can never count as passing.

### SS-8: Recovery re-resolves the recorded revision

Recovery re-resolves the obligation's recorded `capability_revision` against
the current registry before it relaunches. Rationale: any change to an entry
changes its revision id, and a session recorded under one recipe must not be
resumed by another unless someone stated that the two recover alike.
Satisfaction is observed by recovery's refusal of an unlisted change.

- Recovery proceeds only when the recorded revision is the current entry's
  revision id, or an explicit compatible-migration table lists exactly the
  pair (recorded, current) with a justification. Pairs are not chained.
- The fresh recovery probe must then select the current entry, by the same
  rules as SS-7.
- A record that lacks the software, the integration kind or the revision,
  or names an integration kind that is no backend, is refused.
- A record whose capsule records `capabilitySelection = refused:<refusal>`
  is refused, whatever a later probe selects: that launch was never
  promised supervision.

> **Decision Needed:** When SS-7 refuses the capability selection of a
> first launch, what happens to the launch?
>
> - Option A: The launch is refused (fail closed). Today this refuses every
>   launch of an agent whose installed version is outside its tested range,
>   and every ACP-client launch, because no ACP entry declares a tested
>   range.
> - Option B: The launch proceeds with no supervision promised, records the
>   refusal, and recovery refuses to relaunch it (current behavior).
> - Option C: The launch proceeds only after an explicit best-effort
>   consent that shows the weaker behavior first (this section's
>   best-effort mode); no consent input exists yet.
>
> Current behavior is Option B: the launch records
> `capabilitySelection = refused:<refusal>`, the classified entry's
> revision id as `capability_revision` and the requested version as
> `agent_version_constraint`. The paragraph above SS-7 names only Options A
> and C; Option B keeps what the REST first launch did before SS-7, which
> launched every entry without an admission check.

**Implementation.** The registry, its selection and refusals are
`crates/ah-recovery-capability` (`Registry::select_software`,
`Registry::probe_plan`, `Registry::select_for_recovery`); the migration table
is `COMPATIBLE_MIGRATIONS` in its `migration.rs`. The probe is
`crates/ah-agents/src/recovery_probe.rs`. What a launch records and how
recovery re-resolves an obligation are `admission_capability` and
`recovery_capability` in
`crates/ah-session-supervision/src/capability_selection.rs`. The REST first
launch (`crates/ah-rest-server/src/executor/managed_launch.rs`) probes and
records; no recovery relaunch exists yet (milestone M5), so
`recovery_capability` has no production caller.

### SS-9: Remote and attach-only strategies query before they act

Recovery of a remote or attach-only strategy acts only on the exact
identity the launch recorded, after it has read that identity's
authoritative state. These strategies are an Amp server thread, an ACP
adapter session, a GUI conversation and a cloud job. Rationale: their state
is held by a provider, not by the supervised process tree, so a relaunch
decided from local evidence could start a second job beside one that is
still running. Satisfaction is observed by the decision's typed refusals.

- **Amp, ACP, GUI and cloud recovery** first queries the authoritative
  remote state for the recorded exact identity. It is refused before any
  query when the identity is of another kind than the entry's or is empty.
  - It attaches to that identity when the state is active.
  - It continues the same thread or session, when the state is idle and
    awaiting input, only where the entry is `Supported` for that: the entry
    promises supervision (SS-7), is not attach-only and declares its resume
    operation.
  - It refuses with a typed refusal when the state is terminal, not found,
    ambiguous, unsupported or unknown, or when the query fails. A state is
    ambiguous when more than one candidate matches, or when the provider
    reports another id than the recorded one.
  - It never creates a new remote thread or job in place of the recorded
    one. No recovery outcome and no provider operation it uses creates one.
- **Cursor and Copilot** CLI recovery is native-id resume only: the CLI's
  own `--resume <id>` continuation of the recorded id. Neither has a synced
  or cloud recovery.
- **The default is fail closed** until proof exists:
  - Amp stays `Unproven`. Its never-duplicate rule is proven by injected
    provider responses, because its real provider is a credentialed remote
    service that a test cannot reach.
  - GUI and cloud strategies are attach-only. None is `Supported` without a
    proven attach, and none has one, so every GUI and cloud entry stays
    `Unproven` and fails closed.
  - A Cursor or Copilot entry is `Supported` only for a version on which a
    real binary resumed a session it created by its recorded id through the
    registry's recipe.
  - An `Unproven` entry may name the correct action (attach to an active
    job), but recovery promises it no supervision.

The operator decided these outcomes provisionally on 2026-11-15, and may
change them.

**Implementation.** The decision is `recover_remote` and
`decide_remote_recovery` in
`crates/ah-recovery-capability/src/remote.rs`. The provider query is the
`RemoteStateQuery` trait, which has no production implementation yet. The
refusals are the `remote_*` variants of the registry's `Refusal`.

### Baseline agent families

The registry must classify every `AgentSoftware` launchable by AH, including
aliases, GUI integrations, ACP wrappers, and cloud variants. The following
catalog is the baseline established by current vendor interfaces; every entry
still requires a real version probe and integration proof before being marked
supported.

| Family                          | Durable identity and recovery shape                                                                           | Required supervisor behavior                                                                               |
| ------------------------------- | ------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| Claude Code                     | Local session identifier; native resume accepts an optional prompt.                                           | Native local resume; choose auto-continuation or one prompt from capability evidence.                      |
| Codex                           | Local thread identifier; headless CLI or app-server thread resume.                                            | Preserve model, sandbox, approval, working directory, and thread identity.                                 |
| Goose                           | Local session identifier and native headless resume.                                                          | Preserve its database/schema and provider configuration.                                                   |
| OpenCode                        | Local session identifier and native run/resume.                                                               | Probe CLI and storage schema before admission and recovery.                                                |
| Gemini CLI                      | Project-scoped session identifier and native resume.                                                          | Preserve project registry and checkpoint history.                                                          |
| Qwen Code                       | Project-scoped session identifier and native resume.                                                          | Preserve chat history and project mapping.                                                                 |
| Grok Build                      | Session identifier and native resume.                                                                         | Resume by immutable identifier, never an ambiguous title.                                                  |
| AntiGravity CLI                 | Backend conversation identifier plus local state.                                                             | Treat as hybrid local/remote; prove reconstructed-history continuation with a real binary.                 |
| GitHub Copilot CLI              | Local session identifier and native continuation.                                                             | Resume the recorded id natively only (SS-9); prove prompt delivery through the actual supported interface. |
| Cursor Agent CLI                | Chat identifier and native resume.                                                                            | Resume the recorded chat id natively only (SS-9); prove interrupted continuation.                          |
| Amp                             | Server-authoritative thread identifier.                                                                       | Query the thread first; attach to active work or continue the same thread without blind duplication.       |
| ACP adapter                     | Negotiated protocol session identity and resume/load capability, or the wrapped agent's proven native recipe. | Negotiate capability; never infer support from a display name.                                             |
| Cursor and AntiGravity GUI      | Provider conversation identity, sometimes importable into a CLI.                                              | Attach only to the recorded conversation (SS-9); an import or clone into a CLI is a fork, labelled as one. |
| Cloud Codex, Copilot and Cursor | Remote job/session identifier and provider state.                                                             | Attach only (SS-9): reconnect while active; never retry or create a job in place of the recorded one.      |

Unknown software, unrecognized aliases, and capability-probe failures fail
closed for supervised launch. Canonicalization must ensure `Opencode` versus
`OpenCode`, `CursorCli` versus Cursor Agent CLI, and AntiGravity spelling
variants do not select different safety policies accidentally.

## 7. Session transitions, migrations, and forks

An authorized developer or the running agent may request a change to the agent
software/model backing an existing session, or fork any point in a session
into a new session backed by a selected agent software/model. Either operation
may target the session's current executor, a specific different executor, or
policy-based placement on another compatible executor.

The initiator changes authorization, attribution, and whether policy may park
the request for approval; it does not change any AHR, fencing, assignment,
continuity, or cleanup obligation. Once admitted, every request uses the same
durable `SessionContinuationOperation` coordinator. No caller may implement an
ad hoc stop followed by an unrelated launch. The REST contract is specified in
[REST Service API](REST-Service/API.md#session-continuation-transitions-and-forks).

### 7.1 Existing surfaces and the common coordinator

This feature extends these existing code and product seams rather than
replacing them:

| Existing surface                                                                                        | Existing responsibility                                                 | Supervision integration                                                                                                                                                                           |
| ------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `RunningAgent::set_model` and `POST /api/v1/sessions/{id}/model`                                        | Change model within a live agent when its backend supports `set_model`. | Persist and authorize the request, dispatch it, wait for acknowledgement, then update the current execution profile. Offer a restart-backed profile transition only when requested and supported. |
| `SessionForker`, `AgentSessionWriter`, `ah session-file convert`, and AHR export                        | Convert recorded history into a target-native resumable session.        | Reuse the production writer registry as the `AhrImportCapability` implementation; add coverage/fidelity metadata rather than a second converter.                                                  |
| `POST .../branch`, `POST .../session-branch`, `ah session branch`, and `ah session branch-from-session` | Create same-agent child sessions from durable snapshots or moments.     | Extend their request contracts with optional target profile and executor selection and execute them through the durable coordinator. Do not add a competing `/forks` resource.                    |
| `ah agent command switch-os` and `SwitchOsOrchestrator`                                                 | Agent-initiated, same-profile leadership movement to another executor.  | Preserve the CLI contract and refactor its flush, materialization, provisioning, and handoff steps behind the common coordinator.                                                                 |

The agent-invoked `ah agent command` namespace is the trusted in-session front
end for agent-originated control requests. `switch-os` remains its
same-profile executor-migration specialization. Agent-originated
software/model transitions and forks add thin commands in that namespace that
submit the same request types used by the REST handlers; they do not perform
conversion, allocation, or process exit in the CLI.

The current codebase contains parts of these paths at different completion
levels. In particular, the REST model handler records an envelope but does not
yet dispatch to a live registry, and current branch requests inherit the
parent's agent and executor. The milestones for this specification close those
gaps without representing them as already implemented.

### 7.2 Initiator, authorization, and attribution

Every operation stores an authenticated `Initiator` with kind `developer`,
`agent`, `manager`, or `policy`, its stable principal/session identity, granted
scope, request channel, and causation event. The operation and resulting AHR
provenance record this attribution without copying secrets or bearer tokens.

A developer request is authorized through the normal session-control and
placement grants. An agent request is authenticated by a session-scoped,
epoch-bound capability supplied to the current execution; possession of
`AH_SESSION_ID` alone is not authority. The capability can request only for its
own current session and cannot expand sandbox, credentials, privilege, spend,
network, tools, executor trust domain, or data access. Policy may admit an
in-bounds request automatically or park it as `approval_required`; the owner
can approve, modify, or reject it. After admission, developer- and
agent-originated operations have identical obligation transitions.

The initiating agent records and flushes the request event before a
current-head cut. It may exit only after the server durably accepts the
operation and explicitly releases the source execution, as already required by
the `switch-os` confirmation boundary. Repeating a command after a lost reply
uses its stable operation/idempotency key and returns the original operation.

### SS-13: Authorization decides admission, never the obligation trace

The authorization of a continuation request has one of three outcomes:
admitted, `approval_required` or rejected. The decision records its id, the
initiator, the grant or capability reference that authorized it, and the
policy digest. An admitted request enters `preflight`, a parked one
`approval_required`, and a rejected one is not admitted. Rationale: the
paragraphs above let the initiator change authorization, attribution and
parking, and nothing else. Satisfaction is observed in the decision and in
the stored obligation and operation trace after admission.

- **Developer, manager and policy requests** are authorized by the session
  control and placement grant that the caller's authorization layer checked,
  and the decision records the grant's id. An agent request that presents
  such a grant, or another principal that presents an agent capability, is
  rejected.
- **Agent requests.** The capability names a session and an execution epoch.
  The initiator's session and the capability's session must be the source
  session, and the capability's epoch its current epoch. The target's
  sandbox, approval, tool, network, filesystem, secret and resource policy
  digests and its provider account reference must equal those the capability
  grants, and the resolved target executor's trust domain must equal the
  capability's. A digest cannot tell a narrowing from a widening, so a
  request is in bounds only when they are equal: any change is treated as an
  expansion and the request is rejected.
- **Parking.** The approval policy lists pairs of an initiator kind and an
  operation kind. An in-bounds request whose pair is listed is parked as
  `approval_required`.
- **At the store.** The obligation store refuses, independently of the
  decision, an agent-originated admission for another session, or one whose
  target changes a policy digest or the provider account of the source
  session's launch capsule. No store transition after admission reads the
  initiator kind.

**Implementation.** `authorize_continuation` in
`crates/ah-domain-types/src/session_supervision/authorization.rs`; the store
check is `validate_agent_request_authority` in
`crates/ah-local-db/src/session_obligations.rs`.

### 7.3 Target execution profile and capability

A `TargetExecutionProfile` contains:

- canonical agent software, exact version or admissible version constraint,
  integration/backend, and selected `RecoveryCapability` revision;
- exact model and provider/account references, with no silent model fallback;
- sandbox, approval, tool, network, filesystem, secret, and resource policy;
- target executor selector: `current`, `specific`, `schedule`, or `new` (a
  devcontainer started for this request;
  [Devcontainer-Forking.md](Devcontainer-Forking.md)), resolved to a durable
  executor id before the mutation commits, or, for `new`, to a committed
  container-creation intent whose executor id is bound when the container
  enrolls; and
- an AHR import mode and context policy.

Every agent/version advertised as a continuation target has a tested
`AhrImportCapability`. Its implementation reuses the production
`AgentSessionWriter`/session-file conversion registry and converts the
canonical AHR prefix into one of these target forms:

| Import mode          | Meaning                                                                                     |
| -------------------- | ------------------------------------------------------------------------------------------- |
| `native`             | AH constructs or imports a target-native session containing the covered AHR history.        |
| `structured_context` | The target protocol accepts structured prior turns/tool results directly.                   |
| `replay`             | AH renders an explicitly best-effort AHR-derived context for a fresh target-native session. |

The capability publishes exact covered AHR sequence, unsupported event types,
tool-name/capability mappings, target context limits, compaction behavior, and
whether the result is lossless. `native` is not assumed lossless merely because
it produces a native file. The default context policy requires full supported
history with no lossy compaction. An authorized developer must explicitly
approve any `structured_context` or `replay` result that omits, summarizes, or
changes the semantics of recorded context. Unsupported targets fail preflight
before the source execution is quiesced or a fork obligation is allocated.

**Implementation.** The import-mode enum is `AhrImportMode` in
`crates/ah-domain-types/src/session_supervision.rs`. The capability is
`AhrImportCapability`, returned per agent by `ahr_import_capability` in
`crates/ah-agents/src/ahr_import.rs`. It converts nothing itself: the
conversion is the production `AgentSessionWriter` the session forker
registers (`session_writer_registry.rs`), fed by the AHR reader of
`ah session export`. Its data comes from the agent's native-CLI entry in the
§6 recovery capability registry (`crates/ah-recovery-capability`), whose
`ahr_import` declaration carries the mode, the target's context limit and its
compaction behaviour, so the entry's revision digest covers them. An agent is
an advertised target (`advertised_continuation_targets`) only when that entry
declares an import and a production writer is registered for it; a writer
alone does not make one (`agy` has a writer and no import). A `native` result
is installed by the agent's session store: `ClaudeSessionStore`,
`CodexSessionStore`, and `GrokSessionStore`
(`crates/ah-agents/src/grok_session/session_store.rs`, which also reads the
index schema from the installed grok, `GrokIndexSchema::from_binary`). The
capability reports:

- the mode, and whether the result is installed in the agent's own store;
- the registry revision it was read from (`<key>#r<n>+sha256:<hex>`) and the
  entry's tested version range;
- the tool-name mapping of the production writer: `identity` for Claude Code,
  Codex and Grok Build; `target_tools` for Gemini CLI and Qwen Code
  (`map_tool_name_to_gemini`), goose (`map_tool_name_to_goose`) and opencode
  (`map_tool_name_to_opencode`), which rename known tools to the target's
  own (`Bash` becomes `run_shell_command`, `developer__shell`, `bash`);
- the target's context limit: undeclared for every agent, because the window
  belongs to the model a profile selects and no source states it;
- the target's own compaction, with its source: Claude Code, Codex, Gemini CLI
  and Grok Build compact automatically; goose, opencode and Qwen Code are
  undeclared. No writer compacts;
- what the production writer loses of the history the target model receives
  (`WriterLoss`, declared beside each writer): every writer drops observed
  file modifications, sub-agent markers and captured LLM requests, and all
  but Codex drop observed terminal commands (Codex writes them as `Bash`
  calls). Claude Code, Codex, Gemini CLI, Qwen Code, goose and opencode drop
  thinking (Codex keeps it only as a display event); Grok Build keeps it.
  Gemini CLI and Qwen Code also merge a turn's assistant text into one model
  message ahead of its tool calls, so text that followed a tool result is
  seen before it. A writer that drops a dangling tool call loses it
  (`dangling_tool_call`; see "Dangling tool calls" below);
- how the production writer handles a dangling tool call
  (`DanglingCallHandling`).

| Agent                                  | Mode                 | Result                                                                                                                |
| -------------------------------------- | -------------------- | --------------------------------------------------------------------------------------------------------------------- |
| Claude Code                            | `native`             | installed at `$CLAUDE_CONFIG_DIR/projects/<slug>/<id>.jsonl`; `claude --resume <id>`                                  |
| Codex                                  | `native`             | installed at `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<ts>-<thread>.jsonl`; `codex resume <thread>`                   |
| Grok Build                             | `native`             | installed at `$GROK_HOME/sessions/<encoded cwd>/<id>/`, with its row in the shared search index; `grok --resume <id>` |
| goose, opencode, Gemini CLI, Qwen Code | `structured_context` | the agent's own session file, its prior turns and tool results, written to a file; nothing is installed               |
| AntiGravity, and the read-only formats | none                 | refused before anything is written                                                                                    |

What the two modes mean here:

- `native`: Agent Harbor constructs the target-native session in the agent's
  own store, under a fresh native id, and the agent resumes it by id.
- `structured_context`: the history is handed over as the agent's structured
  prior turns and tool results, in its own session format, and is not placed
  in its store. goose and opencode keep one database for every session; Agent
  Harbor writes into it only through the launcher that runs the agent
  (`ah <agent> --resume-session-file`).

Grok Build's import is installed in its store. The operator decided this
provisionally on 2026-11-15, and may change it. Grok keeps each session in a
directory of its own, beside a search index that every session shares. The
import constructs that directory under a fresh UUIDv7 and Grok resumes it by
id, which is what `native` means here; `structured_context` would leave the
store untouched, which this import does not. What the directory holds is what
grok 0.2.82 was measured to need: `grok --resume <id>` resumes a directory
with `chat_history.jsonl` and `summary.json`, and does not find one without
`summary.json`. The search index is Grok's own database:

- the import never creates it. Grok creates it, with a row for every session
  directory, when it next starts;
- an existing index is written only when its schema is the one the installed
  grok creates (read from that binary: `grok sessions search` in a scratch
  home), and only by inserting the new session's row. Another session's row
  is never changed or removed, and an index that already names the id is
  refused before anything is written.

`ah session resume-ahr --agent grok` prints the command that resumes the
installed session and launches nothing, because `ah agent record` follows
only Claude Code's and Codex's transcripts; `ah session resume --agent`
stays limited to those two.

AntiGravity is refused because `agy` resumes only from its own
`conversations/<id>.db`. `replay` is offered by no agent.

**Dangling tool calls.** A recorded tool call whose result the recording
does not hold is a dangling call: the session stopped, or its turn was
interrupted, while the tool ran. The AHR reader keeps it with a reserved "no
result" marker, never as an empty successful result
([Fleet Session Archive](Fleet-Session-Archive.md) §5, "Read"). Presenting a
call that never finished as one that succeeded would change the semantics of
the recorded context, which the default context policy forbids without an
approval. Every production writer honours the marker as the target agent's
`dangling_tool_calls` declaration in its registry entry says, and never
writes a successful result for the call:

- an agent that drops a dangling call itself (`DropDanglingCall`): the writer
  drops it, and reports the loss;
- an agent that answers it with an aborted result
  (`SynthesizeAbortedResult`), or whose session a dangling call corrupts
  (`SessionCorrupts`): the writer closes the call with the result the agent
  itself records for an interrupted call, in its own format;
- an agent with no declared behavior (`NotApplicable`): the writer closes the
  call in the agent's own interrupted form when a source (the agent's
  specification, its source code, or the installed release's bundle)
  establishes that form; otherwise it drops the call and reports the loss.
  The operator confirmed this rule on 2026-11-17.

| Agent       | Declared                  | Writer  | What the writer writes, and its source                                                                                                                                                                    |
| ----------- | ------------------------- | ------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code | `DropDanglingCall`        | dropped | nothing (Claude Code 2.1.77, observed with the real binary)                                                                                                                                               |
| goose       | `DropDanglingCall`        | dropped | nothing (goose removes every unanswered `toolRequest` before a request: `fix_tool_calling`)                                                                                                               |
| AntiGravity | `DropDanglingCall`        | dropped | nothing (the registry's declaration names no version or method)                                                                                                                                           |
| Codex       | `SynthesizeAbortedResult` | closed  | a `function_call_output` of `aborted`, the output Codex's history normalization gives such a call (`ensure_call_outputs_present`)                                                                         |
| opencode    | `SessionCorrupts`         | closed  | the tool part in state `error` with `Tool execution aborted` and `metadata.interrupted`, as opencode 1.14.31 closes a call its turn ended before (`SessionProcessor.cleanup`)                             |
| Gemini CLI  | `NotApplicable`           | closed  | the tool call with status `cancelled` and the `functionResponse` error `[Operation Cancelled] Operation cancelled.`, as Gemini CLI 0.40.1 records a cancelled call (`ToolExecutor.createCancelledResult`) |
| Qwen Code   | `NotApplicable`           | closed  | a `tool_result` record whose `functionResponse` error is Qwen Code's orphaned-call repair text, as Qwen Code 0.23.4 answers an unanswered call on resume (`repairOrphanedToolUseTurns`)                   |
| Grok Build  | `NotApplicable`           | dropped | nothing: no source establishes Grok Build's interrupted form                                                                                                                                              |

A closed call is preserved; a dropped one is a loss of the writer, so a
`structured_context` import that drops one is lossy under the default
context policy. The operator decided this handling, including the
`NotApplicable` rule and the table above, provisionally on 2026-11-15, and
may change it.

Each import reports its coverage (`AhrReadCoverage`, in
`crates/ah-cli/src/session_file_cmd.rs`) and the digest of what it wrote:

- the covered AHR sequence (the highest `event_idx` read);
- the `SessionEvent` types that map to no timeline event, with their counts;
- the raw native records an imported AHR carries;
- the tool results paired with their call by `tool_execution_id`, and those
  whose call is not in the recording;
- the dangling tool calls, and how the target's writer handled them
  (`dropped` or `closed_as_interrupted`);
- the events of the history the target's writer loses, by loss, and the
  tool names it renames;
- whether the import is lossless: only when nothing was left out, by the
  read or by the writer;
- the artifact digest, `sha256:<hex>` of the session file as written.

The preflight of a continuation import is
`preflight_continuation_import` (`crates/ah-cli/src/session_resume_archived.rs`).
It refuses an agent that is no target before the AHR is read, then reads the
AHR and applies the default context policy. It writes nothing, so a refusal
leaves no trace. The policy asks for an approval only where the paragraph
above does, for `structured_context` and `replay` results:

- a `native` import (Claude Code, Codex, Grok Build) is admitted. What it loses is
  reported in its coverage, not refused, so the archived resume of those
  sessions works with the preflight in front of it;
- a `replay` result, and a lossy `structured_context` result, are refused,
  because no request can carry an approval yet;
- a lossless `structured_context` import is refused while the target's
  context limit is undeclared, because the target may then compact the
  history it is given. No limit is declared yet, so no `structured_context`
  import is admitted today.

The consumer is `ah session resume <id> --agent claude-code|codex` and its
local form `ah session resume-ahr`
([Fleet Session Archive](Fleet-Session-Archive.md) §5). They run on the
executor that is to resume the session: the machine running the command, or
an enrolled executor that the server asks over the enrollment control channel
(`PullRpcRequest::ResumeAgent`), where the same code runs. Either way the
launch names the installed transcript to `ah agent record`, which follows it
from its length at launch, so the resumed turns are recorded as conversation
events and the imported history is not recorded again. A resumed session is a
new session linked by `continues_from`, so the resume is a fork (§7.6) of the
archived session: it is admitted and run by the `SessionContinuationOperation`
coordinator, with the preflight above and the child's own obligation. An
archived source has no live execution, so nothing is fenced. A native session imported into
the server is an ordinary recorded session with an AHR, so it resumes through
this capability like any recorded one.

✓ `ah session new --seed-from`
([Persistent Agents → Seeding a session](Persistent-Agents.md#seeding-a-session);
approved 2026-11-29 by the operator, relayed by fm-mgr, FM2 Spec Changes record
11; built in FM2 slice S3, 2026-11-29, `crates/ah-cli/src/session_seed.rs`) is a
second consumer: it imports the parent's AHR up to its
latest completed turn into the agent `--agent` names, same agent or not, through
this capability. Unlike the resume above, it runs the preflight first, so a
`native` target (Claude Code, Codex, Grok Build) is admitted from any agent. A
seed into Gemini CLI, Qwen Code, goose or opencode from a session of the same
agent is exempt from the refusal of a lossless `structured_context` import while
the target's context limit is undeclared; a seed into them from another agent is
still refused, and so is a lossy `structured_context` result (this text's reading
of the ruling's "context-limit refusal", confirmed 2026-11-29 by the operator,
relayed by fm-mgr). The
seeded session is linked by `forkedFrom`, not
`continues_from`, and, like the resume, is not yet a step of the durable
operation (§7.6).

### 7.4 AHR continuation checkpoint

The handoff source is an immutable, content-addressed
`AhrContinuationCheckpoint`, not an ambient third-party session file. It binds:

- source AH session id and AHR recording identity;
- inclusive acknowledged AHR event-sequence high-water mark;
- matching session moment and fenced filesystem snapshot/content id;
- source execution profile, native identity, executor, epoch, and launch
  capsule revision;
- context coverage/import manifest and integrity digest; and
- the authorized operation/idempotency identity and initiator that requested
  it.

For a current-head operation, AH first quiesces acceptance of new agent effects,
drains the recorder/uploader until the durable AHR sink acknowledges the cut,
captures the filesystem at the same fence, and commits the checkpoint before
stopping or replacing the source. It checkpoints an append-only prefix and
finalizes only the source's recording segment, never the logical session's
recording: a target that continues the same session appends to its next segment,
and a target that is a new session starts its own segment 1
([Auto-Daemonization.md § AHR streaming upstream](Auto-Daemonization.md#ahr-streaming-upstream) item 3). A historical
fork reuses or creates the equivalent checkpoint at the selected moment.

The target is reconstructed from the checkpoint's canonical AHR content. A
source-native file may corroborate or accelerate conversion, but it is not the
authority and cannot introduce events absent from the checkpoint. The target
session/execution appends provenance identifying the checkpoint and importer.

### 7.5 In-place agent/model transition

`profile_transition` preserves the AH session id, task membership, branch
identity, durable inbox, AHR timeline, and open session obligation. Changing
agent software or restarting into a materially different model/provider creates
a new execution-profile generation and usually a new target-native session
identity.

A model-only request first uses the existing `RunningAgent::set_model` path when
the current integration advertises and acknowledges an in-process switch. That
operation does not replace the execution or create executor cleanup work; it
durably updates the current profile after the agent acknowledges the change.
When live switching is unsupported, rejected, or the requested policy requires
new credentials, context, or tool capabilities, AH may offer the
restart-backed profile transition below. It never silently turns one kind into
the other.

The restart-backed operation proceeds as follows:

1. authorize the actor and preflight the target agent/model, context fidelity,
   credentials, prerequisites, placement, and resource policy;
2. persist the operation and target assignment/resource intents;
3. establish the AHR continuation checkpoint at the current durable head;
4. advance the session epoch, fence and stop the source execution, and retain
   its executor assignment/runtime/resource cleanup obligations until absence
   is confirmed;
5. prepare the resolved target executor and its approved prerequisites,
   materialize the fenced workspace and AHR-derived target context, and launch
   under the new epoch;
6. verify the target AH session/checkpoint/profile identity, then atomically
   adopt it as authoritative and append `SessionExecutionProfileChanged`; and
7. reconcile and retire superseded source-executor and runtime references only
   after their cleanup predicates are proven.

The source remains authoritative during preflight. After the checkpoint fence,
it can never become authoritative again without an explicit rollback operation
that creates yet another epoch from the same checkpoint. If target preparation
fails after that fence, the original session obligation remains open as
`recovery_blocked(profile_transition_<reason>)`; the supervisor resumes the
durable transition rather than silently reverting to the old agent or
completing the session.

A move to a newer executable of the same agent software, model and provider
(an eager upgrade at a safe checkpoint, `ah upgrade <agent>`, or an `eager` crash
recovery) is a `version_transition`, a lighter form of this operation that
resumes the same native session (both upgrade policies authorize an automatic
rollback from the same checkpoint, Live-Upgrades.md OD-11); see
[Live-Upgrades.md § Version transitions are a light profile transition](Live-Upgrades.md#version-transitions-are-a-light-profile-transition).

An in-place transition always uses the current durable head. Rewriting an
existing session from an earlier moment would make its already-recorded future
ambiguous; the requester must use a fork for that operation.

### 7.6 Fork with any supported agent/model

`fork` creates a new AH session id, AHR recording/provenance root, branch or
writable workspace obligation, session continuity obligation, execution
profile generation, and executor assignment. The parent session, execution,
desired state, executor assignment, and obligations remain unchanged.

The fork may select the current head or an immutable historical moment,
filesystem snapshot, and AHR sequence. Its target profile is independent of
the parent's software, version, model, provider, and executor. Mutable
workspaces are never shared: same-executor forks may share immutable
content-addressed layers, but each fork receives a distinct writable branch and
cleanup obligation.

Before allocating target resources, AH commits the child session obligation,
parent/checkpoint provenance, target profile, target executor-assignment
intent, and branch/resource intents. A retry with the same idempotency key
returns the same child session and operation; it cannot create sibling forks.
The child becomes authoritative only for its own session epoch. No child
failure, cancellation, or cleanup changes the parent's obligation.

A fork whose target executor is a devcontainer started for it is specified in
[Devcontainer-Forking.md](Devcontainer-Forking.md). Its workspace is synced the way
`switch-os` syncs one
([Session-Leadership-Migration.md § Migration Flow](Session-Leadership-Migration.md#migration-flow),
steps 1 and 5).

### 7.7 Executor-assignment obligations

Assigning an open session generation to an executor creates a durable
`ExecutorSessionAssignment` obligation. It owns executor-local preparation,
runner/runtime pins, workspace/materialization resources, fencing, and eventual
release. The central session obligation remains authoritative over progress.

| Admitted action                            | Source executor effect                                                                                     | Target executor effect                                                                                     | Session-obligation effect                                                                     |
| ------------------------------------------ | ---------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| Change agent/model on current executor     | Existing assignment advances to a new profile/epoch; superseded runner/runtime resources enter cleanup.    | Same durable executor receives the new generation.                                                         | Existing obligation and AH session id remain open.                                            |
| Change agent/model on a different executor | Source assignment becomes `release_pending` after fencing and remains an obligation until confirmed clean. | New assignment intent is committed before target allocation and becomes authoritative only after adoption. | Existing obligation remains open and changes its authoritative assignment/profile generation. |
| Fork on current executor                   | Parent assignment is unchanged.                                                                            | A separate child assignment and writable-resource obligation are created on the same executor.             | New child obligation is created; parent remains unchanged.                                    |
| Fork on a different executor               | Parent assignment is unchanged.                                                                            | A separate child assignment and resource obligation are created on the selected executor.                  | New child obligation is created; parent remains unchanged.                                    |

Removing an executor route from the session is not proof that its assignment
resources are absent. Unreachable source assignments remain durable cleanup
obligations and block unsafe reuse/publication as required by §4 and
[Task & Branch Resource Management](Task-Resource-Management.md).

For a fork into a new devcontainer, the container is the child's assignment resource
([Devcontainer-Forking.md § Lifetime and cleanup](Devcontainer-Forking.md#lifetime-and-cleanup)).

### 7.8 Durable operation, races, and observability

`SessionContinuationOperation` has durable states `requested`,
`approval_required`, `preflight`, `checkpointing`, `source_fencing`,
`target_preparing`, `target_launching`, `verifying`, `committed`, `blocked`,
`cancelling`, and `cancelled`. The record stores the
initiator/authorization decision, source session/profile/executor/epoch, target
profile and resolved executor, child session id when applicable, AHR
checkpoint, current owner/lease, attempts, blockers, approval request, and
cleanup obligations.

`source_fencing` is not applicable to a fork. A fork advances directly from a
durable consistent-cut checkpoint to child-target preparation while the parent
epoch, execution, assignment, desired state, and obligation remain unchanged.
Its commit stores durable before/after parent-obligation, execution-epoch, and
assignment evidence; a boolean assertion of preservation is insufficient.

At most one mutating in-place continuation operation may own a session. An
acknowledged in-process model switch is serialized with those operations. A
historical fork may proceed concurrently because its cut is immutable; a
current-head fork serializes with profile-transition/checkpoint creation. All
developer REST and agent-command requests, database writes, executor RPCs,
checkpoints, launches, and message effects use the one root idempotency key and
operation id.

A transition/fork racing completion uses the committed session generation and
AHR cut: a terminal proof committed before operation admission rejects the
transition; an admitted current-head operation fences the source generation
before its target can publish; and a stale completion proof cannot close either
the transitioned session generation or a child fork. The fenced source and the stale proof are
recorded as the `ContinuationSourceFenced` and `StaleContinuationProof`
evidence classes (§5). Cancellation before
source fencing leaves an in-place source unchanged. Cancellation after fencing
is itself a durable rollback/terminal-control operation and may not discard the
open session or executor cleanup obligations.

AH emits operation and session events for request, approval, checkpoint,
source fence, target assignment, target launch/adoption, profile transition,
fork creation, blocker, cancellation, and cleanup. UI/API projections show the
initiator, logical session continuity, and current/superseded executor
assignments; they never present removal of an executor route as completed
cleanup.

## 8. Completion proof

Each recovery capability defines what counts as an explicit terminal result.
Acceptable sources include a protocol terminal event with a stable session id,
a provider terminal job state, a native final-result record whose identity and
generation match, or an authorized manager/user terminal decision. A normal
process exit may corroborate such evidence but is never sufficient on its own.

Before committing terminal state, AH checks that:

- the proof belongs to the same session and current execution epoch;
- no newer recovery claim or accepted input makes the proof stale;
- required result/history writes are durable;
- any execution that could still publish output is fenced or confirmed gone;
  and
- the proof type is allowed by the selected capability revision.

The durable terminal record retains, rather than merely transiently checking,
the AH session id, accepted execution epoch, complete proof payload, exact
selected capability revision, capability/proof acceptance decision identity,
durable acceptance event identity, result/history durability evidence, stale
claim/input decision, and prior-publisher fencing or absence decision. An
authorized cancellation, abandonment, or deletion retains the equivalent
session/epoch binding, authorization acceptance, durable event, staleness, and
publisher-fencing decisions.
The authorized terminal actions are `cancel`, `abandon`, `delete` and
`complete`. `complete` is the task creator's decision, exercised when the
task's completion criteria are met
([Task-Completion-Criteria.md](Task-Completion-Criteria.md) TCC-AREQ6,
2026-12-05), and it is the only one that publishes `completed`. Restored supervisors validate these bindings when
deserializing the record and reject stale, cross-session, mismatched,
non-durable, superseded, or unfenced terminal evidence.

Completion racing with recovery is resolved transactionally. A valid terminal
proof prevents a stale recovery claim from launching or sending a prompt; a
newer accepted recovery/input generation prevents an older proof from closing
the session.

The selected capability revision is the one the obligation recorded. A
revision the registry no longer holds accepts no completion proof. An
authorized terminal action closes the obligation whatever the revision, by
SS-2 items 2 and 3.

### SS-16: An ACP session ends only by an authorized terminal action

No ACP adapter capability accepts a completion proof. An ACP session ends
only by an authorized terminal action: the operator's, or the main manager's
after it examined a turn-ended session (SS-11). Rationale: operator decision,
2026-11-23. The protocol has no session-terminal event: a `stopReason` ends
one prompt turn, which is a wait for the operator (SS-11), so a protocol
terminal proof would name an event no ACP session produces, and accepting one
would give an ACP session a self-completion path. Satisfaction is observed in
the completion predicate of every ACP adapter entry, which accepts only
`authorized_terminal_decision`, and in `commit_terminal`, which refuses a
protocol terminal proof for an obligation that recorded an ACP revision,
whatever the acceptance claims (SS-14).

**Implementation.** `acp_entry` in
`crates/ah-recovery-capability/src/registry.rs` (revision 2 of each ACP
key). A revision 1 that an obligation recorded is no longer in the registry,
so it accepts no completion proof, and recovery refuses it as not migrated:
the two revisions differ in completion evidence, so they are not a compatible
migration (§6).

### SS-14: A terminal commit wins over attempts not yet launched and waits for launched ones

The terminal compare-and-swap is the durable race point between a terminal
fact and a recovery or a transition. Rationale: the paragraphs above and
§7.8 require that a valid terminal proof keeps a stale recovery from
launching or prompting, that an execution able to publish is fenced before
terminal state, and that a stale completion closes neither a transitioned
generation nor a fork child. Satisfaction is observed in the obligation,
attempt and operation rows after a race.

- **Judged again at the store.** In the transaction that holds the
  obligation's row lock, the store judges the terminal evidence against the
  capability revision the obligation recorded, and ignores the caller's
  `capability_accepts_proof`. A completion proof's kind must be one that
  revision accepts (an unknown revision accepts none), the acceptance must
  name that revision, and the proof must name an identity the obligation
  recorded: a protocol terminal event names the native, ACP, remote-thread or
  conversation id; a provider job state names the provider job or
  remote-thread id; a native final result names the native session or
  conversation id. An authorized terminal action closes under any revision
  (SS-2).
- **Cancel what has not launched.** When the swap wins, the session's
  recovery attempts that were not launched are cancelled with their
  unconsumed instructions, and so are its open in-place continuation
  operations that have not fenced their source generation (through
  `cancelling` to `cancelled`). Their committed assignment and resource
  intents remain as cleanup obligations. A fork is not cancelled, because it
  leaves the parent unchanged (§7.8). A replay of a cancelled operation's
  admission returns it.
- **Fence what may have launched.** A recovery replacement whose launch
  began may still publish. The terminal commit is refused until each such
  replacement carries a recorded fence (a durable stop intent), and the
  replacements of the current epoch carry exactly the fence that the terminal
  record names as its publisher-fencing decision. Recording a fence grants no
  authority. It cancels an attempt not yet launched and an unconsumed
  instruction, and a second fence with another id is refused. Stopping the
  fenced replacement physically is the runner's (milestone M4) and precedes
  the release of resources (§12.2).
  _Amendment (M4, 2026-12-07), approved by the operator on 2026-12-08:_ it also
  precedes the terminal commit that names the fence, as milestone M4's
  deliverable states. The commit is refused until each launched replacement
  of the current epoch carrying that fence is recorded stopped: the stop acts
  only on the recorded fence, finds the replacement's runner from its
  manifest, which must name the session and the attempt's epoch (a manifest
  of another epoch is not the replacement's, and nothing is signalled through
  it), retires the runner by its PID and start time (its unit's stop, or a
  pidfd), fences the agent's recorded execution through the containment
  controller, and records the confirmation with the boundary that proved
  absence (§3.4 rule 3) on the attempt. A tree that is not confirmed gone
  records nothing, and the commit stays refused (§4 step 6: an unreachable
  execution is not assumed dead). A replacement of an earlier epoch needs its
  fence only.
- **Stale completion.** A proof for another execution epoch loses the swap.
  While an open in-place operation has fenced its source generation, the
  terminal commit is refused: a completion of that generation is stale, and
  terminal control of a transitioning session goes through the operation's
  rollback (§7.8). A fork child records its own identities, so its source's
  proof names none of them and is refused.

A refusal changes nothing. The store's implementation is `commit_terminal`,
`fence_recovery_replacement` and `record_replacement_stop` in
`crates/ah-local-db/src/session_obligations.rs` (migration
`20261208130000_session_recovery_replacement_stop`); the physical stop is
`stop_fenced_replacement` in
`crates/ah-session-supervision/src/replacement_stop.rs`, through the kill
path it shares with an adopted runner's owner
(`crates/ah-session-supervision/src/runner_stop.rs`).

**Implementation.** The capability's decision is
`RecoveryCapability::evaluate_completion` and `judge_execution_end` in
`crates/ah-recovery-capability/src/completion.rs`. The REST server's ACP
bridge (`classify_acp_execution_end`) and the daemon's recorder
(`RecordingAggregator::supervised_execution_ends`) judge every end they
observe of a session that has a managed obligation, and
`SessionObligationStore::commit_terminal` judges the evidence again (SS-14);
no production path commits terminal state yet.

## 9. Daemon and service lifecycle

### 9.1 Shared services and session containment

The runner/shared-service ownership split in
[Daemon Hot Upgrades](Daemon-Hot-Upgrades.md#runner-internal-components) also
applies to process containment. A shared daemon or filesystem host is owned by
its service supervisor or shared-client lifetime, never by one transient
session. Before allocating a session execution, AH prepares its resolved shared
dependencies outside that session's containment. A prepared service reference
binds the actual state/configuration scope and runtime; it cannot redirect a
command for another scope to an unrelated daemon. Explicit remote targets keep
their existing precedence, and launch-time environment sanitization remains in
effect. A changed or unknown dependency scope requires new authorized
preparation; it does not authorize an escaped process launch.

ACP process ownership includes the distribution launcher and its descendants,
not only the direct child returned by process creation. Retiring a standalone
ACP execution must retain the exact descendant-containment capability after
launcher exit, stop inherited output writers, and join its readers so ordinary
runtime shutdown returns. Initialization failure, cancelled initialization and
session Drop retain the same cleanup obligation. A stdout task's reference to
session state must not prevent the external session owner from requesting
physical retirement. A pooled ACP process transfers that ownership to the pool's
shared-process lifetime; detaching one session must not retire its peers.
Cleanup failure preserves a retryable owner and cannot be reported as successful
completion. A synchronous Drop fallback requests termination through an immutable
exact Job capability without depending on a reader task, async runtime, inventory
query or mutable confirmation lock; it is not a joined-retirement receipt.
Explicit shutdown retains bounded confirmation and reader-join failures for
retry/reporting. ACP cancellation addresses the negotiated native session identity,
with the local identity used only before a native identity exists. Sending or
accepting cancellation does not replace physical descendant and reader retirement.
Suspended creation followed by Job assignment is not crash-atomic allocation;
the separate atomic-creation requirement remains applicable.

For the core AH recorder launch, preparation is a versioned internal mode of
the same resolved AH executable and complete parsed launch description. It
uses the existing recorder, launcher/CommonAgentFlags and AgentStartArgs
resolvers, including final home overrides, before any session execution
allocation. The owner may first reserve and publish its empty classification
record without allocating or resuming a process. This supports first launch
under an unrelated CI/terminal Job without treating missing inventory as
negative membership proof. A live owner retains deletion/rename protection for
the inventory and its path ancestors; component tests must demonstrate that
protection and conservative handling of loss/replacement. Reservation does not
erase an enclosing session classification or authorize an in-session cold spawn.
It does not perform admission, branch creation, credential copying or agent
startup a second time. Its non-secret receipt identifies the request, runtime,
OS execution identity/domain, canonical configuration/state scope, and each
ready service instance. Client discovery configuration is identified as such;
it is not an assertion that an already-running daemon loaded the client's
configuration. Reusing a warm shared daemon must not reconfigure that service.
Remote target references are non-secret bindings, not raw URLs that could
contain credentials in the user-information component, paths, or query parameters.
The preparation helper itself has an exact owned
process handle, joined output and cancellation cleanup; a successfully started
shared service keeps its independent service owner even when preparation or
the prospective session is cancelled.

The outer recorder state scope, an ACP client's post-sanitization tool scope,
and the vendor's native HOME scope can differ. The ACP client deliberately
retains its launcher HOME for AH configuration; ACP terminal subprocesses inherit
that client environment/HOME unless the request explicitly overrides it. Their
working directory is resolved separately from HOME. The vendor
subprocess alone receives the managed session HOME. Preparation must cover both
actual ACP scopes without changing that existing environment policy. Native-only
launches do not acquire an unused ACP-client dependency. All derived scopes use
the actual agent working directory, not recorder repository metadata. Their
layered configuration, semantic HTTP(S) target validity, and runtime bindings are
validated before any dependency allocation. Preparation uses strict file-layer
loading: missing optional layers are permitted, but an unreadable/malformed layer
or missing explicit configuration is rejected with a secret-safe layer/path
diagnostic. This does not redefine the legacy best-effort loading policy of
unrelated commands. Preparation must resolve these scopes explicitly rather than inheriting AH_HOME, daemon socket paths,
or a blanket AH_REMOTE_SERVER into the vendor. A changed configuration/home
is never silently attached to the outer daemon. The same-user classifier
inventory alone is not a proof across an OS-identity change; a prepared receipt
must bind the supported execution domain, and unsupported identity changes
require an explicit owner handoff or an uncertainty error.

A newly created scope after launch (for example, a nested test harness's fresh
AH_HOME) is not implicitly prepared. Distinguish a genuinely shared daemon from
a private daemon owned by an explicitly declared contained workload, just as
the filesystem host distinguishes private mounts from the shared host. A
private daemon stays inside its workload's containment and must be retired with
that workload; it may not be advertised or reused as an independently shared
service. AH_HOME, CI/test markers, or inherited environment alone do not grant
private lifetime. A typed private-scope lease binds canonical scope, live OS
owner identity, and the actual containment lifetime. Preparing the suite-default
service belongs to that owner before shorter per-test/command Jobs; per-fixture
private scopes may narrow ownership explicitly. Neither case authorizes a
generic escaped-spawn broker.

A shorter client may ask that live contained-workload owner to ensure a local
AH daemon for a newly declared private state scope. The versioned operation is
`EnsurePrivateLocalDaemon`, not a command-execution service: its request contains
only a request identity, the owner's fixed runtime digest, an explicitly typed
AH state/config root, and daemon PID/control/database/socket/log/ACP paths.
Its closed reuse policy mirrors the existing strict/exact and observer/any-ready
runtime choices; it cannot choose a new payload executable.
It accepts no executable selection,
argv, general environment, configuration command, or privilege request. Before
any directory, lock, discovery cleanup, or process mutation, the owner validates
the actual requesting IPC peer's live classifier membership and every path
against its declared canonical roots. Native IPC names need an exact
scope-derived namespace binding rather than filesystem canonicalization. The
client validates the connected server against the retained owner witness.
The fixed service construction runs inside the same contained workload, outside
the shorter client's Job. Requests precede acquisition of the daemon spawn lock;
normal daemon ensure/reuse still supplies readiness and version semantics.
Owner shutdown joins its request work and retires its private children. Tests
must cover two independently isolated fixture scopes, shorter-client cold
handoff, foreign/copy/outside-root denial before mutation, and final retirement.

Canonical test execution is itself a contained workload. Its owner must exist
before test processes can request private services. Daemons for run-owned
scopes are started through that owner, not beneath an individual test's Job or
inherited output handles. Native temporary-directory APIs and the suite's AH
state must resolve to explicit fresh run-owned roots, never the developer's
whole home, temporary directory, workspace, or volume. Nested suites establish
their own scope and preserve a live outer suite's state. Both workspace legs
use the same ownership contract. Normal exit, cancellation, and abrupt test or
owner death must retire private service descendants without disabling nextest's
per-test leak detection. A late PID-file scan or post-start Job assignment is
not an equivalent atomic ownership mechanism.

Where a loaded executable prevents Cargo from replacing its output, the suite
uses an independently owned runtime snapshot, not a stale executable fallback.
The selected test graph is built under the same effective environment and
argument boundaries used for execution before the snapshot is published. Its
source/build identity includes dirty and untracked participating sources, local
path and submodule inputs, selected features/profile, and required runtime
helpers. A foreign or earlier build record cannot establish freshness. Original
files, the explicit helper/sidecar inventory, and copied bytes are checked
before and after publication into an exclusive fresh destination; missing,
changed, or mismatched input fails closed. This is unprivileged test-runtime
integrity, not privileged execution-closure attestation.

Every runtime discovery surface used by those tests must resolve consistently
to the verified snapshot, including bare-command lookup, runtime environment
aliases, and compile-time embedded Cargo binary paths through a deliberately
supported resolver. Environment exports alone do not redirect embedded paths.
The snapshot includes required helper dependencies and test-runtime files from
the actual build inventory, not an arbitrary copy of the target directory.
Focused targets must explicitly define their required-owner freshness policy;
they must neither silently run stale helpers nor silently claim that unbuilt
optional helpers are current. Each nested build gets its own snapshot. The
outer snapshot remains until its owning workload has confirmed retirement.
Tests must exercise real nested builds, exact argument boundaries, source and
copy mismatch rejection, and cleanup ordering with per-test leak reporting
active. Shell orchestration fixtures alone do not prove kernel lifetime or
real build reuse.

The fixed local-daemon constructor derives both ACP and recorder-protocol
endpoints from the complete control endpoint (`<control>-acp` and
`<control>-task-manager`), including raw Windows pipe names. Distinct controls
in one directory must not alias. All derived private paths, including the
recordings directory, require the same pre-mutation ownership validation.
Warm daemons retain their advertised endpoints; legacy direct-server defaults
and explicit server flags are not redefined. Recorder clients validate the
actual connected daemon peer before sending RegisterRunner/RegisterSession;
filesystem existence is not Windows named-pipe readiness evidence.

Daemon structured-event reporting and the legacy dashboard/PTY transport are
distinct protocols. Convenience full recording requests daemon discovery through
a library-only intent, without treating its advertised recorder endpoint as a
legacy dashboard socket. Explicit legacy sockets keep their priority. Direct
record CLI defaults, no-monitoring behavior, and implicit passthrough's local-only
behavior remain unchanged; selecting a local-only route does not probe discovery.

Exact AH-classifier-set equality is not proof of equal lifetime: an additional
anonymous terminal/recorder Job may shorten a descendant's lifetime without
changing that set. Any immediate-Job witness used for a private lease must be
an exact retained live process of the scope owner, kept outside such shorter
Jobs. Kernel tests must demonstrate both topologies. The existing isolated-test
workflow must remain usable without propagating parent daemon environment.
Until correct preparation succeeds, cold shared-service creation fails closed.
Host-side passes alone are insufficient: tests must exercise nested private
scope preparation, no outside-lifetime reuse, and rejection without creation or
attachment to an unrelated parent daemon.

Warm use of an already-owned shared service is permitted from a session. Cold
shared-service creation from inside session containment fails closed.
Likewise, an in-session client must not terminate, replace, or delete discovery
state for an unhealthy or version-mismatched shared service before discovering
that restarting it is forbidden; reconciliation belongs to the service owner.
Detached console flags, a new process group, or a nested shared Job are not an ownership
transfer. AH must not enable general or silent Job breakaway, expose arbitrary
executable/argument escape requests, or stop retiring session-owned descendants
to keep a shared service alive.

Windows session recognition is independent of inherited environment markers.
The session owner retains an anonymous, non-inherited kill-on-close Job as the
authoritative ancestor. A distinct, uniquely named classifier Job beneath it
permits exact kernel membership queries without exposing that ancestor's
handle. The classifier name is published in a stable OS-user inventory before
root assignment/resumption; incomplete or unreadable inventory is uncertainty,
not proof that a caller is outside a session. Only the exact registered
classifier's confirmed nonexistence may be treated as a stale entry. Ordinary
CI Jobs and generic terminal-command Jobs are not session classifiers.

Classifier handles grant query rights only, including denial of implicit owner
rights to change their security descriptor. Such a handle may keep the
classifier object alive, but must not keep its processes alive after the
anonymous ancestor is retired or its owner crashes. Retirement of the inventory
entry follows confirmed process/Job retirement, not handle drop or a caller's
cancelled wait. This local inventory is crash-recovery evidence, not an
adversarial authority boundary against code that can modify the supervising
user's state. It grants no elevation or ability to reopen the anonymous owner.

Kernel tests must retain a classifier query handle across abrupt owner death,
prove actual root/descendant absence, reject administrative opens, recognize
environment-scrubbed nested members, and preserve unrelated CI Jobs. Tests also
cover publication/assignment failures and unreadable/partial inventory. Actual
CLI/service tests must prove two-client shared-service survival across normal
and cancelled session retirement while session-owned writers are retired and
joined. Lower-layer fixtures alone are not shared-service integration proof.

### 9.2 Startup, restart, and upgrade

The production AH installation starts the supervising daemon automatically at
user login or system startup, as appropriate to the installation mode. Linux
systemd units and macOS launch agents restart it after failure. Windows uses a
service or scheduled/background mechanism that supervises `ah server serve`,
not merely executor enrollment. Native packages, Home Manager/NixOS, macOS,
Windows, containers, and hosted deployments must all declare who owns daemon
startup and restart.

At startup the daemon opens persistence, acquires its supervision identity,
runs the salvage/reconciliation pass, and only then admits new sessions. It
records a host boot identity so a restart can be distinguished from a daemon
restart on the same boot. Shutdown and planned maintenance persist intent and a
checkpoint before stopping executions. Shutdown hooks improve latency but are
not required for correctness.

Supervisor ownership is itself leased and fenced. If the daemon crashes, the
service manager restarts it and startup reconciliation reconstructs ownership
from obligations, runner manifests, prerequisite attempts/ready proofs, process
inventory, and provider state. The restarted daemon first salvages surviving
runners; it never equates loss of its in-memory handle with loss of the runner.
If both daemon and runner are gone, it follows §4 through privileged prerequisite
readiness and fenced resume.

Daemon hot upgrade is the cooperative form of the same replacement. Socket
handoff and durable generation commit select the new supervisor, while session
and prerequisite runners reconnect from replayable cursors. On the same host
boot, the successor adopts current prerequisite ready proofs and does not rerun
commands merely because its daemon generation changed. A configuration digest
change blocks future launches pending approval but does not interrupt adoption
of an already-running current-epoch agent. Startup reconciliation remains the
fallback if the handoff, successor, predecessor, or entire host is lost. See
[Daemon Hot Upgrades](Daemon-Hot-Upgrades.md) and
[Privileged Session Prerequisites](Privileged-Session-Prerequisites.md#4-daemon-crash-and-smooth-upgrade-behavior).
A hot upgrade replaces neither runner nor agent: sessions on older agent
executables become upgrade-pending and move, by policy, at a safe
checkpoint, and a runner on an older build is replaced only when its agent
restarts anyway ([Live-Upgrades.md](Live-Upgrades.md#agent-upgrades)).

### 9.3 Fault tolerance of local sessions

_Operator decision 2026-12-26._ These five requirements apply Shared
Principle 12 of the organisation's design principles ("High Availability,
Layered Redundancy, and Distributed Systems Defense in Depth") to supervised
and unsupervised local sessions alike. Where another section already says
more for a case, it stands; these say what holds in every case.

### SS-20: Local sessions and shared branches outlive the failure of an auxiliary service

The failure, restart or absence of an auxiliary service degrades only that
service's capability. The auxiliary services are: sign-in (an expired hub
credential, or a hub that cannot be reached), the
web UI and every other viewer, the recording sidecars (the daemon's AHR
aggregator, its upload to the hub, and the follower sockets), and the LLM API
proxy. None of their failures:

- stops, pauses, fences or fails a running local session, or ends its turn;
- closes the session's obligation or records it `stopped` or `interrupted`;
- removes or resets the session's branch, worktree or workspace, or a
  shared branch.

A revoked credential is not covered by this requirement: what it does to a
running session follows the rules for revocation.

The session's observed state names the degraded capability while it lasts
(§10), and the capability is restored out of band: the service restarts or
reconnects, and what it missed is replayed from durable cursors where the
service keeps one. An agent request that fails because the LLM API proxy is
down fails as that request; the session goes on, and the proxy is restarted
for the session's later requests.
_Rationale:_ these services exist to observe, share or speed up a session,
never to own it, so a fault in one must not cost the work it observes.
_Observed by:_ a running native session on a shared branch, with each of
the four services made to fail in turn (credential expired, web UI process
killed, aggregator and uploader killed, proxy killed), stays `live` with the
same execution identity and workspace, the shared branch stays, and the
failed capability returns after its service restarts.

### SS-21: A timeout warns before it ends a command or a turn

Every time limit Agent Harbor applies that ends a running command (a
terminal command an ACP agent started, or a tool or helper process Agent
Harbor runs for the session) or ends an agent's turn warns before it acts,
so that the agent and the session's Extensions can make a checkpoint before
the end. The warning:

- is given once the limit is near: at the later of one minute before the
  limit and half of the limit after its start;
- is a session event, shown to the person on every surface that shows the
  session, given to the agent where its integration accepts a system
  message, and delivered as a lifecycle hook to the session's Extensions
  (their `[[hooks]]` entries, [Extensions.md](Extensions.md));
- names what will be ended, when, and the action that extends or cancels
  the limit where one exists.

A limit whose end is recorded without a warning given before it is a
defect. Not covered: limits Agent Harbor does not apply (the kernel's OOM
killer, an agent's own timeouts), and a stop a person asked for.
_Rationale:_ an end the person and the agent did not see coming loses work
that a minute's notice could have saved or finished.
_Observed by:_ a command run under a short limit produces the warning event,
at the stated time and with its three parts, before the end event, and an
Extension's hook receives the warning and makes a checkpoint that exists
before the end.

### SS-22: An upgrade or restart keeps the turn and says what it restored

A planned replacement of the daemon, a runner or an agent never ends a turn
in progress. The daemon is replaced around running sessions
([Daemon-Hot-Upgrades.md § Goals](Daemon-Hot-Upgrades.md#goals)); a runner
or agent is replaced at a safe checkpoint
([Live-Upgrades.md LU-AREQ8](Live-Upgrades.md#lu-areq8-a-safe-checkpoint-is-the-end-of-a-turn)),
and only a person's explicit "upgrade now" stops one mid-turn. A session
that a replacement cannot carry as it runs is stopped at its next safe
checkpoint and resumed by the successor, never ended with the process it
depended on.

After every restore (a session adopted by a successor daemon, a runner or
agent resumed after an upgrade, an execution relaunched by recovery), the
session's timeline gets one notice that says what happened: the cause, what
was restored, and anything that was not (a turn stopped by "upgrade now", a
command that ended with the old execution). The person sees it on every
surface that shows the session; the agent gets the restart capture's summary
([Live-Upgrades.md LU-AREQ9](Live-Upgrades.md#lu-areq9-every-restart-captures-what-was-running-and-tells-the-agent)).
_Rationale:_ a replacement the person cannot see leaves them to discover a
changed session by its symptoms.
_Observed by:_ a daemon upgrade and an agent upgrade, each with a session in
a turn: the turn finishes, the session continues, and exactly one notice per
restore appears in its timeline.

### SS-23: Clean-up after a crash ends only processes proved ours

Every clean-up Agent Harbor runs after a crash or at startup (the fence of
§4 step 6, the rehydration of §3.4, a daemon's takeover from a predecessor,
and the reclaiming of leftover runners, helpers, proxies, recorders,
terminal servers and sandboxes) signals or ends a process only when it is
proved to be the one recorded:

- by membership in a cgroup (or job object) Agent Harbor created for that
  session or helper and still holds; or
- by its recorded pid together with its recorded start time, the boot it
  started in, and its executable, all re-checked at the moment of the
  signal.

A pid alone, whether read from a pid file, a lock, a manifest or a process
listing, is never enough, and neither are a process name or a command line.
A process group is signalled only while its leader is proved by the second
rule; once the leader is gone, each remembered member is proved and signalled
on its own. A process that cannot be proved is reported and left running.
§11's rule on process termination is this requirement's case for a session's
own tree.
_Rationale:_ a recycled pid, or a process of another user's tool, must
never be ended because it looks like something Agent Harbor left behind.
_Observed by:_ a recorded pid whose process was replaced by an unrelated one
with the same pid (in a pid namespace of the test's own) is not signalled
by any of the clean-ups named above, and the report names it.

### SS-24: Throwing away work that is uncommitted or not pushed needs a person

No automatic path deletes, resets or overwrites a worktree with uncommitted
changes, a local branch or commit not pushed to any remote, or a workspace
state that holds either. Work counts as not pushed only while its content is
on no remote: a commit whose changes reached a remote in another commit (by
cherry-pick, rebase or squash) counts as pushed. Recovery, clean-up, upgrade, rollback and
retention keep such work: where §4 step 8 restores a snapshot over a
workspace, the state it replaces is first kept as a snapshot or branch of
its own, and the restore records where. Deleting such work, or what was kept
of it, needs a person's confirmation for that deletion; an agent's
confirmation is not enough.
_Rationale:_ work that was not pushed exists nowhere else, so its loss cannot be
recovered.
_Observed by:_ a recovery that restores a snapshot over a dirty worktree
leaves the replaced state retrievable; a clean-up of a session whose
branch has a commit that was not pushed keeps the branch until a person confirms; and
a branch whose commit landed on a remote by cherry-pick is not held.

## 10. Backoff, observability, and operator control

Recovery uses bounded exponential backoff with jitter, per-session and
per-provider concurrency limits, and circuit breaking for shared outages. A
new input, credential repair, provider-health transition, operator retry, or
maintenance completion can trigger an immediate eligible reconciliation.

AH exposes, without secrets:

- desired and observed state, current epoch, supervisor owner, and lease age;
- last live evidence, classified recovery cause and its evidence source;
- selected agent capability/version and native or remote identity;
- current attempt, next retry, blocking reason, and message disposition; and
- an append-only timeline of claim, fence, stop, restore, attach/launch,
  instruction, adoption, completion, and terminal actions.

### SS-19: Automatic recovery attempts are limited per session and backed off

_Operator decision 2026-12-09 (milestone M5a, Q5); this text approved by the
operator on 2026-12-09._ The bounded exponential backoff with jitter above
has these numbers, each a `host` configuration key of
[Configuration.md § `[supervision]` Section](Configuration.md#supervision-section):

- **Attempt limit.** A session makes at most
  `supervision.recovery-max-attempts` automatic recovery attempts in a row
  (default 3).
- **Delay.** After the n-th failed attempt in a row, the next attempt is
  scheduled no earlier than a delay drawn uniformly from zero to
  min(`supervision.recovery-backoff-max`,
  `supervision.recovery-backoff-initial` × 2^(n−1)): doubling from the
  initial delay (default 5 s), capped at the maximum (default 5 min), with
  full jitter
  ([Exponential Backoff And Jitter](https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/)).
  The scheduled time is the decision's `backoff_not_before_ms`.
- **Failed attempt.** An attempt fails when its launch fails, when its
  relaunched execution is not verified as the expected session (SS-18), or
  when that execution is lost again before the count resets.
- **Reset.** The count returns to zero once a recovered execution has stayed
  live for `supervision.recovery-backoff-max`. It counts attempts for the
  backoff only: the recovery generation (SS-12) never resets.
- **Exhaustion.** When an attempt fails and no attempt remains, the
  supervisor records `recovery_blocked` with the cause of the failure and
  `automatic_attempts_exhausted` set, and schedules no further automatic
  attempt. The obligation stays open and non-terminal (SS-3).

Rationale: a session whose recovery keeps failing, for example one that
exhausts its memory again on every resume, must not relaunch in a tight
loop, and it must not close either: SS-3 makes an exhausted budget a visible
block, not an end. Satisfaction is observed in the scheduled times of
successive failed attempts, which stay within the bounds above, and in the
block recorded after the last attempt with the obligation still open.

### 10.1 Canonical product events

The daemon turns observed interruption and reconciliation transitions into a
durable `SessionEvent::SessionSupervision` record (`type:
session_supervision`). The existing session store commits the record before the
REST layer publishes it on `GET /api/v1/sessions/{id}/events`; historical reads
and SSE reconnect replay the same logical record. SSE is a projection, not the
source of truth. The variant is appended to the SSZ union without renumbering
existing selectors, and its JSON/SSZ round trip is part of the AHR compatibility
contract.

Each event contains a stable `incidentId`, `recoveryGeneration`, `phase`,
`subject`, classified `cause`, redacted `evidenceKind`, relevant previous/current
epochs, current desired and observed states, and a stable `presentationKey` plus
severity for UI rendering. Attempt ordinal, `WakeBehavior`, recovery-message
disposition, and retry/blocker data are present when applicable. Raw process ids,
commands, prompts, kernel logs, credentials, and evidence paths are not product
event fields. The REST wire contract is defined in
[REST Service API](REST-Service/API.md#session-supervision-events).

The phase vocabulary is:

- `interruption_observed`: AH has independently observed and conservatively
  classified an interruption;
- `recovery_scheduled`, `recovery_started`, and
  `recovery_retry_scheduled`: reconciliation selected or attempted a safe path;
- `recovery_blocked`: safety, approval, capability, resource, or availability
  conditions prevent an eligible attempt;
- `execution_adopted`: a successor supervisor retained the already-running
  current-epoch execution without sending duplicate input;
- `execution_resumed`: an attached or replacement execution is authoritative
  and the continuity obligation is progressing again; and
- `incident_closed`: a completion proof or authorized terminal action closed
  the incident without another live execution.

Subjects include the agent execution, runner, supervisor, host, executor,
provider, and network link. Causes include confirmed OOM, agent crash,
unexpected termination, runner loss, supervisor restart, system restart,
executor loss, network partition, provider disconnect, planned maintenance, and
hot upgrade. A specific cause is legal only with the evidence required by §5;
otherwise AH emits the conservative unexpected-termination classification. A
daemon cannot emit while it is dead, so its service-managed successor
synthesizes the supervisor/system-restart observation during startup
reconciliation from boot identity, service-manager evidence, durable ownership,
and runner manifests before it emits adoption, recovery, or blocker phases.

`SessionResumed` remains the dormant-to-live message-delivery lifecycle event;
it is not overloaded to mean crash recovery. `DispatcherRestarted` remains the
long-horizon campaign event. A recovery instruction may therefore cause a
correlated `SessionResumed`, while the crash/recovery lifecycle is always
communicated through `SessionSupervision`.

The LLM API proxy, third-party agent, and scenario fault controller never
publish `SessionSupervision` in a real run. The production daemon/reconciler is
the sole semantic producer; the REST server persists/relays its records, and
the TUI/WebUI fold those records into an incident card showing what was
observed, whether AH is retrying or blocked, whether input was sent, and how the
incident resolved. Duplicate reconciliation of the same phase/generation is
idempotent and must not create duplicate user notifications.

### 10.2 Simulation and correspondence

Simulation mode has no live daemon. To exercise the same UI contract, the Mock
API Server / `TuiScenarioPlayer` consumes the `expectedSupervision` projection
attached to a Scenario Format `supervisionFault` event, maps it to the canonical
`SessionSupervision` wire type, folds it into the simulated session view, and
streams it over SSE. It does not execute the fault, create a
`FaultInjectionReceipt`, claim evidence, or send the `supervisionFault` event to
the UI. The simulation projector must not derive an OOM, reboot, or other cause
from the requested injection mechanism.

Correspondence tests run the same scenario twice. The real leg uses the
production daemon, REST server, runner, recorder, workspace/provider paths, and
a real supported agent while mocking only the LLM API; an external controller
injects the fault and AH independently emits product events. The simulation leg
uses the expected projection without a daemon. After normalizing only runtime
identities and timing, the ordered `SessionSupervision` subsequence, reconnect
replay fold, and final session projection must match exactly. Simulation parity
is UI/event-contract evidence and never substitutes for the real-agent recovery
evidence required by §13.

Operators may inspect, retry, suspend, resume, cancel, or explicitly abandon an
obligation subject to authorization. A force action that weakens a safety proof
requires an explicit warning and audit record; it cannot silently masquerade as
ordinary recovery. Alerts are level-triggered and retract when the condition is
resolved.

## 11. Security and isolation

- Recovery instructions are privileged system input and are visibly attributed
  as such. Untrusted transcript or workspace content cannot forge their cause
  or instruction identity.
- Tenant, branch, and session authorization is checked when claiming,
  delivering, exporting/importing state, and publishing recovered output.
- Recovery never broadens sandbox, model, approval, network, filesystem, or
  tool permissions from the recorded launch policy.
- Process termination targets a validated contained process tree, cgroup, job
  object, sandbox, VM, or remote job. PID reuse cannot target an unrelated
  process because start time, boot identity, executable, and containment are
  validated.
- Native histories and provider identities are treated as tenant-confidential
  data. Diagnostics redact prompts, tokens, and secret-bearing arguments.

## 12. Formal failure model and assurance contract

The supervision promise has two different kinds of properties:

- **Safety:** a failure, partition, retry, or takeover never manufactures
  completion, loses a durable ownership/cleanup obligation, accepts stale
  output, or releases resources prematurely.
- **Conditional liveness:** when failures and partitions are temporary and the
  required substrate eventually remains available, an open progressing
  obligation returns to one authoritative execution, and a confirmed terminal
  obligation is eventually cleaned up.

Safety does not require the system to be making progress. AH must preserve it
even during an unbounded network partition by refusing ambiguous replacement
or publication. Liveness necessarily has environmental assumptions: no
software can resume an agent through permanent loss of every durable replica,
permanent loss of all eligible hardware, a provider that never becomes
reachable, or an infinite sequence of failures with no recovery interval.

### 12.1 Fault envelope

The formal and integration-test models cover these faults:

| Fault class                                               | Modeled behavior                                                                                                                                                      | Required guarantee                                                                                                                            |
| --------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| Agent, runner, prerequisite runner, or supervisor failure | Crash-stop at any transition boundary, including abrupt OOM or power loss without a shutdown hook. A later process may restart from durable state.                    | Safety always; progress after a stable replacement and its dependencies become available.                                                     |
| Planned maintenance or hot upgrade                        | Any predecessor, successor, listener handoff, runner adoption, or durable generation step may fail.                                                                   | The ordinary startup reconciler remains a safe fallback; a committed current-epoch runner is adopted or fenced exactly once.                  |
| Network split                                             | Messages, acknowledgements, and heartbeats may be lost, duplicated, reordered, or delayed. The split may isolate a prior runner from a new supervisor.                | No isolated or stale epoch publishes authoritative effects; progress resumes after eventual healing and reconciliation.                       |
| Host or executor loss                                     | Volatile memory, process identities, readiness proofs tied to that boot/environment generation, and local connections disappear.                                      | Durable obligations and content-addressed launch/approval data survive; prerequisites are reproved before replacement launch.                 |
| Durable-store failover                                    | A client may lose the result of a committed request, and replicas may be temporarily unavailable. Committed compare-and-swap/transaction results remain linearizable. | Ambiguous writes are queried by stable identity; no acknowledgement loss creates a second accepted claim, execution, instruction, or cleanup. |
| Resource/provider failure                                 | Create, query, fence, stop, and delete may time out or return an unknown outcome.                                                                                     | Intent precedes create, ambiguity remains durable, and intent is retired only after absence is confirmed.                                     |

The safety claim assumes non-Byzantine components, authenticated identities,
atomic and durable committed records, monotonic epoch comparison, and one of
these controls over every authoritative side effect:

1. it passes through an AH or provider sink that validates the current lease
   and epoch; or
2. the old execution's writable substrate is isolated or fenced before a
   replacement receives it.

A detached stale process with unfenced direct access to a shared repository,
credential, or provider is outside the safety envelope. AH must therefore
block replacement rather than claim split-brain safety whenever it cannot
establish one of those controls. Undetected memory/storage corruption,
Byzantine agents, compromise of the privilege broker, and loss of every
durable copy are also outside the proof boundary; detection of any such state
must fail closed and preserve whatever obligation evidence remains.

### 12.2 Safety obligations

Using `[]P` for "always P", every implementation and refinement must preserve
at least these predicates:

```text
[] (ExecutionAllocated => ObligationAndLaunchCapsuleCommitted)
[] (ResourcePresent => DurableResourceIntentPresent)
[] (SessionTerminal => CompletionProof || AuthorizedTerminalAction)
[] (ResourceReleased =>
      SessionTerminal && CleanupIntentCommitted &&
      NoPhysicallyExtantExecutionRemains)
[] (AuthoritativeOutputAccepted =>
      ExecutionEpoch == CurrentEpoch && ValidSupervisorLease)
[] (Cardinality(AuthoritativeExecutions) <= 1)
[] (AuthoritativeExecutionLive =>
      PrerequisiteApprovalMatches && PrerequisiteReadyProofCurrent)
[] (ContinuationMutationStarted =>
      OperationCommitted && InitiatorAuthenticated && RequestAuthorized)
[] (LiveModelProfileUpdated => RunningAgentAcknowledgedModel)
[] (ProfileTransitionCommitted =>
      SameAhSession && AhrCheckpointDurable && SourceEpochFenced)
[] (ForkExecutionAllocated =>
      ChildObligationCommitted && ParentObligationUnchanged &&
      ChildResourceAndAssignmentIntentsCommitted)
[] (AssignmentResourcesConfirmedAbsent =>
      NoPhysicallyExtantAssignedExecutionRemains)
[] (ExecutorAssignmentRetired =>
      AssignmentResourcesConfirmedAbsent &&
      NoPhysicallyExtantAssignedExecutionRemains)
```

An OS process exit changes observed execution state only. It cannot establish
`SessionTerminal`. Resource cleanup is a two-phase obligation: terminal state
permits a durable cleanup intent, and terminal confirmation may follow once all
publishers are fenced. Fencing establishes non-authority, not physical absence:
a fenced process or remote execution remains physically extant until the
substrate observes or completes its retirement. Only after no physically extant
execution remains may AH confirm assignment absence, retire the assignment, or
mark the session resource absent/released. A permanent provider partition may
indefinitely delay that second phase, but cannot erase its durable obligation.

### 12.3 Conditional liveness obligations

Using `P ~> Q` for "P leads to Q", the required liveness properties are:

```text
OpenProgressing ~>
  (AuthoritativeExecutionLive || DesiredStateChanged || SessionTerminal)

AuthorizedTerminalRequested ~> SessionTerminal

SessionTerminal && ResourcePresent ~>
  ResourceAbsent && CleanupIntentRetired

AcceptedContinuation && StableTargetAssumptions ~>
  (TargetAuthoritative || DurableContinuationBlocked)
```

These properties apply when the following recovery assumptions eventually
hold continuously for long enough to complete the corresponding operation:

- failures are finite and temporary partitions eventually heal;
- at least one correctly installed service manager repeatedly restarts an
  eligible supervisor, or another supervisor replica remains available;
- the durable ledger and required resource/provider control planes eventually
  accept requests and return stable query results;
- at least one compatible executor has sufficient CPU, memory, storage, and
  credentials, and the selected agent capability remains usable;
- the exact privileged-prerequisite digest has been approved and its
  idempotent operation/readiness probe can eventually succeed; and
- continuously enabled reconciliation, restart, fencing, preparation, launch,
  terminal-confirmation, and cleanup actions receive weakly fair scheduling.

Explicit user approval is not assumed to happen automatically. Before approval
or while another recovery assumption remains false, the obligation may remain
`recovery_blocked`; §10 requires that state to be durable and actionable. Once
the assumptions stabilize, retry budgets and circuit breakers may control load
but must not prevent eventual reconciliation.

No finite completion-time bound is part of this contract. Implementations may
define service-level objectives separately, but those do not replace the
qualitative liveness property.

### 12.4 Executable abstract model

The normative state machine has an executable TLA+ companion in
[the Agent Session Supervision formal-model directory](Formal/Agent-Session-Supervision/README.md).
The checked baseline models competing supervisors, reusable execution
identities, durable resource intent, terminal/cleanup evidence,
approval/readiness gating, lease-and-epoch fencing, process and supervisor
crashes, host reboot, temporary partition, recovery, and cleanup for one
obligation. Conformance for §7 additionally requires the bounded parent/child,
initiator-authorization, and source/target-assignment extension described by
the formal README and milestones. Until that extension passes, baseline model
results do not establish transition/fork atomicity.

TLC must exhaust the configured finite state spaces for all positive
configurations. The suite also contains expected-failure controls that weaken
exit/completion handling, epoch fencing, intent-before-create,
terminal-before-cleanup, and eventual partition healing. A check is credible
only when the positive models pass and every negative control fails for its
named invariant or temporal property. An arbitrary tool failure does not
satisfy a negative control.

TLA+ Tools and its Java runtime must be pinned by the Nix development/CI
environment. The model runner uses a unique log/evidence directory, keeps TLC's
write-heavy state and Java temporary directories isolated on native temporary
storage, records the exact tool/model/config hashes and explored-state
statistics, prints compact success output, and prints only log paths and sizes
on failure. Apalache may augment TLC for symbolic invariant exploration. TLAPS
may later discharge stable unbounded inductive obligations. Neither is a
substitute for the concrete refinement and fault tests below.

TLC checks every state in the selected finite configurations; it is not an
unbounded mathematical proof and does not prove the Rust implementation. No AH
documentation or release artifact may describe the feature as formally proved
merely because this abstract model passes.

### 12.5 Refinement map and concrete trace conformance

The implementation must keep a versioned refinement map with at least these
correspondences:

| Abstract model                                                        | Concrete evidence                                                                                                                                                                                                                                                   |
| --------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `obligation`, `desired`, `terminalEvidence`                           | Session-obligation row plus accepted-input, completion-proof, and authorized-terminal events.                                                                                                                                                                       |
| `resourceIntent`, `resourcePresent`, `cleanupIntent`                  | Resource-intent ledger, provider observations, cleanup attempts, and absence confirmation.                                                                                                                                                                          |
| `prerequisiteApproved`, `prerequisiteReady`                           | Approved content/profile digest and generation-bound readiness/drop proof.                                                                                                                                                                                          |
| `leaseOwner`, `currentEpoch`                                          | Durable supervisor claim, expiry, compare-and-swap result, and execution epoch.                                                                                                                                                                                     |
| `executionState` (`running`, `fenced`, or `absent`), `executionEpoch` | Runner manifest, process/provider inventory, adoption/fence/physical-retirement result, and published-output epoch. A fenced execution remains in the physically extant set even though it is excluded from authoritative publishers.                               |
| Continuation authorization/profile/checkpoint/assignment              | Authenticated initiator and approval decision, `SessionContinuationOperation`, acknowledged live-model effect or target execution-profile generation, content-addressed AHR checkpoint, parent/child provenance, and source/target executor-assignment obligations. |
| `networkUp`, `nodesUp`, finite failures                               | Harness fault events, boot identities, service-manager events, connection observations, and eventual-healing marker.                                                                                                                                                |
| Model actions                                                         | Named durable transitions emitted before and after each corresponding production side effect.                                                                                                                                                                       |

The mapping identifies which production events linearize obligation creation,
claim/epoch change, launch, adoption, terminal confirmation, and intent
retirement. A machine trace checker reconstructs abstract states from real
daemon/database/provider evidence and fails when:

- a concrete transition has no allowed abstract action;
- a safety invariant becomes false;
- a required concrete action has no refinement mapping;
- a stale epoch produces a canonical filesystem, tool, completion, or remote
  publication; or
- a fault campaign ends without the expected live, terminal, or durable
  blocked/cleanup obligation.

The same trace checker consumes model-generated traces and real integration
evidence. Release campaigns inject failures at every durable boundary and run
the real AH stack and third-party agent binary while mocking only the LLM API.
A version/platform capability claim is conforming only when both the abstract
model gates and its mapped concrete traces pass.

Any change to the obligation states, lease/epoch protocol, resource lifecycle,
prerequisite gate, failure assumptions, fairness, or refinement map invalidates
the prior formal evidence and requires the complete positive/negative model
suite plus affected concrete campaigns to run again.

## 13. Verification requirements

Tests follow
[Designing Automated Tests](../docs/contributors/Designing-Automated-Tests.md):
integration and end-to-end tests run the real AH CLI, daemon, REST server,
database, recorder, workspace provider, service boundary, third-party agent
binary, process tree, and filesystem. **Only the LLM API is mocked**, using the
deterministic LLM proxy/scenario machinery. A fake agent process is not proof
that a vendor's resume interface works.

Unit and property tests may inject time, boot identity, process observations,
provider responses, and crash points to make races deterministic. These tests
complement rather than replace the real-agent integration matrix.

Real-stack failures are declared as first-class `supervisionFault` events in
the shared [Scenario Format](Scenario-Format.md#supervision-fault-events) and
are consumed by the test executor, not by the LLM proxy or agent. The executor
waits for the event's typed production-observation barrier, records an
injection intent, applies or heals the real platform fault, verifies the
resolved process/service/boot/link identity and observed mechanism, persists a
`FaultInjectionReceipt`, and only then advances the timeline. Release-gate
scenarios may not replace these events with wall-clock sleeps or arbitrary
`userCommand` kills. OOM, reboot, partition, and provider-loss classifications
must be supported by their real substrate evidence rather than a cause label
from the scenario.

The acceptance matrix includes:

- failure after every persist/allocate/launch/adopt boundary;
- real process kill, proven OOM, panic/non-zero crash, and vanished process;
- daemon kill with a surviving runner and daemon kill with a dead runner;
- host reboot, daemon auto-start, planned maintenance, and hot upgrade;
- supervisor crash before and after each claim, prerequisite, fence, launch,
  adoption, completion, and hot-upgrade generation boundary;
- unchanged prerequisite approval/readiness reuse, changed-command reapproval,
  mandatory idempotency, and privileged-bootstrap drop proof;
- local, VM, and devcontainer restart ordering that makes approved
  prerequisites ready before recovered agent launch;
- awaiting-input and suspended sessions that must not be restarted;
- one real interrupted/resumed scenario for every capability marked supported;
- native auto-continuation, attach-only, waiting-input, and prompt-based wake
  behavior;
- daemon-synthesized `SessionSupervision` events for process, runner, daemon,
  host, executor, provider, and partition incidents, including SSE replay and
  final UI projection;
- exact simulator-to-real-server correspondence for representative recover,
  retry, blocked, adopt, resume, and terminal paths, with a real third-party
  agent and only its LLM API mocked on the real leg;
- completion-versus-recovery, input-versus-completion, lease, epoch, PID reuse,
  and ambiguous-request races;
- multi-replica takeover and partition tests proving at most one authoritative
  execution; and
- all four same/different-executor profile-transition/fork obligation cases,
  for both developer and agent initiators, plus acknowledged live model switch,
  cross-agent AHR import, lossy-context consent/approval, idempotent retry,
  completion race, and crash at every continuation boundary;
- unsupported versions, missing credentials, corrupt history, and provider
  outage remaining durable and visible as `recovery_blocked`.

Every test creates a unique log and evidence directory. Successful tests print
only a compact result. Failed tests print the relevant log paths and sizes,
not the complete logs. A skipped, credential-blocked, or unsupported agent cell
is reported as an explicit coverage gap and cannot satisfy a release gate.

## 14. Acceptance invariants

The feature is conforming only when all of these invariants hold:

1. No supervised execution exists without a previously committed open
   obligation and launch capsule.
2. No process, daemon, host, executor, or network failure closes an obligation
   without capability-specific completion proof or an authorized terminal
   action.
3. Every `progressing` obligation eventually has one authoritative execution,
   is actively retrying under policy, or is durably `recovery_blocked` with a
   visible reason.
4. At most one execution epoch may publish authoritative output for a session,
   and no replacement launches before the prior execution is safely fenced.
5. Recovery preserves the AH session, branch, history, and proven native or
   remote identity; forks are never reported as resume.
6. Recovery input matches the proven cause and `WakeBehavior`; attach-only and
   auto-continuing agents receive no duplicate message.
7. A supported capability has a passing real-agent interruption/resume test
   that mocks only the LLM API.
8. The installed daemon starts automatically and reconciles obligations after
   daemon and host restart on every platform where supervision is advertised.
9. Blocked recovery, ambiguous external effects, and exhausted automatic
   retries remain durable, observable, and operator-actionable.
10. No new or recovered execution launches before its current
    `ensure-privileged-session-prerequisites` entries are approved and ready;
    every bootstrap is idempotent and proves immediate privilege reduction.
11. Session-scoped resources and runtime references are released only after
    terminal confirmation; branch cleanup remains a separate authorized
    obligation.
12. An in-place agent/model transition preserves the AH session and open continuity
    obligation, is reconstructed from a durable AHR checkpoint, fences the
    source epoch before target publication, and retains every superseded
    executor/resource cleanup obligation until confirmed absent. An
    acknowledged live model switch preserves the same obligation without
    inventing replacement-resource cleanup.
13. A fork commits a distinct child session, branch/resource, and executor
    assignment obligation before allocation; it may choose any supported
    agent/model/executor without changing the parent session or obligation.
    Developer- and agent-initiated requests satisfy the same invariants.
14. Every classified interruption and material recovery transition is durably
    represented by an idempotent canonical product event before SSE publication;
    a daemon successor backfills its own crash/restart observation, while a
    simulation emits the same UI projection without being counted as production
    supervision evidence.

Conformance evidence for invariants 1–4 and 10–14 includes the positive and
negative model checks plus concrete trace refinement required by §12. Passing
the abstract model without mapped production fault traces, or passing concrete
tests against a weakened/unverified abstract protocol, is insufficient.

## References

- [Task & Branch Resource Management](Task-Resource-Management.md) — durable
  resource intent, reconciliation, fencing, STONITH, and branch lifetime.
- [Session Lifecycle](Session-Lifecycle.md) — durable session identity,
  dormant/live projection, delivery, and continuation.
- [RunningAgent](RunningAgent.md) — ephemeral process/transport handle.
- [Durable Execution State and HA](Durable-Execution-State-and-HA.md) — leases,
  epochs, multi-replica takeover, and restore behavior.
- [Daemon Hot Upgrades](Daemon-Hot-Upgrades.md) — cooperative handoff and
  salvage behavior.
- [Privileged Session Prerequisites](Privileged-Session-Prerequisites.md) —
  approval-bound, idempotent privileged environment readiness before launch.
- [Session Forking Implementation Details](3rd-Party-Agents/Session-Forking-Implementation-Details.md)
  — AHR-to-target-agent conversion and fork materialization.
- [Fleet Session Archive](Fleet-Session-Archive.md) — import of native agent
  sessions into the server as recorded sessions, and their resume on any
  executor through `AhrImportCapability`.
- [Session Leadership Migration](Session-Leadership-Migration.md) — shared
  AHR fence and cross-executor handoff machinery.
- [Executor Enrollment](Executor-Enrollment.md#63-service-definition-pattern)
  — existing checkpoint/control RPCs and continuation-aware `LaunchSession`.
- [REST Service API](REST-Service/API.md#session-continuation-transitions-and-forks)
  — initiator-aware discovery, extended fork routes, and transition operations.
- [Scenario Format](Scenario-Format.md#supervision-fault-events) — declarative
  crash, reboot, OOM, partition, and healing events consumed by the real-stack
  test executor.
- [Agent Session Supervision formal model](Formal/Agent-Session-Supervision/README.md)
  — executable safety/liveness abstraction, negative controls, and proof
  boundary.
- [Specifying Systems](https://lamport.azurewebsites.net/tla/book.html) — TLA+
  language and specification method.
- [Safety, Liveness, and Fairness](https://lamport.azurewebsites.net/tla/safety-liveness.pdf)
  — formal distinction and fairness assumptions used by §12.
- [Model Checking TLA+ Specifications](https://www.microsoft.com/en-us/research/publication/model-checking-tla-specifications/)
  — TLC model-checking scope and technique.
- [Claude Code CLI](https://docs.anthropic.com/en/docs/claude-code/cli-usage)
- [Codex resume CLI](https://github.com/openai/codex/blob/main/codex-rs/exec/src/cli.rs)
- [OpenCode CLI](https://opencode.ai/docs/cli/)
- [Gemini CLI session management](https://github.com/google-gemini/gemini-cli/blob/main/docs/cli/session-management.md)
- [Qwen Code headless resume](https://github.com/QwenLM/qwen-code/blob/main/docs/users/features/headless.md)
- [Grok Build sessions](https://github.com/xai-org/grok-build/blob/main/crates/codegen/xai-grok-pager/docs/user-guide/17-sessions.md)
- [GitHub Copilot CLI session continuity](https://docs.github.com/en/copilot/how-tos/copilot-cli/use-copilot-cli/chronicle)
- [Cursor Agent CLI parameters](https://docs.cursor.com/en/cli/reference/parameters)
- [Amp threads](https://ampcode.com/manual)
- [AntiGravity resume](https://antigravity.google/docs/cli/commands/resume/)
