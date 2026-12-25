---
title: Session Leadership Migration (switch-os)
status: Draft
last_updated: 2026-06-25
---

# Session Leadership Migration (switch-os)

## Summary

A running agent can decide that its session should continue on a **different executor** —
typically one running a **different operating system** (e.g. an agent doing cross-platform
work that needs to build/test on Windows, or a Linux-first session that must validate macOS
behavior). This spec defines **session-leadership migration**: the session's authoritative
("leader") execution is handed off from the current executor to a target executor, with the
session's recorded history and version-controlled filesystem state carried across, and the
agent continuing transparently on the new machine.

The agent triggers this with a new command, `ah agent command switch-os <os>`, in a new
`ah agent command` namespace reserved for **commands an agent invokes during its own session**.

**There is exactly one path: launch a fresh agent to continue the session on the target
executor.** A leader is always a running agent; there is no separate "promote a follower"
path (a follower is a synced filesystem mirror, not an agent). The only optimization is that
the working-tree materialization step of that one path is **content-addressed**: when the
target machine _already holds_ the session's fenced snapshot — for example because it was a
synced fleet follower and the previous leader flushed its final snapshot during teardown — the
costly transfer is **skipped as a cache hit**, not performed. "Snapshot already here" is thus
an optimization _inside_ the normal continuation path, never a different path.

