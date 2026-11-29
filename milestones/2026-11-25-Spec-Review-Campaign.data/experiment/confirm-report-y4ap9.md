<!-- cspell:disable -->

# Report: batch y4ap9 (agent-harbor/platform), 2026-11-29

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Where things went

- Every `file_first` document is in `agent-harbor/platform`: `specs/Platform-Commercial.md` (F1–F3, F5–F9) and `specs/Platform-Analytics.md` (F4, F10). Platform is INTERNAL, and my permission is ADMIN (`gh repo view`). Its tracker is its own `issues/` on `agents` (Markdown records), as `precedent/filing-report-ah-platform.md` and batch x2bap7 show. Nothing went to a public repository.
- Clone: `work/platform`, full history (`git clone --filter=blob:none -b agents`, `is-shallow-repository` = false). The head `48c7ebd` is the bundle commit, and `origin/agents` was still `48c7ebd` after my last fetch.
- The two checkers each had their own worktree (`work/chk1`, `work/chk2`, detached at `48c7ebd`). Both worktrees are removed.
- **Nothing pushed**, under the operator HOLD. All commits are local on `agents` in `work/platform`.

## pending push to agents

Seven commits on top of `48c7ebd`, all docs-only, in this order:

| Commit    | What                                                                                                                                         |
| --------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| `c53f461` | F6: dated evidence added to `issues/2026-11-28-an-expired-variable-cost-reservation-returns-its-budget-while-upstream-may-still-spend-it.md` |
| `a2d155c` | two new `open` records (F2, F3), each with its comparison command and output                                                                 |
| `522532c` | spec F2: `Platform-Commercial.md` § 5 dunning resource policy (b) states the resource ladder, and R4 points to it                            |
| `468ae52` | spec F3: `[billing.llm.openrouter]` binds a meter and billing unit for all four canonical token kinds                                        |
| `d2b082b` | plan F3: `Platform-Commercial.milestones.org`, the two OpenRouter meter tests cover all four kinds                                           |
| `c0c04c7` | spec F4: `Platform-Analytics.md` "Current Reality and Feasibility" is replaced by "Identity Attribution"                                     |
| `c60da20` | the F2 and F3 records name their spec commits and remaining gaps (status `open (spec amended at …, not yet reviewed by the owner)`)          |

The `repro check` pre-push gate did not run, because nothing was pushed. Batch x2bap7 reports that the gate is a no-op in a standalone platform clone. The two new records pass `prettier --check` with agent-harbor's `.prettierrc.json`. I did not run prettier over the two specs, because x2bap7 found `Platform-Commercial.md` already fails that check. I kept the table column widths of my edits unchanged.

## Counts

|                                               |                                                                                                                                                 |
| --------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| Findings in `file_first`                      | 10                                                                                                                                              |
| Duplicates                                    | 2. F6 duplicates an existing provisional record, and evidence was added. F5 duplicates x2bap7's ledger entry F10, which was checked there today |
| Checked by an independent checker             | 8 (F1–F4, F7–F10)                                                                                                                               |
| Held as written                               | 4 (F1, F2, F7, F10)                                                                                                                             |
| Held in part                                  | 3 (F3, F4, F9)                                                                                                                                  |
| Rejected                                      | 1 (F8)                                                                                                                                          |
| Precision (held in full or in part ÷ checked) | 7/8 = 0.88. Held as written: 4/8 = 0.50                                                                                                         |
| Severity                                      | The checkers rated every finding lower than the review did: 9 HIGH became medium or low, and F10 went from MEDIUM to low                        |
| Filed as provisional                          | 0. The bound was already reached: 7 `provisional` and 3 `provisional (awaiting decision)` = 10                                                  |
| Filed `open`, demonstrated by comparison      | 2 (F2, F3)                                                                                                                                      |
| Specs changed                                 | 3 spec commits (F2, F3, F4) and 1 plan commit (F3)                                                                                              |
| Plans filed                                   | 0 new milestone files. 1 existing plan corrected (`d2b082b`)                                                                                    |
| Waiting in the ledger (`ledger-waiting.json`) | 4: F7, F1, F10, and F4b (a divergence the checker found). There is also a pointer for F5 to x2bap7's ledger                                     |

## Per finding

