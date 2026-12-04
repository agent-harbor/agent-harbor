<!-- cspell:disable -->

# Report: batch r2bah-b14 (agent-harbor), 2026-11-29

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no spec edit) · STAGE F DONE

## Input

`candidates.json` had an empty `file_first` and an empty `deferred` list (as in r2bah-b10), although the four answers hold about 65 findings: 2 CRITICAL and about 63 HIGH. I took the two CRITICAL findings, then HIGH findings round-robin by the finder's rank across the four clusters. They are in `candidates-derived.json`, with the verbatim text. **The other ~55 findings are in no ledger; the manager should re-extract them** (friction note 1).

## Where things went

- All ten findings cite agent-harbor `specs/`. agent-harbor is INTERNAL (`gh repo view`: not public; viewer permission ADMIN). Its tracker is its own `issues/` on `agents`, as in the precedent and r2bah-b1/b10. Nothing went to a public repository.
- I cloned it fresh with full history (`git clone --filter=blob:none -b agents`; `is-shallow-repository` = false) at tip `1281895a2`, and prefetched the `issues/` blobs with `git backfill --sparse`. Each checker had its own worktree (`work/chk1`, `work/chk2`, detached at `1281895a2`), and both were removed afterwards. The checkers saw only their findings' text.
- **Bound:** at the start, agent-harbor held 11 `provisional` records, more than the bound of 10. So nothing was filed provisional; only findings demonstrated by a comparison were filed (`open`).
- Pushed once, by fast-forward `1281895a2..545431b03` on `agents` (`git ls-remote` confirms `545431b03`). `repro hooks ensure --vcs .` installed the hooks after the commit, so the commit ran no pre-commit hook (friction note 5). The `repro check` pre-push gate passed (`repro check: OK`, with one advisory lock-coherence note about `../reprobuild-packages`). Nothing used `--no-verify`.

## Counts

|                                                           |                                                                                                                                                        |
| --------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Findings checked (independent checker each)               | 10                                                                                                                                                     |
| Hold as written                                           | 4 (F2, F5, F7, F10) + F9, a duplicate                                                                                                                  |
| Hold in part                                              | 5 (F1, F3, F4, F6, F8)                                                                                                                                 |
| Of those, below the bar                                   | 1 (F6)                                                                                                                                                 |
| Rejected                                                  | 0                                                                                                                                                      |
| Duplicates                                                | 1 (F9 = the ah-b4 provisional record on scheduled-task concurrency admission)                                                                          |
| Precision (held in full or in part ÷ checked)             | 10/10 = 1.00. Held as written: 5/10 = 0.50. Held and above the bar: 9/10 = 0.90                                                                        |
| Severity                                                  | Neither CRITICAL finding kept its rating (F1 high, F2 high). Of the HIGH findings, F5 and F7 stayed high; F3, F4, F8, F9 and F10 became medium; F6 low |
| Filed as provisional                                      | 0 (bound reached)                                                                                                                                      |
| Filed `open` (demonstrated before filing) / moved to open | 4 (F7, F3, F5 `open (awaiting decision)`; F10 `open`)                                                                                                  |
| Specs changed                                             | 0                                                                                                                                                      |
| Plans filed                                               | 0 (the four records are the gap records)                                                                                                               |
| Waiting in the ledger (`ledger-waiting.json`)             | 4 (F1, F2, F4, F8)                                                                                                                                     |

## Per finding