Migration is built entirely on the [`Session`](Session-Lifecycle.md) abstraction (the session
survives a change of backing executor) and on primitives that already exist and are tested:
durable executor leases, the AHR flush/append/ack pipeline, the version-controlled
workspace-delta transfer, and the **content-addressed snapshot store** whose import already
skips content present locally and verifies what it fetches. This spec mandates **reusing**
those (see [Implementation Reuse](#implementation-reuse-dry)) rather than adding a parallel
sync mechanism. It is an **alternative to, and complement of**, the multi-OS fleet design
([`Multi-OS-Testing.md`](Multi-OS-Testing.md)): the fleet runs a fixed leader plus mirrored
followers simultaneously, whereas migration _moves the single leader_ from one OS to another.

## Goals

- Let an agent move its own session to a target-OS executor mid-session with a single command.
- Preserve the session's recorded history (flush AHR to the server before handoff) and its
  version-controlled working-tree state (transfer the VCS delta to the new executor).
- Continue the session on the new executor via the standard executor-management and
  [`Session`](Session-Lifecycle.md) continuation paths — no bespoke restart logic, one path.
- Make the working-tree materialization a **content-addressed cache hit** when the target
  already holds the fenced snapshot, so a target that was a synced follower needs little or no
  transfer — reusing the existing content-addressed snapshot identity and presence-skip, with
  verified import providing cryptographic certainty (no new digest mechanism).
- Keep the implementation **DRY**: reuse the existing cross-machine snapshot/delta sync code
  and its tests; the only genuinely new code is the `switch-os` orchestration and a
  synchronous AHR flush trigger.
- Introduce the `ah agent command` namespace for agent-invoked, in-session commands.

## Non-Goals

- Simultaneous multi-OS execution (leader + followers running together) — see
  [`Multi-OS-Testing.md`](Multi-OS-Testing.md).
- Migrating non-version-controlled filesystem state (build outputs, caches, untracked scratch
  files outside the delta scope) — only VCS-tracked state is carried.
- Org/data migration between deployments — see the cells/HA migration in
  [`Durable-Execution-State-and-HA.md`](Durable-Execution-State-and-HA.md), which is unrelated.

## The `ah agent command` Namespace

`ah agent command <subcommand>` groups commands that an **agent invokes during its own
session** (as opposed to operator/launcher commands). It sits alongside the existing in-session
agent subgroups (e.g. `ah agent fs snapshot`, the `ah agent followers …` run-everywhere
group). Commands in this namespace assume an active session context (they resolve the current
session id and executor from the environment the agent runs in).

The first command is `switch-os`; the namespace is the home for future agent-driven session
control verbs.

### `ah agent command switch-os`

```
ah agent command switch-os <os> [--executor <executor-id>] [--allow-account-switch]
```

- `<os>` — the target operating system for the session's new leader executor (e.g. `linux`,
  `macos`, `windows`), using the `OperatingSystem` vocabulary from the multi-OS domain types.
- `--executor <executor-id>` — optional. Pin the migration to a **specific** target executor
  machine instead of letting the server choose one. When omitted, the server selects/provisions
  an appropriate target-OS executor.
- `--allow-account-switch` ✓ — optional. Authorize selecting a policy-permitted alternate
  account on the target executor if the session's `associated_account` is `HostBound` or
  unavailable on the target executor (emitting `SessionAccountSwitched(reason = "executor_migration")`
  and accepting a cold prompt-cache rebuild on the target). Without this flag, migration fails
  closed before step 3 if the target executor cannot materialize `associated_account`.

**Executor target policy.** The server always provisions/selects a target-OS executor and
launches a fresh agent there — there is no promotion tier. `--executor <id>` pins a specific
machine; otherwise the server selects or provisions one. As a **placement optimization**, the
server may prefer a host that already holds the session's fenced snapshot (such as a synced
fleet follower's host), because launching the new leader there makes the working-tree
materialization a content-addressed cache hit (see
[Content-Addressed Snapshot Identity](#content-addressed-snapshot-identity-and-presence-skip)).
Whether or not such a host is chosen, correctness is identical — the materialization
transfers exactly the content the target is missing and verifies it; placement only changes
how much is missing.

## Migration Flow

The command orchestrates existing primitives in sequence. The agent process is the caller;
the server performs the executor management.

1. **Flush AHR to the server (block until acked).** The local recorder/uploader force-drains
   the event spool to `POST /api/v1/sessions/{id}/recording/append` and the command **blocks
   until the server's `acknowledged_seq` covers all frames** (then it finalizes the source's
   recording segment, `recording/finalize` with `end: "segment"`; the target opens the session's
   next segment under the same id, [Auto-Daemonization.md § AHR streaming upstream](Auto-Daemonization.md#ahr-streaming-upstream)). This
   guarantees the server holds the session's complete history before any handoff. (The
   append/ack/finalize pipeline and resumable uploader exist; the synchronous
   flush-and-block-until-acked trigger is the new piece.) At this **migration fence** the
   leader's migration-scope filesystem state is captured as a **content-addressed snapshot**
   and published to the server's snapshot store, so it is identified by its existing
   content-addressed [snapshot identity](#content-addressed-snapshot-identity-and-presence-skip)
   and any other machine can recognize whether it already holds it. ✓ The flushed recording
   also carries the session's account handoff (its account and provider, effective allowed
   providers and accounts, and exposure record), so the handoff travels in the same data
   package as the history (FM2 Spec Changes record 20, approved 2026-12-04 by ZK;
   [Persistent-Agents.md](Persistent-Agents.md#seeding-a-session)).
2. **Request the switch.** The agent tells the server it wants to migrate (target `<os>`,
   optional pinned executor). The server validates entitlement/policy, selects the target per
   the [Executor target policy](#ah-agent-command-switch-os), and prepares the handoff.
3. **Server confirms; local agent exits.** The server's confirmation bumps the session's
   **execution epoch** and marks the source lease desired-terminated
   ([`Task-Resource-Management.md` §8.2](Task-Resource-Management.md#8-actor-liveness-fencing-and-split-brain-safe-restart)),
   so from then on every AH sink rejects the source's effects whether or not it exits. The
   **local agent instance then exits cleanly** (the local session transitions to `Dormant` per
   [`Session-Lifecycle.md`](Session-Lifecycle.md); its history is durable). A source that
   crashes or is partitioned after the confirmation is fenced the same way.
4. **Provision/select the target executor.** Via the **standard executor-management
   protocols** (durable instance leases + the provisioning orchestrator), provision or select a
   target-OS executor — the `--executor` machine, or one the server picks (preferring a host
   that already holds the fenced snapshot; see the target policy).
5. **Materialize the working tree (VCS-only) — content-addressed.** The session's base commit
   is clean-cloned and the fenced snapshot's version-controlled state (committed / staged /
   unstaged / optionally untracked layers) is materialized via the existing content-addressed
   import + delta-transfer path. Content the target **already holds is a cache hit and is not
   transferred** (`has_blob`); only missing content is fetched, and **everything fetched is
   verified** against its content hash. When the target already holds the whole snapshot (it
   was a synced follower's host), this step is effectively a no-op. Files outside version
   control are not carried.
6. **Continue the session (preserving `associated_account` and repository LLM policy)** ✓
   (Serves: [`RAR-AREQ6`](Credentials-Management.md#authoritative-requirements);
   Milestone: [`RAR4`](../milestones/2026-10-15-Repository-Account-Routing-and-Session-Affinity.milestones.org)).
   The server resumes the session on the target executor through the
   [`Session`](Session-Lifecycle.md) continuation path (restore + regenerate session file +
   launch with the agent's resume flag). Crucially, the target executor resolves and binds the
   session's persisted `associated_account` using the credential portability model in
   [`Credential-Automation.md`](Credential-Automation.md) (transferring the `Migratable`
   `SessionBundle` / `LongLivedIssuedToken` from the shared credential vault or activating the
   target executor's own provisioned token lineage for `associated_account`, so both executors
   do not concurrently race a single refresh-token rotation) and carries forward the session's
   effective repository LLM policy ($\text{GovernedRepos}(S)$ →
   `allowed_providers` $\cap$ `allowed_accounts`). This ensures the migrated agent continues on
   the exact same LLM account and preserves the provider's per-account prompt cache
   ([Credentials Management → Session-to-Account Affinity and Persistence](Credentials-Management.md#session-to-account-affinity-and-persistence-)).
   If the target executor lacks credentials for `associated_account` (or the credential is
   `HostBound`), placement/handoff either provisions/syncs the account from the vault before
   step 3 confirms or refuses the migration before step 3 unless `--allow-account-switch` was
   explicitly passed. The target launches under the bumped epoch and resumes from the fenced
   snapshot, which is what [`Task-Resource-Management.md` §8.6](Task-Resource-Management.md#8-actor-liveness-fencing-and-split-brain-safe-restart)
   (b) requires of a replacement whose predecessor's substrate is not yet confirmed gone; the
   source substrate is torn down and confirmed gone through the operations ledger (§8.3), and
   the source's writes after the fence are discarded, not merged (§8.4). The new process is
   the session's new live handle.

   _Implementation (`RAR4`):_ before confirming, `SwitchOsOrchestrator` reads the session's
   durable affinity into a `SwitchOsAccountHandoff` (`associated_account`,
   `associated_provider`, `effective_allowed_*`, `history_exposed_repositories`), asks the
   `TargetAccountPortability` seam how each account reaches the target
   (`RegistryAccountPortability` by default: `StaticKey` / `LongLivedIssuedToken` are
   vault-synced, a `RotatingToken` continues only through the pinned target executor's own
   enrolled lineage, a browser session is `HostBound` until its DBSC gate verified it
   `Migratable`) and runs `ah_rest_api_contract::plan_switch_os_account`. A `HostBound`
   account without `--allow-account-switch` is a `409` at step 2; with it, the first
   permitted alternate the target can materialize is bound on the session row and recorded as
   `SessionAccountSwitched(reason = "executor_migration")`. The target lease's attributes
   and the `SessionLeadershipMigrated` event name the bound account, and the continuation's
   `ah agent start` re-binds it from the session row. ✓ Under FM2 Spec Changes record 20
   (approved 2026-12-04 by ZK), the handoff is the one the flushed recording carries (step 1), not
   one read from the session row; the session-to-account pin it names survives the move as a
   performance optimisation, and if a rotation later breaks it, the exposure record decides
   which accounts may take the session over; a seed from the session takes the same handoff from the
   recording it imports, so no REST read of the handoff exists
   ([Persistent-Agents.md](Persistent-Agents.md#seeding-a-session), "A seeded parent's
   history exposure").
   A session whose flushed recording carries no account handoff (one written before the
   recording carried it) is refused at step 2, before anything is provisioned, with an error
   that says the recording carries no account handoff; the handoff is not taken from the
   session row instead (FM2 Spec Changes record 22, approved 2026-12-05 by ZK).

7. **Emit a handoff event.** A session-leadership-migration event is recorded (source executor,
   target executor + OS, the flushed sequence high-water-mark, and the preserved
   `associated_account`) so the UI and analytics can show the handoff and the session graph
   remains coherent across the OS boundary.

If any step before the local exit (1–3) fails, the session stays on the current executor and
the command reports the failure; the agent continues unaffected. After the server confirms
(step 3+), recovery is the server's responsibility via the standard lease/continuation paths.

### Notification feed and registration (amendment from fleet monitoring)

The hub keeps a per-session notification feed and an attention level that the fleet monitor
([`Fleet-Monitoring.md`](Fleet-Monitoring.md) § Events and § Architecture) reads. A session id
is registered with the hub by exactly one daemon at a time (the **current registrant**, which
holds the event **epoch**), and the hub rejects any other registration of an existing session
id. Migration is the one authenticated exception, and it is wired into the flow above as follows:

- **Step 1 (drain).** Beside the AHR flush, the daemon's notification **outbox drains to the
  hub and blocks until acknowledged**, so the hub holds every event and attention level the
  old executor produced before the handoff.
- **Step 2 (mark).** When the requesting principal asks for the switch, the server marks a
  **pending migration** of the session. The mark is what authorizes the target's registration.
- **Step 3 (supersede).** When the local agent exits, the hub **supersedes** the old
  registrant: it sends it `superseded`, and the old daemon stops registering and relaying for
  that session. The old registrant's late events are informational and never make the session
  actionable.
- **Step 6 (register is the move).** The target daemon's registration of the session id,
  presented with the pending-migration mark, **is** the move. It takes an epoch above the
  highest the hub has accepted, so question and option ids of the old epoch stay recognizable
  as old.
- **Queues and journals.** The old executor's notification queue and attention/executor
  journal stay there as history; the target starts its own journal under the new epoch. The
  old epoch's unsent events are still accepted from the registrant that held it.
- **Term.** The hub-side action is called _supersede_, so it does not collide with the
  migration **fence** of step 1, which means the filesystem snapshot fence only.

Known gap: supersession at step 3 and registration at step 6 are not atomic, so a failure
between them (for example, no target could be provisioned) leaves no current registrant until
the server's recovery path re-registers the session
([`Fleet-Monitoring.md`](Fleet-Monitoring.md) § Known issues after review round 10, item 4
records the suggested fix: supersede together with the target's registration, or give the old
registrant a migration-abort re-registration).

## Content-Addressed Snapshot Identity and Presence-Skip

The "snapshot already here ⇒ skip the transfer" optimization needs a **cryptographically
strong, deterministic identity for a snapshot**, so a target machine can decide "I already
hold this" with certainty, and so anything it does fetch can be verified. **This already
exists and is reused as-is** — the migration does not introduce a new digest:

- **Snapshot identity** — the content-addressed snapshot store derives a deterministic
  **BLAKE3 canonical Merkle root** over a snapshot's content and exposes it as a stable,
  cross-machine identifier (`SnapshotId` / `AgentHarborFsSnapshotIdentifier`, wire form
  `ah1s:b3:<root>`). Two snapshots are provably equal iff their identities match; this is the
  same machinery used today for cross-machine snapshot/branch sharing.
- **Presence-skip** — the import path checks the local content-addressed store first
  (`BlobStore::has_blob`): content already present is a **local hit** and is not fetched;
  only missing content is fetched, and **everything fetched is verified** against its hash
  before use. When the target already holds the whole snapshot, the import is a no-op.
- **Cryptographic certainty** comes from this content addressing + verified import: a target
  is only ever continued on content that hashes to the expected snapshot identity. There is
  no heuristic "the fleet was probably in sync" — equality is by construction.
- **Fence** — the migration fence (step 1) is the quiesced point at which the leader's
  snapshot is captured/published; it builds on the multi-OS fleet's existing filesystem-fence
  concept ([`Multi-OS-Testing.md`](Multi-OS-Testing.md)). The fleet's continuous follower sync
  is exactly what makes a follower's host _already hold_ the fenced snapshot, so the import is
  a cache hit — but correctness never depends on that being true.

This is why "snapshot already here" is just an optimization inside the one continuation path:
the same content-addressed import runs every time; on a synced follower's host it simply finds
everything already present.

## Reused Primitives

| Step                              | Reused primitive                                                                                                                                                                                             |
| --------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Flush AHR                         | event spool → `POST /recording/append` → ack → segment `finalize`; resumable uploader (`ah-daemon`)                                                                                                          |
| Provision target                  | durable instance leases + the provisioning orchestrator (`instance_leases`, `executor_orchestrator`)                                                                                                         |
| Snapshot identity & presence-skip | content-addressed snapshot store: BLAKE3 canonical Merkle `SnapshotId` / `AgentHarborFsSnapshotIdentifier`, `BlobStore::has_blob`, verified import/prefetch (`agentharborfs-cas`, `agentharborfs_snapshots`) |
| Working-tree transfer             | VCS workspace-delta compute/apply + `POST /api/v1/delta/apply`; clean-clone materialization (`ah-starting-point`)                                                                                            |
| Fleet fence & follower flush      | leader fence + Mutagen flush (`ah-fleet-orchestrator` leader/followers)                                                                                                                                      |
| Continue session                  | [`Session`](Session-Lifecycle.md) resume (`SessionForker` + per-agent resume flags)                                                                                                                          |

## Implementation Reuse (DRY)

`switch-os` must compose the existing cross-machine sync machinery, **not** add a parallel
copy. A codebase review identified the canonical seams and tests to reuse:

- **Content-addressed snapshot identity & presence-skip** — `agentharborfs-cas` (`Snapshot::canonical_merkle_root`,
  `SnapshotId`, `BlobStore::has_blob`, verified-fetch) and the import service in
  `ah-rest-server`'s `agentharborfs_snapshots` (`fetch_verified_blob`'s local-hit-then-fetch,
  `prefetch`'s `already_local_blobs`). This is the literal "already present ⇒ no transfer"
  behavior; the fast case must resolve to the **same** `has_blob` path, not a new one.
- **VCS working-tree transfer** — `ah-workspace-delta` (`compute_workspace_delta` /
  `apply_delta` / `apply_delta_remote`) and the server `/api/v1/delta/apply` handler, with the
  cross-OS dirty-mode gate (`is_dirty_mode_compatible`). Use this single delta path; do not
  introduce a third sync mechanism.
- **Clean-clone materialization** — `ah-starting-point` (`create_clean_clone` + workspace prep).
- **Fence & follower flush** — `ah-fleet-orchestrator` leader/followers (`fs_snapshot_and_sync`,
  Mutagen flush, the fenced snapshot ref).
- **AHR flush & session continuation** — recorder append/ack/finalize + the
  [`Session`](Session-Lifecycle.md) resume path.

**Existing tests to extend rather than duplicate:** the AgentHarborFS import suite
(`e2e_agentharborfs_import_lazy_fetch`, `e2e_agentharborfs_import_prefetch` — already-present ⇒ zero
fetches, `e2e_agentharborfs_import_tamper_detection`), the AHR materialization tests
(`e2e_ahr_export_import_materializes_native_git_repo`,
`e2e_agentharborfs_import_full_ahr_materialization`), the cross-env delta tests
(`e2e_starting_points_cross_env_workflow`, `remote_delta_application`), the deterministic
Merkle test (`test_snapshot_merkle_deterministic`), and the fleet sync test
(`integration_multi_os_sync_mutagen_marks_slow_follower_lagging`).

**Genuinely new code** is small: the `switch-os` orchestration (the `ah agent command`
surface + the handoff sequencing) and the **synchronous AHR flush-and-block-until-acked**
trigger. Everything else is reuse.

A fork into a new devcontainer syncs its workspace through the same fence capture
and `WorkingTreeMaterializer`
([Devcontainer-Forking.md](Devcontainer-Forking.md)). Any change to this path
keeps both callers.

## Relationship to the Multi-OS Fleet

[`Multi-OS-Testing.md`](Multi-OS-Testing.md) keeps a fixed **leader** plus mirrored
**followers** running _at the same time_ for run-everywhere testing. Session-leadership
migration instead **moves the single leader** to a new OS/executor and retires the old one.
They compose: a session may use the fleet for simultaneous cross-OS testing and _also_
migrate its leader when the bulk of work should move to another OS. The two share the
multi-OS `OperatingSystem` vocabulary, the per-OS workspace handling, and the filesystem
**fence**. The fleet is where the content-addressed presence-skip pays off most: a follower
the fleet has been keeping in sync will usually have its host already holding the fenced
snapshot, so launching the new leader there makes the working-tree materialization a cache
hit. The fleet's continuous sync makes the hit _likely_; content addressing + verified import
make relying on it _safe_.

## Relationship to Other Specs

- [`Session-Lifecycle.md`](Session-Lifecycle.md) — the abstraction that lets the session
  survive the executor change; migration is a `Dormant` → resume on a new executor.
- [`Durable-Execution-State-and-HA.md`](Durable-Execution-State-and-HA.md) — the lease /
  provisioning / ack pipeline reused here (and the distinct org/data migration that this is
  _not_).
- [`CLI.md`](CLI.md) — the `ah agent command` namespace and `switch-os` command surface.
- [`Multi-OS-Testing.md`](Multi-OS-Testing.md) — the complementary leader/followers fleet.
- [`Devcontainer-Forking.md`](Devcontainer-Forking.md): a fork into a new
  devcontainer, whose workspace is synced by steps 1 and 5 of this migration.
