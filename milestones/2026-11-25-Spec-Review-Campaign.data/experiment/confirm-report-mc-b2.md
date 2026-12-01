<!-- cspell:disable -->

# Batch mc-b2 report: metacraft-specs (metacraft-pm), clusters metacraft-api-spikes and partner-program

Date: 2026-11-28. Tracker: `metacraft-labs/metacraft-pm` (private), `issues/`, branch `latest`. Every push was a direct fast-forward: `6108989..7035bc4`, then `7035bc4..3c072b8`. Nothing went to a public repository.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Preflight (A)

- All cited documents are in `metacraft-pm` (the renamed `metacraft-specs`). It keeps its own `issues/`, following the precedent `filing-report-metacraft.md`. The repository is private (`gh repo view`: `PRIVATE`), so nothing about public and private had to be separated.
- The clone has full history (`is-shallow-repository` = `false`, 1914 commits). A dry-run push succeeded. The cited documents are unchanged between the bundle commit `49cf262` and the tip `6108989`.
- Before this batch the tracker held 13 unconfirmed records: 7 `provisional` and 6 `provisional (awaiting decision)`. That is already over the bound of 10 (see friction notes).
- Duplicate search covered open files and `git log -S` over the whole history of `issues/`, for 22 terms (D-A5, API-M4r, caller assertion, identity_surface_m11, org member, mcl org, organization/organisation selection, MCL-Organization, not-your-organization, attribution, promo code, precedence, existing customer, managed customer, release, Transfer, credit limit, dunning, cross-default, billing account, 401). It found one duplicate (api5). The other hits were unrelated.

## Counts