| #   | Finding (short)                                                          | Verdict                                                                                                                                                                                                                                                                                                                                                                                                                                                                | Outcome                                            |
| --- | ------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------- |
| F1  | Hosted PostgreSQL lineage reset discards the live control-plane database | holds in part (design, high). What holds: a hosted PostgreSQL flatten renames the live database aside and serves from an empty one, losing leases, operations and commands of live resources. DBISO-AREQ17's rationale "a break costs no session history" holds only for SQLite. Overstated: an operator decision of 2026-10-25 puts PostgreSQL import out of scope, the old database is kept (not destroyed), and unknown cloud resources are quarantined, not reaped | ledger; **operator decision** (it touches an areq) |
| F2  | A tenant's OTel export settings can name a host secret                   | holds (gap, high). The org, team, workspace and repository DB layers are "trusted" for `headers_env` / `*_env` / `*_file`, and validation checks syntax only. Wider than claimed: the campaign-span exporter resolves names through `server_secrets::var`, which also returns secrets removed from the server's environment. Needs write access to a DB layer on a host that serves several trust domains                                                              | ledger (needs the two-organization test)           |
| F3  | The first-release CAS version is reused as the executor's fencing epoch  | holds in part (contradiction, medium). § 4 states the CAS rule three ways ("a row `version` (or the `shard_epoch`)", "the CAS version _is_ the epoch"); with org-wide shards the stale rejection follows. The code does neither: per-session shards, `shard_epoch: 1`, `cas_bump_epoch` only in a test (spec lags code)                                                                                                                                                | filed `open (awaiting decision)`                   |
| F4  | The hard cap does not bound concurrent in-flight spend                   | holds in part (gap, medium). Proxy admission checks committed spend, and interactive, root, ask and Manager turns reserve nothing, so the overshoot grows with concurrency and is neither stated nor bounded. Overstated: the spec defines the cap as a turn-boundary breaker and names last-turn and cross-daemon overshoot                                                                                                                                           | ledger                                             |
| F5  | Scheduled-task authorization is not enforced                             | holds (gap, high). "Role-based authorization (`scheduled_task.admin` ..., `scheduled_task.read` ...) is not enforced yet"; neither name occurs anywhere else in `specs/` or `crates/`; the handlers and Manager tools check the tenant only. Narrowed: the Manager tools are called by the Manager, not by users                                                                                                                                                       | filed `open (awaiting decision)`                   |
| F6  | Admission does not refuse a project launch with no closure               | holds in part, below the bar (gap, low). Only a wording gap: § Admission requires the closure in the grant, and the code refuses with `ClosureUnavailable` (`crates/ah-execution-profiles/src/admission.rs`). The finder's scenario cannot happen                                                                                                                                                                                                                      | not filed; proposed amendment below                |
| F7  | Migration finalizes a recording the resumed session still appends to     | holds (contradiction, high). `switch-os` finalizes; the continuation keeps the session row; "A finalized recording is complete, and the server takes no more of it"; reopen is for imports only; the server answers `409 "session finalized"`                                                                                                                                                                                                                          | filed `open (awaiting decision)`                   |
| F8  | A possibly billed attempt has no durable unresolved state                | holds in part (gap, medium). A turn sent upstream but never settled (crash, disconnect, no usage frame, failed ledger write) is never counted, so caps under-count. Overstated: ignoring a duplicate `(session_id, request_id)` is a stated choice, and a retry gets a new request id                                                                                                                                                                                  | ledger                                             |
| F9  | Forbid/Replace concurrency decision is not atomic                        | holds (gap, medium). **Duplicate** of `issues/2026-11-29-concurrency-admission-of-a-scheduled-task-is-check-then-insert-...` (ah-b4, provisional)                                                                                                                                                                                                                                                                                                                      | evidence added to that record                      |
| F10 | The `.ah-workspace` `repos` list is not enforced                         | holds (filed as divergence, medium). `Workspaces.md`: "When set, only these are used". `enumerate_repos` never reads it; the repository LLM policy, session git and `ah workspace` listing inherit that; only the repository fetcher filters                                                                                                                                                                                                                           | filed `open`                                       |

Every verdict, with the checker's verbatim quotes, commands and output, is in `checks.json` (and `checks/F*.json`).

## Records (agent-harbor `agents`, pushed in `545431b03`)

- `issues/2026-11-29-switch-os-finalizes-the-recording-of-a-session-that-continues-under-the-same-id-so-the-server-refuses-every-event-after-the-handoff.org` (F7, `open (awaiting decision)`)
- `issues/2026-11-29-the-first-hosted-release-makes-one-shards-epoch-both-the-cas-version-of-every-mutation-and-the-executors-fencing-epoch.org` (F3, `open (awaiting decision)`)
- `issues/2026-11-29-scheduled-task-endpoints-check-only-the-tenant-so-any-member-of-an-organization-can-change-trigger-or-delete-another-teams-schedules.org` (F5, `open (awaiting decision)`)
- `issues/2026-11-29-enumerate-repos-ignores-the-repos-list-of-ah-workspace-so-listing-session-git-and-repository-llm-policy-see-repositories-the-workspace-excludes.org` (F10, `open`)
- evidence paragraph added to `issues/2026-11-29-concurrency-admission-of-a-scheduled-task-is-check-then-insert-so-a-trigger-racing-a-fire-admits-two-runs-under-forbid.org` (F9)

