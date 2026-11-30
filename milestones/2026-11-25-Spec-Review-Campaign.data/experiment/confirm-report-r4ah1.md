<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch r4ah1 (agent-harbor)

> Manager-only. agent-harbor and platform are both INTERNAL (`gh repo view`: visibility INTERNAL, viewer ADMIN), so they are not public. Nothing was written to any public repository.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Placement (stage A)

- Every document cited in `file_first` is in `agent-harbor/specs/`:
  - `Forge-CI-Provider-Contracts.md`, `Durable-Execution-State-and-HA.md`, `Task-Orchestration-SDK.md`, `Communication-Channels.md`;
  - `Local-State-Recovery.md`, `Account-Selection-Test-Strategy.md`, `Vault-Account-Credentials.md`, `Remote-LLM-Proxy.md`.
- Issues go in agent-harbor's own `issues/` folder, as `.org` records. This follows `AGENTS.md` ("Record an issue under `issues/`") and the precedent (IR-01 and IR-02 were filed there).
- The mainline is `agents`. `stable` is the default branch on GitHub.
- Clone: `--filter=blob:none`, full history (`is-shallow-repository` = false), at `work/agent-harbor`.
  - `origin/agents` = `8b3c12e15`, which is the bundle's commit, so the head and the snapshot are the same.
  - platform was cloned the same way (`48c7ebd`), for reading only.
- Duplicate search:
  - grep of live `issues/` and `milestones/` for each finding's terms;
  - names of resolved records from `git log --diff-filter=D --name-only origin/agents -- issues/` (1,301 lines).
  - No pickaxe was run; see the friction notes.

## Counts

|                                            | n                                                                                                                                                  |
| ------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| Findings checked (`file_first`)            | 10. Eight went to two independent checkers (4 each, each in its own worktree). The two duplicates I checked myself against their existing records. |
| Held                                       | 5: F1, F2, F4, F5, F10                                                                                                                             |
| Held in part                               | 2: F6, F9                                                                                                                                          |
| Rejected                                   | 3. Two `does not hold` (F7, F8). One `already specified: reviewer miss` (F3). None was `already specified: spec lags code`.                        |
| Duplicates                                 | 2: F1, F2. Each got a dated evidence entry in its existing record.                                                                                 |
| Filed as provisional                       | 3: F4, F6, F9                                                                                                                                      |
| Moved to open (demonstrated by comparison) | 2: F5, F10 (`open (awaiting decision)`)                                                                                                            |
| Specs changed                              | 1 commit (F5)                                                                                                                                      |
| Plans filed                                | 1: two items added to milestone M16 in the same commit as the F5 spec change                                                                       |
| Waiting in the ledger                      | 0. There are 5 new records against the bound of 10, counted per batch; see the friction notes for why.                                             |
| Deferred, untouched                        | 96                                                                                                                                                 |

**Precision:**

- Held divided by checked: 5/10 = **0.5**.
- Held plus held in part: 7/10 = **0.7**.
- New defects (held or held in part, minus the 2 duplicates): 5/10.

## Verdicts (full text and quotes in `checks.json`)

1. **F1 (CRITICAL, shared webhook secret): holds; duplicate.**
   - It duplicates the 2026-11-28 provisional record, which already noted that round 2 found the same defect.
   - The text and `route_to_tenant` are unchanged since `061ffb0a03` (`git diff --quiet` exits 0).
2. **F2 (CRITICAL, CAS epoch used as the fence): holds; duplicate.**
   - It duplicates the 2026-11-29 record, which is `open (awaiting decision)`.
   - The new review's fix is the record's first proposed answer. The entry adds the per-session sequence and the reordered-QUIC test.
3. **F3 (CRITICAL, SDK role gate): already specified, reviewer miss.**
   - `Task-Orchestration-SDK.md` § Authentication and scope says outright: "no production path mints a non-`manager` SDK token". It also states the prompt-injection scenario.
   - A closed item in `ah-workflow-commands.milestones.org` records the decision to document this rather than build it now.
   - The multi-tenant framing is wrong: tenancy rests on the signed `org_id` claim.
