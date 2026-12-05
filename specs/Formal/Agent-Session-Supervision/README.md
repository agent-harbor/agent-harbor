# Agent Session Supervision formal model

`AgentSessionSupervision.tla` is the executable abstract companion to
[Agent Session Supervision](../../Agent-Session-Supervision.md), especially its
formal failure model and proof obligations. Parent and fork-child sessions are
independent entries in the same obligation map, each with its own desired and
terminal state, prerequisite state, lease/epoch, execution, resource intent,
and cleanup outcome. TLC also explores a separate continuation-operation record,
separate source/target executor assignments, competing supervisors, and reusable
execution identities.

The model is not by itself a proof of the Rust implementation. Conformance also
requires the refinement map, production-event trace checker, integration fault
campaigns, and release gates required by the governing specification and
[milestone plan](../../../milestones/Agent-Session-Supervision.milestones.org).

## Checked properties

The positive model checks:

- no terminal state without completion or authorized-terminal evidence;
- no resource creation without durable intent, no cleanup while open, and no
  resource or assignment absence while a running or fenced execution remains
  physically extant;
- no more than one authoritative execution;
- never two running executions of one obligation: an ordinary recovery launch
  waits until every earlier execution of the obligation is retired;
- no accepted output from an invalid lease or epoch;
- approved, ready privileged prerequisites gate authoritative execution;
- eventual return of every open parent or child obligation to authoritative
  execution after finitely many crash/reboot or partition events;
- eventual AH confirmation after valid terminal evidence is durably available,
  followed by resource and assignment cleanup for that terminal obligation; and
- eventual resolution of an admitted transition or fork after target intent,
  checkpoint, source preparation, target launch, verification, and adoption.

Liveness depends on the explicit fairness and finite-failure assumptions in the
specification. The model deliberately does not claim progress through a
permanent partition, permanent loss of durable state, or an infinite sequence
of failures without a stable recovery interval. Completion-proof arrival and
authorized terminal requests are external environment actions with no weak or
strong fairness assumption: the model never requires an agent to finish. Only
AH's fencing, confirmation, and cleanup steps are weakly fair once the matching
durable external evidence exists. Terminal confirmation establishes
non-authority and may leave a fenced execution physically extant. Cleanup
liveness is therefore conditional on an obligation already being terminal while
its resources or assignment remain, and the checked cleanup path retires each
fenced execution before confirming assignment absence or releasing resources.

## Transition and fork abstraction boundary

The TLA+ module composes the session/resource recovery core with one bounded
continuation operation and a parent/child obligation pair. A restart-backed
in-place profile transition commits its target assignment and resource intent
before the AHR checkpoint and source fence, then allocates, verifies, adopts,
and commits the target. Its source assignment cannot retire until its resources
are confirmed absent. A fork uses the same write-ahead target-intent ordering
and durable consistent-cut checkpoint, but deliberately bypasses source
preparation/fencing. It creates exactly one child obligation before allocation
and proves that no step of the fork changes the parent's obligation, its extant
executions, or the source assignment: a history variable compares that frame
before and after each continuation step, so a change made by the environment
(suspension, an authorized terminal request, a crash) is not attributed to the
fork. Once committed, parent and child leave the
operation machine and independently use the ordinary recovery, completion,
assignment-retirement, and resource-cleanup actions. An acknowledged in-process
`set_model` changes profile metadata but does not allocate or replace a modeled
execution, so it remains outside the resource-transition actions.

Developer- and agent-initiated operations share the transitions only after the
initiator has been admitted. Agent requests that expand authority are rejected;
the matching negative control deliberately disables that guard and must reach
the named authorization invariant. The model similarly contains exact mutation
controls for duplicate child allocation, parent mutation, and assignment
retirement while resources remain present.

`prerequisiteApproved` abstracts either an authenticated human approval of the
exact resolved command/context or a pre-enrolled disposable-CI policy approval.
The model deliberately does not make approval a fair internal action: an agent,
repository process, ambient `CI=true`, or recovering supervisor cannot create
it. Command/closure safety is an environment assumption owned by the approver,
not a property that this session-lifecycle model claims to prove.

This remains an abstraction, not an implementation proof. Concrete refinement
traces must show that production continuation records, executor assignments,
resource intents, epochs, and AHR checkpoints map to these variables without
erasing an ambiguous external effect.

## Configurations