The four new records pass `ah lint` (0.6.17-dev). The F9 record fails lint only on its existing `:status: provisional`, which the installed `ah` does not accept yet (friction note 6).

## Spec changes

None. Gap records per spec commit: not applicable. Why none:

- F7, F3, F5 need the owner's choice (each record has a `* Decision needed` with a proposed answer). Writing either answer into the spec would make that decision.
- F10: `Workspaces.md` already describes the ideal design; only the code diverges. The record is the gap record.

## Proposed amendments (not made)

- **F7, `specs/Session-Leadership-Migration.md` § "Migration Flow", step 1:** the parenthetical "(The append/ack/finalize pipeline and resumable uploader exist; the synchronous flush-and-block-until-acked trigger is the new piece.)" is implementation history; `flush_and_block_until_acked` exists (`crates/ah-cli/src/agent/command.rs`). Remove it with the decision's edit of step 1 (the proposed decision also drops "(then `recording/finalize`)" there and in the reused-primitives row).
- **F3, `specs/Durable-Execution-State-and-HA.md` § 4 (DRY):** the CAS rule is stated in the first-release bullet, the deployment-mode matrix and the first-release status note, and again in `milestones/Durable-Execution-State-and-HA.milestones.org`. After the decision, keep it once and point to it; drop "not yet on the live REST request path" and "implemented + tested, not on the live REST path" (status, not design).
- **F5, `specs/Scheduled-Tasks.md` § "REST API surface":** replace "is not enforced yet" with the decided rule; § "Manager-Agent tool surface" points to it.
- **F10, `specs/Workspace-Repositories.md` § "Current State":** the `.ah-workspace` row says `enumerate_repos` ignores the filter. That is true, but the repository fetcher applies it. The row (an as-built record, which a design spec should not hold) changes with the fix.
- **F6, `specs/Execution-Profiles.md` § "Admission":** name the refusal (`422 admission_refused`, `closure-unavailable`) for a project-selecting launch whose closure cannot be planned, as the code does (`crates/ah-execution-profiles/src/admission.rs`); below the bar, for the document's owner.
- **F8 (DRY between plan and spec):** the settle-skip rules (status ≥ 400, no usage) are written only in `milestones/2026-10-22-Spend-Circuit-Breakers.milestones.org` and code, not in `specs/Spend-Circuit-Breakers.md`.
- **F4/F8, `specs/Spend-Circuit-Breakers.md` § "Database Tables", hosted posture:** "No hosted serving path reads or writes them yet" is interim wording.

## What only a live run or an operator decision can settle

- **Decisions:** F7 (does a migration finalize the recording, or do recordings get segments?); F3 (what the executor fences on vs. what a mutation CASes); F5 (which team role or grant gates each scheduled-task operation); F1 (whether hosted PostgreSQL flattens are refused or get a data-preserving cutover; this touches DBISO-AREQ17's rationale, so only the developer may change it). Also the 11 provisional records already over the bound, and the unnamed limit on records awaiting decision (12 now; friction note 4).
- **Live runs (tests in each record's `* Confirmation` or `ledger-waiting.json`):** F2 (two organizations, a canary secret in the executor environment, a test collector; an exploit, keep it private); F4 (K concurrent proxy turns at $99/$100); F8 (upstream stream closed before the usage frame); F7 (append after `switch-os` → `409`); F5 (viewer/cross-team mutations; an exploit, keep it private); F9 (the barrier race of the existing record).

## Other observations

- No `ah ask`, no browser review, no build or test run.
- Six friction notes are in `friction-notes-r2bah-b14.md`: the empty candidates (again); the bound exceeded at the start (third batch in a row); round-1 ledgers are not visible to round 2; no number for the awaiting-decision bound; hooks are installed only after the first commit in a fresh clone; the installed `ah lint` still rejects `provisional`.
