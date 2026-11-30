<!-- cspell:disable -->

# Report r4mc (project metacraft-specs = metacraft-pm)

Date 2026-11-29. Every record and spec change is on `metacraft-labs/metacraft-pm` (private, viewer ADMIN), branch `latest`, by direct fast-forward push after one rebase over 5 upstream commits that touch none of my files. `latest` is `fb3bbce` after the push; `git ls-remote` matches. Clone: `work/pm`, `--filter=blob:none`, not shallow (2003 commits at start). No hook exists in the clone, no `--no-verify`, no trailer in any commit, nothing in a public repository. Nothing touches agent-harbor or platform, so there is nothing **pending push to agents**.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Counts

|                                                                                | n   | findings                                     |
| ------------------------------------------------------------------------------ | --- | -------------------------------------------- |
| Checked (two independent checkers, own clones at `33c4301`, finding text only) | 10  | F1–F10                                       |
| Held                                                                           | 3   | F3, F4, F9                                   |
| Held in part                                                                   | 5   | F1, F2, F5, F8, F10                          |
| Rejected                                                                       | 2   | F6, F7                                       |
| Duplicates of existing records (evidence added)                                | 2   | F2, F3                                       |
| Filed as provisional                                                           | 0   | bound already exceeded (below)               |
| Filed and moved to open (settled by a comparison over the documents)           | 2   | F1 (`open`), F4 (`open (awaiting decision)`) |
| Specs changed                                                                  | 1   | F1                                           |
| Plans filed                                                                    | 0   | the F1 gap is already planned (BOD-M15b)     |
| Waiting in the ledger                                                          | 4   | F5, F8, F9, F10 (`ledger-waiting.json`)      |

**Precision** (held / checked): 3/10 = **0.30**. Counting held in part: 8/10 = 0.80. Every CRITICAL fell to medium on check. Two of the ten were rediscoveries of records filed on 2026-11-28.

**Bound.** At `33c4301` metacraft-pm already had 11 unconfirmed (provisional) records about its own documents: 8 waiting for a test and 3 awaiting a decision. That is over 10 whichever way it is counted (friction note 1), so no new provisional record was filed. Only findings settled by a comparison over the documents were filed, and they went in `open`.

## Per finding

| F   | Cluster               | Severity (finder → checker)      | Verdict                                                | Outcome                                                                                                                                                                                                                                                                                                                                                                                                                                          | Commit                                       |
| --- | --------------------- | -------------------------------- | ------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------- |
| F1  | bod-partner-finance   | CRITICAL → medium, contradiction | holds in part                                          | `partner-finance.md` (twice) says a timeout retry re-presents the key and "the rail deduplicates". `reliability.md` rejects relying on the rail, notes keyless rails (SEPA, manual), and says "never re-submit past an `unknown`". The comparison is in the record. Filed `open`, then the spec was fixed and the record closed. Restore-before-acceptance is already specified (journal-before-send, restore matrix), so that part was dropped. | record `9399ad8`; spec and closure `fb3bbce` |
| F2  | cross-product tenancy | CRITICAL → medium                | holds in part, duplicate                               | `2026-11-28-evaluate-authorization-approves-actions-the-evaluators-clauses-deny.md` (open, measured). Narrowed: clause 4 grants an owner every in-org operation, so the owner half is only the cross-org project. Nothing new beyond the record's probe.                                                                                                                                                                                         | `3afe2cc`                                    |
| F3  | cross-product tenancy | CRITICAL → medium                | holds, duplicate                                       | `2026-11-28-one-caller-can-create-an-active-cross-domain-bridge-with-two-invented-approvers.md` (open, measured). Nothing new.                                                                                                                                                                                                                                                                                                                   | `c5822de`                                    |
| F4  | cross-product tenancy | CRITICAL → medium, contradiction | holds                                                  | **New.** Three incompatible relocation state sets (cross-product §3.4; shared-db §7.1/§8.4; `cloud-database/schema.sql` with a third set of placement states). The routing-epoch guard is in no DDL, and §9 claims a test that does not exist. Settled by a grep; filed `open (awaiting decision)` with a `## Decision needed`.                                                                                                                  | `06169bb`                                    |
| F5  | cross-product tenancy | CRITICAL → medium, gap           | holds in part                                          | billing-service.md D-B2 chose org-keyed budgets on purpose. What remains is the rule mapping one customer's per-product snapshot onto several orgs, and what happens on payer reassignment. Needs a decision, not a grep. **Ledger** (bound).                                                                                                                                                                                                    | —                                            |
| F6  | bod-schema            | HIGH → low                       | **does not hold**                                      | `stripe_account_key` is the PK of `stripe_accounts`, whose `livemode` is NOT NULL and immutable, and live and test are separate databases (decision 16). A mapping's mode is therefore always determined. The fix would not tie the price to the account either.                                                                                                                                                                                 | —                                            |
| F7  | partner-program       | HIGH → low, stale                | **does not hold**, `already specified: spec lags code` | The rules exist: `schema.md` § Owner decisions (2026-09-28: last touch, locked at the first paid invoice; later signals parked), D14, the conflict table, `ex_customer_attributions_live`; built in BOD-M9b (`test_attribution.sql` exercises `tiebreak_last_touch`). The texts that lag were not edited (see proposed amendments).                                                                                                              | —                                            |
| F8  | bod-partner-finance   | HIGH → medium, gap               | holds in part                                          | No document says where accrual-triggered withholding is booked. If it is booked at accrual, `assert_line_is_payable_now` (withhold requires line withholding > 0) refuses the correct net line or withholds twice. Gated by COUNSEL-06. **Ledger** (bound).                                                                                                                                                                                      | —                                            |
| F9  | bod-schema            | HIGH → medium, gap               | holds                                                  | `commercial_facts` has only single-target FKs. `db/commands/facts.sql` takes account, mode, epoch, inbox and event from the caller, and no composite FK, trigger or test ties them. Cross-account and cross-epoch citations are possible. Needs a PostgreSQL run to demonstrate. **Ledger** (bound).                                                                                                                                             | —                                            |
| F10 | partner-program       | HIGH → medium, contradiction     | holds in part                                          | The basis formula adds back Metacraft-funded discounts unconditionally while "subsidies are off". The exhaustion rule excludes gross commission, so the open choice is exclude-from-basis vs refuse-campaign. Open Questions already has a related Decision Needed. **Ledger** (bound).                                                                                                                                                          | —                                            |