| #   | Finding (short)                                             | Verdict                                                                                                                                                                                                                            | Outcome                                                                                                                       |
| --- | ----------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| F1  | Seat true-ups have no durable delivery to ah-billing        | holds (gap, medium). R3 covers only usage facts, and the reconciler excludes seats                                                                                                                                                 | ledger                                                                                                                        |
| F2  | The dunning resource table contradicts R4's 24–48h stop     | holds (contradiction, medium)                                                                                                                                                                                                      | open `a2d155c` → spec `522532c` → record `c60da20`                                                                            |
| F3  | The OpenRouter config binds 2 of 4 token kinds              | holds in part (gap, medium). The checker's correction: the fail-closed completeness assertion makes the failure a refused boot or an implementer's guess, not a silently wrong invoice                                             | open `a2d155c` → spec `468ae52`, plan `d2b082b` → record `c60da20`                                                            |
| F4  | Analytics contradicts the commercial token ledger           | holds in part (stale, low, below the bar). There is no contradiction of designs. The Analytics "Current Reality" text predates PM0 and PM1, which are done                                                                         | **already specified: spec lags code**. Spec `c0c04c7`. No record (stale text that needs no decision, `Provisional-Issues.md`) |
| F5  | BYOS payer is ambiguous for a user in several organizations | duplicate of x2bap7 ledger F10                                                                                                                                                                                                     | pointer in the ledger; not re-checked                                                                                         |
| F6  | Late commit after reservation expiry                        | duplicate of the 2026-11-28 reservation-expiry record                                                                                                                                                                              | evidence `c53f461`: the late commit is not said to trip `hard_safety`, and actual spend is not bounded by the reservation     |
| F7  | Out-of-order invoice events                                 | holds (gap, medium). The code applies `invoice.payment_failed` straight from the payload (`crates/ah-billing/src/server.rs` `apply_webhook_event`, read but not run)                                                               | ledger, **first in line**                                                                                                     |
| F8  | Pre-readiness provider cost is unaccounted                  | **does not hold**. Segments open only at `executor_ready`. Leaks are covered by `provider_instance_id`/`teardown_confirmed_at` ("NULL ⇒ possibly leaked"), `ON DELETE RESTRICT`, and the durable lease plus reaper (M10 completed) | rejected                                                                                                                      |
| F9  | The thin-margin pricing contract is imprecise               | holds in part, below the bar. Repricing is defeated (`rate_card_version` pinned per row), and so are the margin basis (`margin_bps` over provider cost) and the money units (micro-USD)                                            | proposed correction below                                                                                                     |
| F10 | Historical analytics are repriced at today's rates          | holds (gap, low). `ApiRateTable` has no time dimension                                                                                                                                                                             | ledger                                                                                                                        |

## Gap record per spec commit (Stage E)

- `522532c` (F2): the record `issues/2026-11-29-the-dunning-resource-policy-keeps-managed-executors-running-…` § "2026-11-29: specification amended, remaining gap", and the existing plan item `Platform-Commercial.milestones.org` "R4 — Split access dunning from resource dunning" with its test (pending). `crates/ah-billing/src/dunning.rs` has no resource ladder.
- `468ae52` (F3): the record `issues/2026-11-29-the-openrouter-billing-config-binds-stripe-meters-…` § "remaining gap", the existing plan deliverable "OpenRouter token ingestion records provider, model, token kind, …", and its two tests, now corrected by `d2b082b`.
- `c0c04c7` (F4): none is needed, because the code already matches the new text:
  - `crates/ah-platform-api/src/token_metering.rs` `LLM_TOKENS_METER = "llm_tokens"`;
  - `crates/ah-platform-analytics/src/lib.rs` joins `sessions.task_id → tasks.created_by_user_id` and reconciles against the `llm_tokens` meter;
  - `Platform-Analytics.milestones.org` PM0 and PM1 prerequisites are all `[X]`, including the per-request `serving_credential_account`, which is in agent-harbor and was not re-read there.

DRY: F2's rule now lives once, in table (b), and R4 points to it. No edit adds history wording. No status says `Approved`: `Platform-Analytics.md` keeps `status: Draft`, and `Platform-Commercial.md` has no status.

## Proposed amendments (not made)

- **F9 (below the bar):** `Platform-Commercial.md` "One versioned price catalog" should state three things for token resale:
  - the rounding rule for quantity × per-token rate, since many per-token rates are below 1 micro-USD;
  - whether "base provider cost" is the catalog rate or the per-request cost OpenRouter reports;
  - that the currency is USD only.
- **F7, F1, F10:** the reviewer's fixes are design changes, and each waits for its record:
  - F7: re-fetch the invoice and subscription before projecting dunning.
  - F1: a seat-change outbox and a seat-quantity reconciler.
  - F10: effective-dated rate versions.

## What only a live run or an operator decision can settle

- **The bound:** the 10 unconfirmed records already in `issues/`. Nothing in the ledger can be filed until some of them are confirmed or closed. F7 should go first: its code path exists, and its consequence is a paid organization pushed back into dunning.
- **Live runs:** the tests in each ledger entry's `confirmation`:
  - F7: delayed `invoice.payment_failed` after `invoice.paid`, against localstripe;
  - F1: a crash between the membership commit and the true-up;
  - F10: a recomputed January cost after a rate change;
  - F4b: `llm_tokens` facts must not use `machine_class`/`os_arch`. This one was found by the checker, not by the review, and nobody has independently checked it.
- **The owner:** review of the three spec amendments (`522532c`, `468ae52`, `c0c04c7`). For F3 specifically, the owner must confirm the choice of one meter per token kind over one meter with a token-kind dimension.
- **The HOLD:** the seven commits above must be pushed once the manager reports that the landing queue has drained.

## Other observations

- No `ah ask`, no browser review, no build, no test run. The only tools fetched were `nix run nixpkgs#prettier` and one `gh api` read of agent-harbor's `.prettierrc.json`.
- Friction notes are in `friction-notes-y4ap9.md`:
  1. empty `docs` and a merged `fields` in candidates;
  2. the bound was full at dispatch;
  3. there is no dedupe against other batches' ledgers;
  4. the HOLD conflicts with "push immediately";
  5. `check.md` is written for one claim per checker;
  6. there is no `Spec-Writing.md` in platform.