4. **F4 (CRITICAL, inbound email accepted into an in-process queue): holds.**
   - Severity lowered to medium.
   - The checker widened the claim: an ordinary restart, the relay webhook and IMAP have the same loss window.
5. **F5 (CRITICAL, SafetyDescriptorStore keyed by executor id alone): holds.**
   - Severity lowered to medium, because M16 is planned and not built.
   - Demonstrated by a grep comparison: the store takes `executor_id` alone, while three passages say an executor id is not unique across organizations.
6. **F6 (CRITICAL, PostgreSQL lineage reset with live resources): holds in part.**
   - What holds: nothing ties the reset to the restore runbook's quarantine-only mode.
   - What does not hold:
     - "silent deletion": the quarantine needs 2 scans, a minimum age and an alert;
     - the proposed export/import: it goes against the operator decision of 2026-10-25 (`Database-Promotion-Gates.md` Open questions, item 3).
7. **F7 (HIGH, a provider account shared by two organizations breaks non-interference): does not hold.**
   - SC-FT-21 itself draws the line: "no identity, count or session of B reaches A; each plans on its own inputs".
   - The provider reading is A's own input, and drain from outside AH is handled the same way (SC-FT-15, MR-12).
8. **F8 (HIGH, JWT claims decoded and not verified): does not hold.**
   - The spec explains the choice: the claims only group credentials the operator already holds, and they "never merge two accounts (rule 5)".
   - The attacker would have to write the operator's own import input, which already holds the secret.
9. **F9 (HIGH, `--admin-auth none` on the public listener): holds in part.**
   - The behaviour is specified and the code matches it; it is a design defect.
   - No credentials leak. Account health, utilization and session counts are exposed.
   - The recommended loopback-scrape setup opens them on `serve-remote`'s public listener, and the code only logs a warning.
10. **F10 (HIGH, multi-site admission margin): holds.**
    - Demonstrated by arithmetic on W21's own figures: 4 + 4 admissions × 15,000 = 120,000, against a capacity of 100,000.
    - That is 2.33 candidates above the single-site budget, while the SC-SP-11 bound is one candidate per other site.

## Commits: pending push to agents

The HOLD is in force. All commits are local, on branch `r4ah1` of `~/spec-review-filing/r4ah1/work/agent-harbor`, based on `origin/agents` `8b3c12e15`, and none is pushed.

| SHA         | What                                                                                                                                                                                                                                                                                        |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `f33efb822` | F1 and F2: dated evidence entries in the two existing records                                                                                                                                                                                                                               |
| `7cc4241a8` | F4: new provisional record `issues/2026-11-29-an-inbound-email-answered-202-waits-in-an-in-process-queue-so-a-restart-before-dispatch-loses-it-and-every-retry-is-a-duplicate.org`                                                                                                          |
| `54fcef230` | F5: new open record `issues/2026-11-29-the-safety-descriptor-store-is-keyed-by-executor-id-alone-which-the-same-spec-says-is-not-unique-across-organizations.org` (comparison in its Evidence section)                                                                                      |
| `367a673e6` | F6: new provisional record `issues/2026-11-29-a-postgresql-lineage-reset-empties-the-lease-and-command-tables-of-live-cloud-resources-without-the-quarantine-the-restore-runbook-requires.org`                                                                                              |
| `59244064d` | F9: new provisional record `issues/2026-11-29-admin-auth-none-meant-for-a-loopback-scrape-listener-also-serves-status-and-metrics-unauthenticated-on-the-public-serve-remote-listener.org`                                                                                                  |
| `b416646e1` | F10: new record `issues/2026-11-29-the-visible-site-admission-margin-covers-one-candidate-per-other-site-while-a-burst-at-each-site-on-one-reading-admits-a-full-budget-at-each.org`, `open (awaiting decision)`, with the arithmetic in its Evidence section and a Decision needed section |
| `8b2b950d8` | F5 spec change (see below); also closes the F5 record, by deleting it and naming it in the message                                                                                                                                                                                          |

Notes on the commits:

- Every commit is path-limited (`git commit --only`) and has a multiline Conventional Commits message and no trailer.
- No hook ran in the plain clone.
- `repro check` was not run, because nothing was pushed. Every commit is docs-only, so the gate applies when the commits land.
- To land after the queue drains: rebase `r4ah1` onto `origin/agents`, then push.

**Lint (`ah lint` 0.6.17-dev):**

- Passes: the F5 and F10 records, both edited records except as noted below, and the edited milestone file.
- Fails: the three provisional records (F4, F6, F9), and the F1 record that existed before. All four fail only with "Invalid :status: 'provisional'". That is the known defect `issues/2026-11-18-ah-lint-rejects-the-provisional-issue-status-that-issue-files-admits.org`. The lint source at `8b3c12e15` has the same three-value vocabulary.

## Spec changes (stage E) and their gap records

- **`8b2b950d8` `docs(ha): key the safety descriptor store by organization` (F5).**
  - `specs/Durable-Execution-State-and-HA.md` § 4: the `SafetyDescriptorStore` now takes `ExecutorKey` = `(cell_id, executor_id, org_id)`, which is the key of `executor_gateways`. The safety controller refuses a capability whose `org_id` is not the descriptor's.
  - DRY: the key is defined by reference to `executor_gateways`, not restated with a second meaning.
  - The status line (`status: design`) was not touched.
  - **Gap record:** `milestones/Durable-Execution-State-and-HA.milestones.org` M16 (`:status: planned`, so no code exists yet). The same commit adds a deliverable ("keyed by `ExecutorKey` ... rejects an action whose capability `org_id` is not the descriptor's") and the test `safety_descriptor_is_scoped_to_its_organization` (pending).
- **F10:** no edit. The fix needs the owner to choose among bounded in-flight admissions, shares during the delay, or a weaker oracle. The record's Decision needed section is its gap record. My proposed answer is the first: at most one unseen admission per account per site.
- **F2:** no edit. It is a duplicate, and its record already waits on the owner's decision.

**Proposed amendment, not made (F3):**

- `Task-Orchestration-SDK.md` § Authentication and scope has a paragraph, "What the gate is today: defense in depth, not a live boundary". It records the current state inside a spec, against the rule that specs describe only the ideal design.
- No open plan exists for minting role-scoped tokens in production: the milestone items are closed as "documented instead".
- The fix would be:
  - move that paragraph into an issue or a milestone item that plans production role-scoped minting;
  - keep in the spec only the target rule (sub-sessions receive role-scoped credentials).
- I did not make it, because a closed milestone records a decision to keep the caveat in the spec, so this is the operator's call.

## Only a live run or an operator can settle

- **F4:** the restart-before-dispatch integration test. Also an operator choice: acknowledge after dispatch (keeps the no-disk retention rule), or keep a durable encrypted inbox (amends that rule).
- **F6:** the `ah-migrate` test against PostgreSQL with a live lease. Also an operator choice: refuse the reset, or enter quarantine-only mode.
- **F9:** the `serve-remote` test (`--admin-auth none`, loopback `--admin-listen`, a non-loopback main listener). It needs an `llm-api-proxy` build, which I did not run on this host.
- **F10:** the owner's choice of bound (see the record's Decision needed).
- **F2:** the existing decision (what the executor fences on).
- **F1:** the existing confirmation test.
- **F3:** whether the "what the gate is today" caveat stays in the spec.
- **The bound:** whether it counts per batch or per tracker. The tracker already held 11 provisional records before this batch.

## Notes

- No online reviews. No build and no tests were run.
- The checkers' worktrees were removed (`git worktree remove`). The clones remain at `work/agent-harbor` (it holds the unpushed commits) and `work/platform`.
- Friction notes: 6 entries in `friction-notes-r4ah1.md`:
  - the bound has no counting rule;
  - `Spec-Writing.md` is not a style guide;
  - the candidates are not deduplicated against the campaign's own records;
  - `ah lint` rejects `provisional`;
  - closing a record once Stage E fixes it;
  - a pickaxe over a blobless clone stalls.
