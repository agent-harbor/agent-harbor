<!-- cspell:disable -->

# Report, batch ahp-b3 (project agent-harbor\_\_platform)

Date: 2026-11-28. Clusters: platform-tenancy-isolation (I1–I5) and platform-third-party-web-integration (W1–W5). Every claim was checked at the head of `agents`: agent-harbor `63b049eee` and platform `e29902e`. The review snapshots (agent-harbor `d99fdcbdc6`, platform `f505866`) are what `dev` still points at, and every quote used in a record reads the same at both.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no spec edits, see below) · STAGE F DONE

## Counts

|                                         | n                                                                                                      |
| --------------------------------------- | ------------------------------------------------------------------------------------------------------ |
| Checked                                 | 10                                                                                                     |
| Holds                                   | 7 (I1, I5, W1, W2, W3, W4, W5). I1 holds as text but was not filed: it is a recorded operator decision |
| Holds in part                           | 1 (I3)                                                                                                 |
| Rejected (does not hold)                | 0                                                                                                      |
| Already specified or planned            | 2 (I2, I4)                                                                                             |
| Duplicates                              | 0                                                                                                      |
| Filed as provisional                    | 5 (I3, I5, W1, W3, W4)                                                                                 |
| Moved to open (confirmed by comparison) | 4 (I3, I5, W3, W4)                                                                                     |
| Still provisional                       | 1 (W1)                                                                                                 |
| Specs changed                           | 0                                                                                                      |
| Plans filed                             | 0                                                                                                      |
| Waiting in the ledger                   | 2 (W2, W5), in `ledger-waiting.json`                                                                   |

Precision: 8 of 10 held (holds plus holds in part), or 0.8. Counting only the findings that cleared the bar for an issue, it is 7 of 10 (0.7): I1 holds but does not clear it.

The checkers lowered the severity of every filed finding to `medium`. The finder had rated them HIGH.

## Why each unfiled finding was not filed

- **I1 (CRITICAL, hosted flatten resets populated state without importing it).** The text supports the claim, but the behaviour is a recorded decision. `specs/Database-Promotion-Gates.md` § "Open questions", item 3: "**Resolved 2026-10-25 (operator, accepted recommendation): no PostgreSQL fixtures or import.** ... no import from a renamed retired database; they are out of scope." The retired database is renamed, not dropped (`Local-State-Recovery.md` § "The lineage reset"). The finder's own Fix says this needs an owner decision. Under Spec-Driven-Development rule 6 it is a question for the operator (below), not an issue.
- **I2 (CRITICAL, the request principal has DML on the auth/identity tables).** This is already specified as work to do. `specs/Hosted-Tenant-Isolation.md` § "Enforcement gaps" begins "These are known and scheduled". `milestones/Hosted-Tenant-Isolation.milestones.org` M5 (Batch 14) has "Review the request login's DML on the 32 untenanted relations ... and on the platform auth/identity family ... Each gets a declared scope or a revoke." `Platform-Threat-Model.md` § 6 also says "that auth/identity family is not yet registered".
- **I4 (HIGH, an unregistered or permissive relation evades the boot checks and the guardrail).** This is also already specified, in the same gaps section (lines 611–612: "The guardrail checks that `ah_tenant_isolation` exists, not its expression."; "The product boot checks run in `ah-rest-server` only."). M5 has a deliverable for each part, among them "The guardrail also checks the =ah_tenant_isolation= expression, not only its presence".
- **W2 (AH identity is not bound to the partner account) and W5 (revocation has no cutoff for native leases).** Both hold and are gaps, and confirming either needs running software. The bound of 10 unconfirmed records for this project was reached (9 earlier provisional records in platform, plus W1). Full text and check results are in `ledger-waiting.json`.

## Records (all pushed, fast-forward, one attempt each)

| ID  | Tracker / branch        | File (`issues/`)                                                                                                                                   | Filed       | Opened      | Status      |
| --- | ----------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------- | ----------- | ----------- | ----------- |
| I3  | agent-harbor / `agents` | `2026-11-28-the-proposed-database-schema-drops-task-launch-params-and-every-migration-that-hosted-placement-and-the-promotion-gates-keep.org`      | `a93b0175d` | `095014213` | open        |
| I5  | agent-harbor / `agents` | `2026-11-28-acp-and-bearer-requests-take-the-acting-organization-from-the-jwt-claim-which-superseded-models-retires.org`                           | `a0e93f54e` | `44483b25c` | open        |
| W1  | platform / `agents`     | `2026-11-28-a-third-party-grant-records-no-acting-organization-or-access-epoch-so-nothing-rechecks-the-users-right-to-the-credential-it-spends.md` | `e34375c`   | —           | provisional |
| W3  | platform / `agents`     | `2026-11-28-a-transport-a-full-page-redirect-unloads-the-embed-key-that-redemption-requires-and-only-a-transport-b-return-may-restore-it.md`       | `cba399c`   | `f8baa1c`   | open        |
| W4  | platform / `agents`     | `2026-11-28-the-opener-less-completion-route-puts-the-re-broadcast-page-on-two-origins-and-broadcasts-to-a-third.md`                               | `f8ac5f9`   | `c40b9f2`   | open        |

Pushes: agent-harbor `63b049eee..44483b25c` and platform `e29902e..c40b9f2`.

Each open record has the comparison command and its literal output under `* Confirmation` / `## Confirmation`. W1's record carries a test plan instead: a Postgres integration test for removing a member from the organization while a grant names its shared credential.

Placement, following `precedent/`:

- Findings whose documents are all agent-harbor documents went to agent-harbor `issues/` as `.org` records.
- TPWI findings went to platform `issues/` as `.md` records in that tracker's table format.
- The agent-harbor records quote no platform spec. I5 was rebased onto agent-harbor's own `Superseded-Models.md` row 1 instead of the platform threat model the finder cited (see Notes).

