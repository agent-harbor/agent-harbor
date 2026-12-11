---
title: Devcontainer Forking
status: Approved
last_updated: 2026-11-23
---

# Devcontainer Forking

> **Status:** Approved 2026-11-23 by Zahary Karadjov (relayed by voice-mgr):
> "The spec (Part A), the 12 links (Part B), and C1-C6 all (a)." ☐ Planned.
> Nothing in this document is implemented. It reuses implemented primitives,
> which are marked ✓ where they are named.

## Summary

A session can be **forked into a new devcontainer**. The fork is a new session
with its own AH session id, its own AHR root, its own writable workspace, and
its own container, which is a new executor. The parent keeps running,
unchanged, in its own environment.

The fork's workspace is synced **the way `switch-os` syncs a workspace**
([Session-Leadership-Migration.md § Migration Flow](Session-Leadership-Migration.md#migration-flow),
steps 1 and 5):

1. At a fence, the parent's version-controlled state is captured as a
   content-addressed snapshot.
2. The new container clean-clones the base commit.
3. It imports the snapshot. Content the container already holds is a cache hit,
   and everything it fetches is verified.
4. The committed, staged, unstaged and, optionally, untracked layers are
   applied with `ah-workspace-delta`.

There is no second sync mechanism. Forking differs from `switch-os` only in
what happens to the parent and to leadership (see
[What differs from switch-os](#what-differs-from-switch-os)).

This is the "fork on a different executor" of
[Agent-Session-Supervision.md § 7.6](Agent-Session-Supervision.md#76-fork-with-any-supported-agentmodel)
and § 7.7, specialized to a target executor that is a devcontainer started
for the fork.

Operator, 2026-11-23, verbatim: "Define devcontainer forking in the specs. It
could be a new file, but it should be linked from all existing relevant spec
files. I think the workspace should be synced in the same way we sync
workspace in switch-os."

## Decisions

Approved 2026-11-23 by Zahary Karadjov, each choice as option (a). The sections
below carry them:

- **C1. Default target of a fork made in a devcontainer:** the same
  container, as an AgentHarborFS branch. A new container is requested
  explicitly ([When a fork goes to a new container](#when-a-fork-goes-to-a-new-container)).
- **C2. How a container fork is requested:** `ah session branch` and
  `ah session branch-from-session` take `--sandbox-type devcontainer`; REST
  takes a `targetProfile` with `sandbox.kind: devcontainer` and the executor
  selector `new`, added to Agent-Session-Supervision.md § 7.3;
  `ah agent command fork` covers forks the agent starts
  ([Requesting a container fork](#requesting-a-container-fork)).
- **C3. Image:** the parent's image digest by default; the image the recipe
  builds now, or any compliant image, on request ([Image](#image)).
- **C4. Untracked files:** follow `include-untracked`, off by default, as
  switch-os does ([The flow](#the-flow), step 3).
- **C5. A past point with no snapshot:** refused, naming the nearest point
  that has one ([The flow](#the-flow), step 1).
- **C6. Parents outside devcontainers** (on a host or in a VM): in scope,
  with the same mechanism ([Terms](#terms), _Parent_).

## Terms

- **Parent**: the session being forked. It may run in a devcontainer, a VM
  guest or on a host.
- **Container fork**: a fork whose target executor is a devcontainer started
  for it. That container serves only the fork.
- **In-container fork**: a fork on the parent's current executor. When the
  parent runs in a devcontainer, that is the parent's own container, and the
  fork's workspace is an AgentHarborFS branch there
  ([CLI-FS-Snapshot-Provider-Selection.md § Inside a devcontainer](CLI-FS-Snapshot-Provider-Selection.md#inside-a-devcontainer)).
- **Fork point**: the AHR sequence, and the filesystem state, that the fork
  starts from.

## Goals

- Fork any session into a devcontainer of its own, with the same contract as
  any fork of Agent-Session-Supervision.md § 7.6. That contract gives the fork
  its own session id, AHR root, writable workspace, executor assignment and
  cleanup obligation, and leaves the parent unchanged.
- Sync the fork's workspace with the switch-os materialization, unchanged.
- Give the fork full isolation from its parent: its own container, namespaces,
  network policy, AgentHarborFS daemon and store, and enrollment identity.
- Let the fork run without interpose's limits. A session in a devcontainer
  works in place in its checkout
  ([Devcontainer-Design.md § Snapshot Providers in a Devcontainer](Nix-Devcontainer/Devcontainer-Design.md#snapshot-providers-in-a-devcontainer)).

## Non-goals

- Carrying build outputs, caches, ignored files or other unversioned state.
  The fork carries what switch-os carries. Its builds start cold, unless the
  starting point's `build-command` warms them
  ([Session-Starting-Points.md § Build Cache Warming After Delta](Session-Starting-Points.md#build-cache-warming-after-delta)).
  Carrying build state needs the proposed snapshot export and import of
  [AgentHarborFS-Persistence.md](AgentHarborFS/AgentHarborFS-Persistence.md)
  (see [Future](#future)).
- Sharing anything mutable between parent and fork, such as a store, a volume
  or a branch. Agent-Session-Supervision.md § 7.6 forbids it, and one process
  owns an AgentHarborFS store at a time (AgentHarborFS-Persistence.md
  § Ownership).
- Copying the parent's container (`docker commit`). It would carry the parent's
  whole store, with its other branches, the parent's runtime credentials and
  its enrollment state. It is also not a consistent cut of the store.

## When a fork goes to a new container

A fork names its target executor as every fork does (Agent-Session-Supervision.md
§ 7.3, `TargetExecutionProfile`). A container fork is requested by a target
profile whose sandbox kind is `devcontainer` and whose executor selector asks
for a **new** executor (see [Requesting a container fork](#requesting-a-container-fork)).

The default target of a fork is its parent's current executor. That is
unchanged. In a devcontainer the default is therefore an in-container fork, an
AgentHarborFS branch created in milliseconds. A container fork is requested
explicitly, when the fork needs one of these:

- isolation from its parent;
- work without interpose's limits;
- another image or toolchain.

## Requesting a container fork

It extends the existing surfaces, as Agent-Session-Supervision.md § 7.1
requires. No `/forks` resource is added.

- **CLI.** `ah session branch` and `ah session branch-from-session` accept
  `--sandbox-type devcontainer`. With it, they also accept
  `--sandbox-profile <NAME>`, which defaults to the parent's sandbox profile,
  and `--image <parent|recipe|REF>` (see [Image](#image)).
- **REST.** `POST /api/v1/sessions/{id}/branch` and `…/session-branch` accept a
  `targetProfile` whose `sandbox.kind` is `devcontainer` and whose
  `executor.selector` is `new`. The server provisions a devcontainer executor
  on the host that placement selects. That is the parent's host when the parent
  runs in a devcontainer there, and otherwise a host that advertises
  devcontainer launches.
- **Agent-originated.** `ah agent command fork --sandbox-type devcontainer`
  is the thin in-session command of § 7.1. It submits the same request.

## The flow

Every step runs inside the durable `SessionContinuationOperation`
(Agent-Session-Supervision.md § 7.8). Before anything is allocated, the
operation commits five things: the child session obligation, its provenance
(parent and fork point), the target profile, the intent to assign the child
to the new container, and the intent to create the container.

1. **Fence the fork point and capture it.**
   - When the fork point is the parent's head:
     - The parent's AHR is flushed up to the fork point and the command
       blocks until the server acknowledges it. This is switch-os step 1's
       flush-and-block-until-acked ✓.
     - The parent's version-controlled state at the same point is captured
       as a content-addressed snapshot (`FencedSnapshot` ✓, BLAKE3 canonical
       Merkle `SnapshotId`, `ah1s:b3:<root>`) and published to the server's
       snapshot store.
     - The parent is not stopped. The fence is the quiesced point of switch-os
       step 1, held only long enough to capture the snapshot.
     - The capture reads the parent's working tree with `ah-workspace-delta`,
       whatever provider the parent uses, including none (in place in its
       checkout).
   - When the fork point is a historical moment or snapshot: the snapshot that
     the moment resolves to is used, as `POST …/branch` resolves one today. A
     parent that worked in place with no provider holds snapshots only where
     one was taken. A historical point with no snapshot is refused before
     anything is allocated, and the refusal names the nearest point that has
     one.
2. **Start the container.**
   - The devcontainer launcher starts the image of [Image](#image), with the
     sandbox profile's network, resource and path policy.
   - The container's checkout is the starting point at the snapshot's base
     commit, copied into the image at the recipe's `[layer3_source].destination`.
     This is the `--sandbox` rule of
     [Devcontainer-Design.md § Requirements on a devcontainer definition](Nix-Devcontainer/Devcontainer-Design.md#requirements-on-a-devcontainer-definition),
     item 1.
   - The entrypoint starts the container's own AgentHarborFS daemon on its own
     store (item 5 of that section).
   - The enrollment agent enrolls a **new** session-scoped identity bound to
     the child session
     ([Executor-Enrollment.md](Executor-Enrollment.md), session-scoped
     identities). The fork never reuses the parent's identity.
3. **Materialize the workspace.** This is switch-os step 5, through the same
   `WorkingTreeMaterializer` ✓, at the container's checkout:
   - Clean-clone the base commit. When the image's checkout is already at that
     commit, this is a no-op.
   - Import the fenced snapshot content-addressed. Content the container
     already holds is a local hit (`BlobStore::has_blob`) and is not fetched.
     Missing content is fetched and verified against its hash before use.
   - Apply the committed, staged and unstaged layers, and the untracked layer
     when `include-untracked` is set, with `ah-workspace-delta` (✓ for the
     apply itself; ☐ for the remote call, which the container's server
     refuses `401` until the launcher hands the executor that server's owner
     credential: [record](../issues/2026-12-10-a-remote-dirty-starting-point-launch-cannot-apply-its-delta-because-the-host-sends-no-owner-credential.org))
     (`POST /api/v1/delta/apply` from outside the container, with the
     container server's owner credential, to a checkout inside its configured
     workspace roots: [API.md → Workspace Delta Application](REST-Service/API.md#workspace-delta-application)). A delta that
     does not apply fails the step. It is never applied partially.
   - Then run the starting point's `build-command`, if one is configured.
4. **Continue as the child.**
   - The child session is launched in the container with its target profile's
     agent and model, its history imported by the target's
     `AhrImportCapability` (Agent-Session-Supervision.md § 7.3), and its
     account bound by the credential portability model that switch-os step 6
     uses ([Credential-Automation.md](Credential-Automation.md)).
   - It works in place in its checkout, as every devcontainer session does.
   - It becomes authoritative only for its own session epoch.
5. **Record the fork.** The child's `forkedFrom` names the parent, the fork
   point (moment or AHR sequence) and the fenced snapshot's `SnapshotId`. The
   child's executor route is the container's. The fork appears in the branch
   DAG (`ah session branches`), not in the spawn DAG
   ([CLI/session.md](CLI/session.md#the-session-dag-and-the-branch-dag-are-two-different-graphs)).

## What differs from switch-os

|                | switch-os                                                                      | Container fork                                |
| -------------- | ------------------------------------------------------------------------------ | --------------------------------------------- |
| Session id     | the same session continues                                                     | a new child session                           |
| Source         | the local agent exits and the session is `Dormant` until the target resumes it | the parent keeps running, unchanged           |
| Leadership     | moves to the target                                                            | nothing moves; the child leads only itself    |
| Source lease   | retired                                                                        | untouched                                     |
| Target         | a target-OS executor                                                           | a new devcontainer executor                   |
| Fence          | the final state before handoff                                                 | the fork point; the parent continues after it |
| Workspace sync | steps 1 and 5                                                                  | **the same steps 1 and 5**                    |

## Image

- `--image parent` (default when the parent runs in a devcontainer): the
  parent's project image, by digest. The fork has the same toolchain, and the
  image's checkout makes the clean clone a cache hit.
- `--image recipe`: the image the project's `.ah/devcontainer-recipe.toml`
  builds now. This is the default when the parent is not in a devcontainer.
- `--image <REF>`: any image that meets Devcontainer-Design.md § Requirements
  on a devcontainer definition.

Only version-controlled state is carried, so another image or OS needs nothing
more. That is the cross-environment case of
[Session-Starting-Points.md § Cross-Environment Handling](Session-Starting-Points.md#cross-environment-handling).

## Secrets and credentials

- The fenced snapshot holds version-controlled content, plus untracked files
  when `include-untracked` is set. It goes through the same exclusions as the
  `--sandbox` starting-point copy.
- The parent's credentials, runtime tokens and AgentHarborFS store never reach
  the fork's container.
- The fork's credentials are bound for the child alone (step 4).

## Lifetime and cleanup

- The container belongs to the child's `ExecutorSessionAssignment` and its
  resource obligation (Agent-Session-Supervision.md § 7.7, "Fork on a different
  executor").
- When the child reaches a terminal state, the server captures its final diff
  before it tears the container down, as for any ephemeral managed
  devcontainer
  ([Executor-Enrollment.md](Executor-Enrollment.md), the final-diff capture
  before runtime teardown).
- The fork's lifetime is not nested in its parent's. Ending or deleting the
  parent does not end or delete the fork, and ending the fork does not change
  the parent's obligation (§ 7.6).

## Failure

- A failure before the child becomes authoritative leaves the parent as it
  was. That covers a refused fork point, a container that does not start or
  enroll, and a delta that does not apply.
- In each case the operation reaches `blocked` or `cancelled`. The container,
  if one started, is torn down as part of the child's cleanup obligation.
- The error names the step that failed.
- A retry with the same idempotency key returns the same child and operation
  (§ 7.6). It never starts a second container.

## Future

**Carrying build state.** Exporting the snapshot of an AgentHarborFS branch,
build output included, and adding it as a Layer-4 image layer
(`OciLayoutImageBuilder`;
[Session-Starting-Points.md § Image-Backed Starting Point Layers](Session-Starting-Points.md#image-backed-starting-point-layers))
would give a fork a warm tree. It needs:

- the snapshot export to become a supported surface (today it is
  `SnapshotExportRequest`, internal to the daemon);
- the environment-identity rule of AgentHarborFS-Persistence.md.

It is not part of this specification.

## Verification

Planned tests (none written). Each one extends the switch-os tests named in
Session-Leadership-Migration.md § Implementation Reuse rather than duplicating
them.

- **Fork from the head, parent in a devcontainer.** The child's checkout equals
  the parent's committed, staged and unstaged state at the fence. Its
  `forkedFrom` carries the snapshot id. The parent keeps running and writing.
  After the fork, its writes do not appear in the child, and the child's do not
  appear in the parent.
- **Presence-skip.** A fork with `--image parent` fetches no blob the image
  already holds. The switch-os prefetch assertion "already present ⇒ zero
  fetches" holds.
- **Another image.** A fork onto another image carries only the
  version-controlled layers. Untracked files follow `include-untracked`.
- **Isolation.** The child container holds no file of the parent's
  AgentHarborFS store, no parent credential, and a different enrollment
  identity.
- **Lifetime.** Deleting the parent leaves the child running. Ending the child
  tears its container down after the final diff is captured.
- **Failure.** With a delta that does not apply, the operation fails at step 3,
  the container is torn down, and the parent is unchanged. A retry with the
  same key starts no second container.
- **Historical point without a snapshot.** It is refused before any container
  starts, and the refusal names the nearest point that has one.

## Relationship to other specs

- [Agent-Session-Supervision.md § 7](Agent-Session-Supervision.md#7-session-transitions-migrations-and-forks):
  the fork contract, the target profile, the durable operation and the
  executor-assignment obligations that this document specializes.
- [Session-Leadership-Migration.md](Session-Leadership-Migration.md): the
  workspace sync, reused unchanged.
- [CLI-FS-Snapshot-Provider-Selection.md § Inside a devcontainer](CLI-FS-Snapshot-Provider-Selection.md#inside-a-devcontainer)
  and [Devcontainer-Design.md](Nix-Devcontainer/Devcontainer-Design.md): the
  container's rules (in-place sessions, the AgentHarborFS daemon, the checkout).
- [Session-Starting-Points.md](Session-Starting-Points.md): starting points,
  cross-environment deltas, build-cache warming and image layers.
- [Composable-Branch-Agent-Workflow.md](Composable-Branch-Agent-Workflow.md):
  `ah branch`, the in-container fork's filesystem branch.
- [CLI/session.md](CLI/session.md): `ah session branch`.
- [Sandbox-Profiles.md](Sandbox-Profiles.md): the `devcontainer` sandbox kind.
- [Executor-Enrollment.md](Executor-Enrollment.md): session-scoped identities
  and the teardown of an ephemeral managed devcontainer.