|                                                                                      | n                                                                                     |
| ------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------- |
| Findings checked (`file_first`)                                                      | 10                                                                                    |
| Held as written                                                                      | 3 (pp2, pp3, pp4)                                                                     |
| Held in part                                                                         | 5 (api1, api2, api4, api5, pp5)                                                       |
| Rejected                                                                             | 2: api3, below the bar; pp1, already specified (my revision of the checker's UPHELD)  |
| Duplicates                                                                           | 1 (api5, of an existing provisional record)                                           |
| New records filed as provisional                                                     | 0                                                                                     |
| New records filed `open` (demonstrated by a search or comparison over the documents) | 7 (5 of them `open (awaiting decision)`)                                              |
| Specs changed                                                                        | 2                                                                                     |
| Plans filed                                                                          | 0 (the implementation gap is written into the two records the spec changes touched)   |
| Waiting in the ledger                                                                | 0 (`ledger-waiting.json` is empty; the 34 `deferred` findings were not touched)       |
| Precision                                                                            | 8/10 = 0.80 counting held in part; 3/10 = 0.30 counting only findings held as written |

## Findings

| id   | Finding                                       | Verdict                                                                                                                                                                                                                                          | Record (`issues/…`)                                                                                                            | Commit                    | Status                                                               |
| ---- | --------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------ | ------------------------- | -------------------------------------------------------------------- |
| api1 | After D-A5 nothing signs the caller assertion | holds in part. The "old rehearsal stays green" half is already planned in API-M4r.                                                                                                                                                               | `2026-11-28-after-d-a5-nothing-signs-the-caller-assertion-that-upstreams-are-told-to-verify.md`                                | `43be8c3`                 | open (awaiting decision)                                             |
| api2 | `mcl org` verbs have no production backend    | holds in part. The spike disclosed its routes as provisional, and the rehearsal never drives the org verbs.                                                                                                                                      | `2026-11-28-the-mcl-org-verbs-have-no-production-backend.md`                                                                   | `ee41808`                 | open (awaiting decision)                                             |
| api3 | "Remove member" deletes the identity          | does not hold. Below the bar: `customer-identity-sso.md` §9.1 already specifies that only the membership ends, and the deletion exists only in a disclosed spike stand-in.                                                                       | none (correction listed below)                                                                                                 |                           |                                                                      |
| api4 | No refusal for a non-member organisation      | holds in part. The two-organisation test is already planned in API-M4r.                                                                                                                                                                          | `2026-11-28-the-gateway-has-no-refusal-for-an-organisation-the-principal-is-not-a-member-of.md`                                | `77343f0`, then `88dbd6e` | open (spec fixed in `d9d131c`; implementation remains)               |
| api5 | Billing integration and exit condition        | holds in part; duplicate. The universal 401 is not live, and §7.4 already assigns the decision to billing.                                                                                                                                       | evidence added to `2026-11-28-gateway-exposed-billing-routes-have-no-tenant-authorization-and-the-exit-condition-adds-none.md` | `442650a`                 | provisional (unchanged)                                              |
| pp1  | No deterministic attribution decision         | already specified. `back-office/schema.md` § Attribution, "Conflict resolution" and "Owner decisions" (owner, 2026-09-28), specify last touch, the lock at the first paid invoice, product scope, existing customers and correction by reversal. | none                                                                                                                           |                           |                                                                      |
| pp2  | No onboarding path for an existing customer   | holds                                                                                                                                                                                                                                            | `2026-11-28-the-reseller-api-cannot-bring-an-existing-customer-under-a-reseller.md`                                            | `71a81c5`                 | open (awaiting decision)                                             |
| pp3  | Cooperative release leaves a coverage gap     | holds                                                                                                                                                                                                                                            | `2026-11-28-a-cooperative-reseller-release-can-leave-the-customer-without-a-licence.md`                                        | `8d5defe`                 | open (awaiting decision)                                             |
| pp4  | Recurring invoices bypass the credit limit    | holds                                                                                                                                                                                                                                            | `2026-11-28-a-resellers-recurring-invoices-raise-its-exposure-past-the-credit-limit-unchecked.md`                              | `2f7259f`                 | open (awaiting decision)                                             |
| pp5  | Dunning not scoped to the contract            | holds in part. The back-office schema already makes the contract the scope; only the wording and the clearing condition were missing.                                                                                                            | `2026-11-28-reseller-dunning-is-worded-reseller-wide-while-its-terms-are-per-contract.md`                                      | `7035bc4`, then `3c072b8` | open (reseller spec fixed in `bdde35c`; billing and BOA-M14b remain) |

Each record quotes the documents with their section, gives its reasoning, and holds the demonstrating commands with their literal output in `## Evidence`. It says what the check corrected, and its `## Confirmation` states the regression test. Each `awaiting decision` record also has a `## Decision needed` section. `markdownlint-cli2` and `typos` (run via `nix develop`) are clean on every file I touched. The repository-wide run shows 9 errors that existed before, all in files I did not touch. I did not run `lychee` because the repository's link check does not cover these paths; I checked every relative link in the new records by hand, and all resolve. None of the records are `.org`, so `ah lint` did not apply. The repository has no installed hook, so no `--no-verify` was used.

## Spec changes (E)

- `d9d131c` `docs(api-gateway): refuse an organisation the principal is not a member of`, in `metacraft-api-gateway.md`:
  - §6.3 now requires the selected or default organisation to be one of the credential's memberships.
  - §7.2 has a new row: 403 `organization-not-a-member` or `organization-ambiguous`.
  - §8.3 lists the new type.
  - §15.2 adds the decision value `refused-organization`. That is the spelling API-M8's audit module already uses for the organisation refusal.
  - The stale "☐ … nothing validates it" note in §5.4 is replaced by a pointer to the check.
  - The document's status stays "☐ Proposed".
- `bdde35c` `docs(resellers): scope dunning and the payment block to the reseller contract`, in `partner-program-resellers.md`:
  - Dunning now runs per contract. The block falls only on licences provisioned under the overdue contract.
  - The block clears when the contract has no invoice past its grace period. A partial payment, or a payment on another contract, clears nothing.
  - The test list now asserts both directions.

## Proposed amendments (not made: I am not confident, or the choice is the owner's)

- `billing-service.md`: report the dunning state per paying billing account, not per customer (§ Dunning `GET /api/v1/dunning/:customerId`, § Per-Instance Resources `status`). Written into the pp5 record.
- `partner-program-mechanics.md` (from pp1):
  - Carry, or link, the owner decisions of 2026-09-28 that `back-office/schema.md` records (last touch, the lock at the first paid invoice, product scope, existing customers not eligible).
  - Define a "qualifying signal": no age limit (click-to-conversion lookback) is specified anywhere.
- `spikes/api-m11-mcl-verbs/README.md` (from api3): the stand-in's `remove` deletes the Zitadel user, which departs from `customer-identity-sso.md` §9.1, so the passed verification does not demonstrate membership removal.
- The options for api1, api2, pp2, pp3 and pp4 are listed in each record's `## Decision needed`.

## What only an operator decision or a live run can settle

- **Owner decisions (5 new `open (awaiting decision)` records):**
  - api1: who signs the caller assertion after D-A5: Envoy, no assertion, or a separate signer.
  - api2: the backend for the `mcl org` verbs.
  - pp2: the adoption flow and who must consent.
  - pp3: when the relationship ends relative to the direct subscription.
  - pp4: whether the credit limit is a ceiling or a gate on orders.

  These 5 come on top of the 6 awaiting-decision records already in the tracker. My brief gave no bound on decisions; the manager should check that this load is acceptable.

- **The bound reading:** I counted provisional and awaiting-decision records together as "unconfirmed" (13 already, over 10), so I filed nothing provisional. If the manager reads the bound differently, nothing changes, because no upheld finding was left unfiled.
- **Live runs:**
  - api4: the `lua` filter's refusal, the audit decision map (which must now cover a 16th type), and API-M4r's `test_organization_selection_from_token_claims`.
  - pp5: BOA-M14b's placement and clearing of the block per contract.
  - api5 (existing record): tenant authorization against the real billing service, not the stand-in.

  I built and ran nothing on this host.

## Disclosures

- I used two checkers, one per cluster, each in its own clone (`work/checkA`, `work/checkB`). Each received its cluster's claims one message at a time, so a checker had seen its earlier claims when it checked a later one (friction note).
- The api-spikes candidates had lost their Problem paragraph. I copied that paragraph alone from `answers/` into each checker prompt (friction note). Checkers never saw `answers/`, other clusters' findings or my reasoning.
- My stage D search overturned pp1's UPHELD verdict, using a document the checker had not read. Both verdicts are recorded in `checks.json`.
- Besides `work/pm`, I made a plain full clone (`work/search`, 14 MB) because `git log -S` in the blob-less clone was too slow.
- The clones `work/checkA`, `work/checkB`, `work/search` and `work/pm` are left in place, so the commits can be inspected. They can be deleted.
- No online reviews, no `ah ask`, and no attribution trailers.