| Configuration                               | Expected TLC result                                   | Purpose                                                                              |
| ------------------------------------------- | ----------------------------------------------------- | ------------------------------------------------------------------------------------ |
| `AgentSessionSupervision.cfg`               | Pass                                                  | Recovery-core safety and conditional liveness.                                       |
| `SafetyOnly.cfg`                            | Pass                                                  | Combined recovery/continuation safety state space.                                   |
| `ContinuationLiveness.cfg`                  | Pass                                                  | Admitted transition/fork operations resolve under fairness.                          |
| `CombinedFair.cfg`                          | Pass                                                  | Continuity, continuation, and conditional terminal cleanup compose.                  |
| `PostForkCleanup.cfg`                       | Pass                                                  | Fenced extant parent/child executions retire before assignment and resource cleanup. |
| `NegativeFalseCompletion.cfg`               | Fail `NoFalseCompletion`                              | Proves the suite detects process exit being treated as completion.                   |
| `NegativeStaleEpoch.cfg`                    | Fail `NoUnauthorizedOutputAccepted`                   | Proves the suite detects missing epoch/output fencing.                               |
| `NegativeMissingIntent.cfg`                 | Fail `NoResourceWithoutIntent`                        | Proves the suite detects create-before-intent.                                       |
| `NegativePrematureCleanup.cfg`              | Fail `NoPrematureRelease`                             | Proves the suite detects cleanup before terminal confirmation.                       |
| `NegativeNoHealing.cfg`                     | Fail a temporal property                              | Demonstrates why eventual healing is a liveness assumption.                          |
| `NegativeUnauthorizedAgentExpansion.cfg`    | Fail `NoUnauthorizedContinuation`                     | Proves agent initiation cannot silently expand authority.                            |
| `NegativeDuplicateChild.cfg`                | Fail `ForkCreatesAtMostOneChild`                      | Proves retry cannot allocate a second fork child.                                    |
| `NegativeParentMutation.cfg`                | Fail `ForkPreservesParent`                            | Proves a fork cannot close or replace its parent obligation.                         |
| `NegativePrematureAssignmentRetirement.cfg` | Fail `NoPrematureAssignmentRetirement`                | Proves a source assignment remains until cleanup is confirmed.                       |
| `NegativeFencedExecutionCleanup.cfg`        | Fail `ConfirmedAssignmentAbsenceHasNoExtantExecution` | Proves a fenced process cannot be mistaken for physical absence.                     |
| `NegativeUnfencedTarget.cfg`                | Fail `ProfileTransitionFencesSource`                  | Proves target allocation cannot race an unfenced source execution.                   |
| `NegativeFenceBeforeIntent.cfg`             | Fail `TargetIntentBeforeSourcePreparation`            | Proves source fencing cannot precede target assignment/resource intent.              |
| `NegativeUnverifiedTarget.cfg`              | Fail `TargetVerifiedBeforeAdoption`                   | Proves a launched target cannot become authoritative before verification.            |
| `NegativeChildNoRecovery.cfg`               | Fail a child-continuity property                      | Proves a committed fork child remains an independent recovery obligation.            |
| `NegativeTargetLeak.cfg`                    | Fail conditional terminal cleanup                     | Non-vacuously proves target resources must retire before child cleanup.              |

The `ah-session-supervision-model-check` CLI and its reusable library run this
complete configuration set with pinned TLA+ Tools 1.7.2 and Java inputs. Each
negative configuration passes only when TLC reports its exact expected named
invariant or temporal violation, the matching canonical trace/lasso shape, and
the documented TLC exit code; an arbitrary non-zero exit, injected property
name, unexpected stderr, or tool exception is a failure. Every
invocation uses isolated Java and TLC state directories on native temporary
storage and writes a unique full log plus a JSON report containing model,
configuration, and tool hashes and explored-state statistics. Run it through
the development environment with:

```console
cargo run --locked -p ah-session-supervision --bin ah-session-supervision-model-check
```

The generated developer capability inventory comes from the executable
registry rather than this document:

```console
cargo run --locked -p ah-session-supervision --bin ah-session-supervision-capabilities
```

The recovery baseline uses two supervisors, two execution identities, two
possible failure events, four epochs, and one parent obligation. The combined
profile-transition/fork baseline uses one supervisor, two execution identities,
one possible failure event, three epochs, and independent parent/child
obligations after fork adoption. The broad safety configuration bounds the
same operation shapes to one supervisor and one failure so exhaustive checking
remains suitable for the default package gate.
The exact state counts and hashes are emitted by each run instead of copied into
this document, because changing the abstraction, constants, fairness,
invariants, or refinement map invalidates that evidence and requires the
complete positive and negative suite to run again.
