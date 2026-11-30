<!-- cspell:disable -->

# Filing report: mc-b1 (metacraft-specs), 2026-11-28

> Manager-only. It names private paths of `metacraft-pm`.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Where the records went (Stage A)

- All ten `file_first` findings cite documents of one repository, `metacraft-specs`, renamed `metacraft-labs/metacraft-pm`. It is **private**, and I have `ADMIN` permission (checked with `gh repo view`). Issues live in its `issues/`, mainline `latest`, landing by direct fast-forward push. The precedent `filing-report-metacraft.md` puts them in the same place. `~/m/dev/metacraft-specs` and `~/m/dev/metacraft-pm` do not exist on this host, so I made a fresh blob-less clone in `work/metacraft-pm` (1892 commits, full history), plus a bare full clone for the archive search, which is now deleted.
- Record format: the tracker's own Markdown (an H1, a `| | |` header table with Status, Recorded, Observed in, Area, Kind, Severity, Source, then Observed / Expected / Evidence / Related / Confirmation), the same as its four existing provisional records. There are no `.org` records, so `ah lint` had nothing to lint. Before each push I ran the repo's own `markdownlint-cli2`, `typos` and `lychee --offline` (from `nix develop`). They were clean on every file I touched; the 9 markdownlint errors are pre-existing, in other files.
- Bound: 4 provisional records already existed. After this batch there are 8 unconfirmed (4 + 4), under the bound of 10. Nothing waits in `ledger-waiting.json`.
- Public/private: everything went to the private tracker. No public repository was touched.
- Head read: `latest` at `1e3a1b6` (the reviewer's snapshot was `49cf262`). For every cited passage, the checkers compared the two and found the quoted text unchanged.

## Numbers

|                                                   | Count | Findings                                                                                        |
| ------------------------------------------------- | ----- | ----------------------------------------------------------------------------------------------- |
| Checked                                           | 10    | F0–F9                                                                                           |
| Holds                                             | 6     | F3, F4, F5, F7, F8, F9                                                                          |
| Holds in part                                     | 3     | F0, F1, F2                                                                                      |
| Does not hold                                     | 1     | F6                                                                                              |
| Duplicate (evidence added to the existing record) | 1     | F7                                                                                              |
| Filed provisional                                 | 4     | F1, F2, F4, F8                                                                                  |
| Moved to open                                     | 4     | F0, F3, F5, F9 (measured before filing, so filed `open` directly, per the guide; see friction)  |
| Specs changed                                     | 1     | F0 (`f80a608`)                                                                                  |
| Plans or gap issues filed                         | 0     | F0 needs no implementation work: `infrastructure/cloud-database/schema.sql` already enforces it |
| Waiting in the ledger                             | 0     |                                                                                                 |

**Precision:** held (in full or in part) divided by checked = 9/10 = **0.90**; held in full = 6/10 = 0.60.

Severity: the checkers lowered four of the six CRITICALs to medium (F0, F1, F2, F4) and two to high (F3, F5); none stayed critical. The reason throughout is reach: nothing these documents describe is in production (the gateway's `/v1/billing/` is "not enabled on any production host", no production sign-in exists, the cloud database has no deployed consumer that was found). Of the HIGHs, F9 stays high (BOD-M9 builds that path) and F8 drops to medium.

## Verdicts

| ID  | Proposed | Verdict           | Kind / severity filed  | Outcome                                    |
| --- | -------- | ----------------- | ---------------------- | ------------------------------------------ |
| F0  | CRITICAL | holds in part     | contradiction / medium | open; spec fixed (Proposed)                |
| F1  | CRITICAL | holds in part     | mistake / medium       | provisional                                |
| F2  | CRITICAL | holds in part     | gap / medium           | provisional                                |
| F3  | CRITICAL | holds             | contradiction / high   | open (measured)                            |
| F4  | CRITICAL | holds             | design / medium        | provisional                                |
| F5  | CRITICAL | holds             | contradiction / high   | open (measured)                            |
| F6  | HIGH     | **does not hold** | —                      | not filed                                  |
| F7  | HIGH     | holds, duplicate  | design / medium        | evidence added to the existing open record |
| F8  | HIGH     | holds             | gap / medium           | provisional                                |
| F9  | HIGH     | holds             | contradiction / high   | open (comparison of texts)                 |

Every verdict, with its quotes, is in `checks.json`.

### What was rejected or narrowed, and why

- **F6 does not hold** (fact key drops the Stripe account). D17 links to `integration.md` § "The revised grammar", which defines `source_reference` for Stripe facts as `<stripe_account_key>:<live|test>:<source_event_id>`, "so the key does not rest on Stripe event ids being unique across accounts and modes". The examples in `schema.md` follow it. What is left is a below-bar wording correction: D17's own sentence ("It is Stripe's `source_event_id` where one exists") should say "the account-and-mode-qualified event id". Proposed correction, not filed.
- **F0, narrowed.** The gap is in the DDL printed in the spec, which calls itself "the complete, verified schema". The implementation (`infrastructure/cloud-database/schema.sql`) forces tenant RLS on all 21 tenant tables.
- **F1, narrowed.** The threat model does treat key compromise separately (asset 2, the B8 D row, SSO-M8 measures the window). The error is that the B8 spoofing row and asset 1 bound forged tokens by the issuer's 1 h lifetime. I found an extra contradiction by grep: 1 h against the spec's "at most 15 minutes".
- **F2, narrowed.** Billing does have an end-user authorization model (Billing-Actor Delegation: scope and `billingOwners` checks) for the portal and owner change. The gap is on the product-key routes the gateway exposes, and the named exit adds no tenant check.

## Records and commits (all in `metacraft-labs/metacraft-pm`, branch `latest`, pushed)

Two pushes, both plain fast-forwards with no hook present: `1e3a1b6..a125d84` and `a125d84..3071e20`. After each push, `git ls-remote` showed the remote equal to the local HEAD.

| ID   | File under `issues/`                                                                                              | Commit                                                    | Status                                                        |
| ---- | ----------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------- | ------------------------------------------------------------- |
| F0   | `2026-11-28-the-shared-database-specs-complete-schema-forces-tenant-rls-on-one-of-twenty-one-tenant-tables.md`    | `847ca95`, corrected `ff46120`, resolution note `3071e20` | open (fix proposed in `f80a608`, awaiting the owner's review) |
| F3   | `2026-11-28-evaluate-authorization-approves-actions-the-evaluators-clauses-deny.md`                               | `3932a16`                                                 | open                                                          |
| F5   | `2026-11-28-one-caller-can-create-an-active-cross-domain-bridge-with-two-invented-approvers.md`                   | `63c1c3d`                                                 | open                                                          |
| F9   | `2026-11-28-back-office-published-open-ended-terms-cannot-be-replaced.md`                                         | `deda2a1`                                                 | open                                                          |
| F1   | `2026-11-28-the-identity-threat-model-bounds-a-stolen-signing-key-by-the-token-lifetime.md`                       | `7be524d`                                                 | provisional                                                   |
| F2   | `2026-11-28-gateway-exposed-billing-routes-have-no-tenant-authorization-and-the-exit-condition-adds-none.md`      | `6bd16eb`                                                 | provisional                                                   |
| F4   | `2026-11-28-the-gateway-threat-model-counts-an-edge-signed-assertion-as-no-trusted-edge-assertion.md`             | `be558b4`                                                 | provisional                                                   |
| F8   | `2026-11-28-back-office-erasure-destroys-the-subject-key-that-retained-acceptance-evidence-is-encrypted-under.md` | `e743ad5`                                                 | provisional                                                   |
| F7   | `2026-11-01-back-office-the-stripe-scope-cannot-see-a-wrong-sized-reversal.md` (existing)                         | `a125d84`                                                 | open (unchanged); Evidence section added                      |
| spec | `infrastructure/shared-database-and-schema-evolution.md` §7.4                                                     | `f80a608`                                                 | section marked Proposed                                       |

## Confirmation (Stage D): what was run

- **F0:** a comparison of `FORCE ROW LEVEL SECURITY` per table, spec §7 against `schema.sql`: 1 of 21 in the spec, 21 of 21 in the implementation. A probe then loaded the spec's own SQL into PostgreSQL 18.3 (`nix build .#back-office-postgres`, cached). A `homeostate_app` session for org A read org B's incident, and so did a session with no organization set.
- **F3 / F5:** a PostgreSQL 18.3 probe against both the spec's extracted §7 DDL and `infrastructure/cloud-database/schema.sql`.
  - F3: an owner of A was approved for `project.delete` on a project of org B, and a project admin for `billing.transfer_ownership`, on both schemas. In `schema.sql` alone, a plain member with no project was approved for any action, including an undefined one.
  - F5: one `INSERT` as `metacraft_cloud_app` created an `active` bridge carrying `trace.read_production`, with both digests set, in the names of two UUIDs that are not principals. The output was identical on both schemas.
  - The probe SQL is in the F3 record and in `probe/` here.
- **F9:** the contradiction is shown by comparing the quoted texts (commands in the record). The built schema's three code sites were read, not run.
- Nothing heavy ran. No test suite ran, and the cluster was a throwaway in the scratchpad, stopped and deleted afterwards.

## Spec change (Stage E)

- **F0, `f80a608`:** new §7.4 "Row-Level Security: Tenant Isolation Inside the Database". It carries the policies of `schema.sql` for the 20 tenant tables that lacked them, says which two background roles cross tenants, and names the four global tables that carry no tenant policy. It has its own line, `> **Status:** Proposed, awaiting the owner's review.` I verified it the same way: the document's SQL blocks load in order, all 21 tenant tables end with forced RLS, and the cross-tenant read is gone.
- The document's header still reads "Status: Approved Architecture" with no named approver. I did not touch it (see friction). That claim is the same class as `issues/2026-11-15-thirteen-specifications-claim-an-approval-that-names-no-human-approver.md`, whose scope is `spec/` only. It is not filed here, because it is outside the batch.

### Proposed amendments I did not make (not confident enough, or the owner's choice)

- **F3:** rewrite the §7.1 evaluator so that a project coordinate is validated before any role shortcut, a project admin gets only clause 6's actions, and anything unmatched is denied. Blocked on a decision: the UX clauses, the spec's SQL and `schema.sql` use three different action and role vocabularies (`ci.run.trigger`/`trace.write` vs `ci.trigger`/`project.write`/`trace.read_development`; `maintainer`, `developer`, `contractor_designer`, `guest`). Someone has to pick the catalog first. The implementation also needs the same fix: `schema.sql` is the most permissive of the three.
- **F5:** bridges are created `pending` only; `approve_bridge_proposal(bridge_id, target_digest)` derives the approver from the authenticated context and checks endpoint-admin authority and the digest under the row lock. Open choice: how the database learns the authenticated principal (a session setting like `app.current_organization_id`, or a definer function). Also reconcile the capability set: the UX document lists 2, the constraint admits 4.
- **F9:** a prospective end-bound revision of a published terms assertion, approved and published together with its successor. The owner chooses which mechanism (new `assertion_kind`, published-to-published advance, or narrowing `lower(valid_at) >= published_at` to new lower bounds). It touches D27.
- **F1 / F2 / F4 / F8** are provisional; each record's Expected section carries the proposal.

## What only a live run or an operator decision can settle

- **F1:** whether the relying parties (codetracer-ci's JWT validation, the desktop app) enforce a maximum token age or JWKS staleness. That needs their code and a forge-with-old-key test. It also needs the owner to pick one access-token lifetime (1 h configured vs "at most 15 minutes" written).
- **F2:** whether `metacraft-billing`'s customer routes already scope to the presenting organization. That needs billing's code and the cross-tenant request in the record.
- **F4:** an attack-shaped test against the first upstream that consumes the assertion, plus the owner's acceptance that upstreams must validate the forwarded credential.
- **F8:** a pgTAP scenario in the back-office suite (retained acceptance evidence plus key destruction). The fix is a design choice: a per-record key family, or a dependency check on the last wrap.
- **F0:** the owner's review of the Proposed §7.4, then the lint the record describes.
- **F3, F5, F9:** owner decisions as listed above. The F3 and F5 defects are measured and need no further run to be believed.
- **F7:** the owner's 2026-10-31 decision is still open ("owner: none" in the plan's outstanding tasks).

## Other observations, not filed

- `cross-product-tenancy-and-collaboration-ux.md` vs §7.1: the bridge capability sets differ (2 vs 4), and the role and action vocabularies differ (above). They are mentioned inside the F3 and F5 records.
- The F0 record's first version miscounted the tables (20 instead of 21). I corrected it in `ff46120` before the spec change.

## Deviations and disclosure

- The checkers got the finding text only. For F6, F8 and F9, `candidates.json` had empty `fields`, so I copied the single finding block (Problem, Scenario, Fix) from the answer and handed over nothing else (friction note). Each checker worked in its own clone (`work/checkA`, `work/checkB`, deleted afterwards). There were two checkers, five findings each.
- I filed the four measured findings `open` directly rather than provisional-then-open (guide rule; friction note).
- Network use: GitHub clone, fetch and push of `metacraft-pm` only, plus the Nix binary cache for PostgreSQL and the dev shell.
- No `--no-verify` (no hook exists in a plain clone), no trailer, no history rewrite, path-limited commits.