Rejection reasons, in short: F6's harm cannot happen, because the account key already fixes the mode. F7's rules are specified and built; only older texts lag.

## Spec commits and their gap records

- `fb3bbce` `infrastructure/back-office/partner-finance.md`, § `bo_finance.payout_execution_attempts` and § Unresolved And Unknown Payout Outcomes, 1: the key is now stated as supplementary. A timed-out attempt is `unknown` and never re-sent, with a link to `reliability.md` as the one owner of the rule. The same commit closes (deletes) the F1 record. **Gap record:** the existing milestone **BOD-M15b "Production Exit Criteria"** in `infrastructure/back-office-database.milestones.org`, outstanding task "Build the dispatch journal and the restore fences for dispatch and issuance, and drill both". Also `reliability.md` § Tests ("with the payment rail timing out, exactly one execution attempt exists, its outcome is `unknown`, and a second attempt on that line is refused"). The database half already exists (`assert_no_unresolved_attempt`, `mark_payout_attempt_unknown`). The rail adapter is not in this repository and was not read.

No other spec was edited.

## Proposed amendments (not made)

1. **F4:** after the owner decides (the record proposes answer A), keep the state machine in shared-db §8.4/§7.1 with an epoch compare-and-swap guard, choose one placement-state set (`draining` vs `fenced`/`exporting`), reduce cross-product §3.4 item 3 to a pointer (it duplicates the rule), make §9 state only what `test_production_readiness_regressions.sql` proves, and align `schema.sql`.
2. **F7:** three passages lag the 2026-09-28 owner decisions:
   - `schema.md`'s tiebreak paragraph says mechanics "states no first-touch or last-touch rule … until the business supplies one".
   - The `schema.md` conflict-case table, rows 1–3, says "Business decision needed".
   - `partner-finance.md` § Parameters Pending External Input lists `ATTRIBUTION_TIEBREAK_POLICY` provisional `null` and the window as "an open question".
   - Also, the `partner-program-mechanics.md` Open Questions entry on the window should be marked decided.

   I did not edit these because `partner-finance.md` keeps provisional values next to the owner decisions deliberately. That suggests a ratification step I could not identify (friction note 5). Once that is settled, keep the decisions in `schema.md` § Owner decisions only and point to them from the other places.

3. **F6:** at most, make `product_price_mappings.livemode` NOT NULL or drop it, as a tidiness correction (below the bar).

## What only a live run or an operator decision can settle

- **F4:** the owner's choice of state machine (`## Decision needed` in `06169bb`).
- **F5, F8, F10:** each needs an owner decision: the customer-to-organization entitlement mapping rule; where accrual-triggered withholding is booked; exclude-from-basis vs refuse-campaign. They wait in the ledger until the bound frees.
- **F9:** a pgTAP run inserting a fact whose account or epoch differs from its inbox entry. There is no PostgreSQL on this host.
- **F1:** the behaviour of the rail adapter, which is outside this repository, on a crash after acceptance.
- **Operator:** how the bound is counted, and whether batches should be dispatched to a project already at the bound.

## Files

`checks.json` (every verdict, with each checker's full answer and quotes), `ledger.md`, `ledger-waiting.json` (F5, F8, F9, F10 with corrected claims and quotes), `friction-notes-r4mc.md` (6 notes). My clone is kept at `work/pm`; the checkers' clones were removed and their answers kept in `work/chk-c1/answers-c1.json` and `work/chk-c2/answers-c2.json`.
