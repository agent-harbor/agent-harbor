# New questions (confirm-re064, 2026-11-30)

Findings that hold, whose report says the ideal design needs an operator decision, and that no entry in
`questions/index.tsv` covers yet. Each is referenced from `resolutions.json` as `new:<n>`.

## new:1 Does a reprobuild self-pin bind the engine's bytes, or only its name, version and platform?

- Project: reprobuild-pm (record `issues/2026-11-29-the-self-pin-store-hash-is-documented-as-the-engines-integrity-but-hashes-only-name-version-and-platform.md`, status `open (awaiting an owner decision)`, filed `3278b082`).
- Finding: x3rbx F04, cluster `cov-reprobuild-misc`, "pinning a version without the launcher and installing versions into the store version equality bypasses content identity".

**Question.** The user guide says a self-pin's `store_hash` "is also its integrity", but `solvedPackageStoreHash` hashes only name, version and platform, and the hand-over compares version strings. Should the pin bind the engine's bytes (and the code change), or is it a version identity (and the guide changes)?

**Options** (from the record's "Decision needed"):

1. **Bytes.** The guide stands. `store_hash`/`integrity` become digests over the realized tree, and the hand-over compares the running image with them. Changes `repro_lock`, the hand-over, `repro self which`, the launcher and every existing lock.
2. **Version identity.** The code stands. The guide stops calling `store_hash` an integrity and says what a pin does and does not guarantee; M5 decision 3 covers the whole behaviour.

**Report** (`reports/x3rbx/report.md`, "Only a live run or an operator decision can settle"):

> **F04 decision:** does a self-pin bind engine bytes (change the lock, hand-over and `self which`) or only name+version+platform (change the guide)? The record states both answers.

## new:2 How does an approved `generation.stage` bind the bytes the user reviewed?

- Project: reprobuild-pm (record `issues/2026-11-29-an-approved-generation-stage-builds-whatever-the-workspace-holds-when-it-runs-not-the-bytes-the-user-reviewed.md`, status `confirmed`, filed `0bd8ee07`); spec `spec/ReproOS-Agent-Integration-Protocol.md`.
- Finding: y3rb15 #1, cluster `cov-reprobuild-specs-spec-s7` (CRITICAL as reviewed; DESIGN High as checked).

**Question.** An approved `generation.stage` builds whatever the workspace holds when it executes, so an edit after approval is staged under the approval. Should the host stage an immutable snapshot taken at submission, or keep staging the workspace and refuse writes to it while a stage plan is pending?

**Options:**

1. **Snapshot at submission.** The host records the source-tree digest and build output when the plan is submitted; evidence names that snapshot; execution stages exactly those bytes, and a later write gives `approval-plan-mismatch`.
2. **Write lock while pending.** The workspace stays the stage target, and the host refuses writes to it from submission until the plan executes or is withdrawn.

In both, the consent surface distinguishes missing or failed evidence from passing evidence (record § Expected).

**Report** (`reports/y3rb15/report.md`, "Proposed amendments (not made: not confident they are the owner's ideal design)"):

> **1.** `generation.stage` should stage an immutable snapshot, bound to its evidence. This is a design choice: a snapshot at submission, or a write lock while the plan is pending. The proposal is in the record.

## new:3 Which executors may a federated session search reach, and how does a shared executor attribute native stores to owners?

- Project: agent-harbor (record `issues/2026-11-29-federated-search-fans-a-query-out-to-every-connected-executor-with-no-requester-or-scope-while-executors-can-serve-several-teams.org`, status `open`, filed `e19cdd613`); specs `specs/Federated-Session-Search.md` §3.3, `specs/Remote-Mode.md`.
- Finding: y4ah8 F1, cluster `session-import-search-archive`.

**Question.** Federated search fans a query out to every connected executor with no requester or scope, while the server tier is tenant-scoped and an executor can serve several teams. Which executors may the search address, and what does a pool or managed executor (whose native stores are not tied to one owner) search on a caller's behalf?

**Options:**

1. **Scoped fan-out, unattributable stores not searched** (the record's proposal). Fan out only to executors of the caller's tenant, and to an owner-scoped executor only for its owner or a team it is shared with (`Executor-Enrollment.md` §2.4); the request carries the server-issued scope and the executor re-checks it; a store the executor cannot attribute to that scope is not searched remotely.
2. **Scoped fan-out, pool and managed executors excluded.** As option 1, but federated search reaches only owner-scoped (self-enrolled) executors.
3. **Scoped fan-out with a per-executor attribution rule** that the operator defines for pool and managed executors (e.g. per-OS-user stores mapped to enrolled principals).

**Report** (`reports/y4ah8/report.md`, "Proposed amendments (not made)"):

> **F1, `Federated-Session-Search.md` §3.3 item 2 and `Remote-Mode.md`.** Fan out only to executors the caller may address ... Not made: how a pool or managed executor attributes native stores to owners is a design choice, not derivable from existing text. The gap record is the F1 issue.