`ah lint` passes on both agent-harbor records in their final, `open`, state. The intermediate `provisional` commits fail only because the installed `ah 0.6.17-dev` rejects the status `provisional` (friction note).

Gate:

- `repro check --mode pre-push` cannot run in a stand-alone clone: rc=2, "push target is not the manifest-agreed remote", missing sibling `reprobuild-llm-agent-packages`.
- No hook was installed in either fresh clone.
- Every commit is docs-only (`issues/` files), and nothing was bypassed (no `--no-verify`).

## Searches made (preflight and duplicates)

- I made fresh full-history clones (`--filter=blob:none`) of agent-harbor, platform and agent-harbor-pm. I have ADMIN access on all three.
- Live files: I grepped `issues/` at the tip of each tracker for the terms of each finding (`Proposed-Database-Schema`, `task_launch_params`, `Superseded-Models`, `org_id` claim, `tenant claim`, `resolve_jwt_caller`, `access_epoch`, `Transport A`, `BroadcastChannel`, `callback.agent-harbor`, `budget lease`, `resumption`, …).
- Resolved records: I read all 521 deleted agent-harbor records and 4 deleted platform records at their parent commits.
- No duplicate. Three resolved ACP records (2026-10-12, 2026-10-15 ×2) are about binding and membership, not about where the organization comes from.
- No milestone plans the five filed findings. The tenancy M5 plan is what defeats I2 and I4.

## Stage E: no specification was changed. Proposed amendments for the owners

The lifecycle allows a spec edit only for `open` findings. All four open findings involve a design choice that I am not confident to make, so I made none. Without a spec change there is no gap to plan, so no plan was filed.

1. **I3, `specs/Proposed-Database-Schema.md`.** Choose between two options.
   - (a) Rewrite "Key Changes", "Dropped Tables" and "Migration Strategy" against the implemented genesis: keep `task_launch_params`, which genesis creates at line 1511; and say that the schema evolves only by forward migrations, or by a flatten under `Database-Promotion-Gates.md`. This keeps the document as "the structural source" that `Organizations-and-Teams.md` § "Spec vocabulary migration" uses.
   - (b) Retire it with a `Superseded-Models.md` row and a banner, and repoint `docs/Security-Model.md`, `crates/ah-rest-server/src/config.rs` and `crates/ah-rest-server/tests/tenant_isolation.rs`.

   I did not make (a) because the proposal's `tasks` table absorbs the launch-parameter columns, so undoing the merge means re-specifying that table, which is more than an edit.

2. **I5, `Hosted-Tenant-Isolation.md` § "ACP tenant binding", `ACP.extensions.md` line 527, `Superseded-Models.md` row 1.** The owner has to choose the rule.
   - Either ACP and Bearer requests carry an explicit organization selection, revalidated against `org_members` on every method, as row 1 and the platform's AC-3 say.
   - Or row 1 is narrowed to allow a server-signed `org_id` claim that is checked against live membership, and the specs say how a member of several organizations gets a token for each.
3. **W3, TPWI items 5/6 and postMessage rule 6.** Generalise "pending Transport-B return" to "pending top-level return of this flow", keyed by `state`, with single use and immediate channel rotation. Add a positive public-client round trip for Transport A full-page. The alternative is to forbid the full-page path for public clients. This is a security-sensitive choice and belongs to the spec owner.
4. **W4, TPWI "Popup / callback window protocol" step 4 and the origin table.** Give one route: the landing document at the registered `allowed_redirect_uri` hands the nonce to the partner SDK (same origin and partition), and the SDK passes it to `embed.agent-harbor.com` over the validated `postMessage` channel. Move the landing page's row off `callback.agent-harbor.com`, and drop or justify "complete _across the storage partition_". The code (`origin_split/documents.rs`, `transport_a/popup.rs`) would follow.

## What only a live run or an operator decision can settle

- **Operator decisions:**
  - I1: reopen "no PostgreSQL import" for populated hosted deployments? `docs/PostgreSQL-Deployment.md` line 243 mentions "Real-hosted production", while several specs say there are no production deployments.
  - I5: choose the acting-organization rule.
  - I3: rewrite or retire the proposal.
  - W3 and W4: choose the route.
  - Whether the bound of 10 counts earlier batches. If it does not, W2 and W5 can be filed now.
  - Whether a gap found by search counts as confirmed. If it does, W1 can move to `open`.
- **Live run:** W1's test plan (a Postgres `*_pg` test once grant issuance and start-under-grant exist). The same applies to W2 and W5 if they are filed.

## Notes

- Checkers: two fresh sub-agents, each in its own worktree at the `agents` heads. Each got only the finding text, the bar and the two tables, and none of the answers. Their raw results are in `checkers/c1/result.json` and `checkers/c2/result.json`; every verdict is recorded in `checks.json`. The worktrees were removed afterwards.
- I re-read every quote in the records myself at the heads. I also verified the code claims in `resumption.rs`, `origin_split/documents.rs`, `transport_a/popup.rs` and `middleware/tenant.rs`.
- No online reviews and no `ah ask` were run. No builds or tests were run.
- Clones are left in `work/` (agent-harbor 1.3 GB, platform 23 MB, agent-harbor-pm 1.3 MB) for the next pass. They can be deleted, one literal path per call.
- Friction: `friction-notes-ahp-b3.md` has 7 entries: the linter rejects `provisional`, the bound's scope, gaps and confirmation, the gate in a plain clone, the slow deleted-records search, the ambiguity of agent-harbor's tracker, and the public/private status of agent-harbor.
