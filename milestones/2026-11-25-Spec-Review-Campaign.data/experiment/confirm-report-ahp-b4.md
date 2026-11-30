<!-- cspell:disable -->

# Report: spec-review batch ahp-b4 (agent-harbor\_\_platform, cluster review-methodology-and-primers)

Session confirm-ahp-b4@spec-review, 2026-11-29.

## Counts

| Measure                                             | Count                                          |
| --------------------------------------------------- | ---------------------------------------------- |
| Findings checked                                    | 10 (all of `file_first`; `deferred` was empty) |
| Held as written                                     | 2 (F06, F09), both below the bar               |
| Held in part                                        | 4 (F01, F03 clear the bar; F08, F10 below it)  |
| Rejected (does not hold)                            | 3 (F02, F04, F07)                              |
| Already fixed / specified                           | 1 (F05)                                        |
| Duplicates                                          | 1 (F05 duplicates a record resolved today)     |
| Filed as provisional                                | 0                                              |
| Filed / moved to open                               | 2 (F01, F03), filed `open` directly (measured) |
| Specs changed                                       | 2 commits (one per finding)                    |
| Plans filed                                         | 0. Each gap is recorded in its issue record    |
| Waiting in the ledger (`ledger-waiting.json`)       | 0                                              |
| Below-bar findings turned into proposed corrections | 5 (F06, F08, F09, F10, and F02's residue)      |

Precision: held, in full or in part, ÷ checked = 6/10 = **0.6**. Cleared the bar and filed ÷ checked = 2/10 = **0.2**.

## Preflight

- Owners: platform `specs/` → `agent-harbor/platform` `issues/` (Markdown table records), branch `agents`. agent-harbor `specs/` → `agent-harbor/agent-harbor` `issues/` (org records), branch `agents`. I followed precedent `filing-report-ah-platform.md`. The private `agent-harbor-pm` (`latest`) was also searched, as its deviation register asks. There is no platform-pm.
- Visibility: agent-harbor INTERNAL, platform INTERNAL, agent-harbor-pm PRIVATE. Nothing was written to a public repository.
- Bound: platform `issues/` already held 10 provisional records (3 awaiting decision), and agent-harbor `issues/` held 10. The bound was full before the batch started. Only findings that a comparison settles could be filed, and they were filed `open`.
- Clones: blobless, full history, under `work/`. The local reprobuild pool was added as an object alternate to make the `issues/` history search finish (friction note).

## Records and spec changes (all on platform `agents`, pushed; tip 686fcf0)

| Finding | Record                                                                                                                         | Commit                                                                                                                                               |
| ------- | ------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| F01     | `issues/2026-11-29-the-seam-bundle-is-built-only-from-reported-externals-so-it-drops-the-spec-that-raised-the-seam.md`, `open` | filed 41ad048; spec a57c071 (`Review-Methodology.md` §2, §3 steps 2–3, §5; `Platform-Architecture-Map.md` §4); gap recorded 686fcf0                  |
| F03     | `issues/2026-11-29-the-architecture-maps-executor-row-aliases-executor-id-to-a-lease-id-and-calls-it-a-session.md`, `open`     | filed 9f64f12; spec 68efb7c (`Platform-Architecture-Map.md` §5: separate Executor, Instance lease and Gateway connection rows); gap recorded 686fcf0 |

- F01 demonstration: a grep over `Review-Methodology.md` §1 and the Justfile's `BILLING_COMMERCIAL_PATTERNS`. The billing bundle holds `Platform-Analytics.md` and not ECP. Steps 2 and 3 as written therefore give a seam bundle with ECP §5.1 and without the analytics prompt feed the map names as "a known point of disagreement". Remaining gap: no edge-inventory format, no seam-bundle recipe, and no milestone that plans either.
- F03 demonstration: a grep across the map row, Glossary "Executor", Superseded-Models #2 and the `instance_leases` / `executor_gateways` schema of `Durable-Execution-State-and-HA.md`. Remaining gap: none in code (`host_lease_id(executor_id)` already derives the lease from the executor). The record closes when the owner accepts the amendment.
- Gate: `repro check --mode pre-push` printed "not a workspace; nothing to enforce … pre-push gate is a no-op", so **nothing ran**. All the commits are docs-only (Markdown under `issues/` and `specs/`), and no hook was installed in the clone. `--no-verify` was not used. `ah lint` does not apply: platform records are Markdown.
- Neither spec carries a status marker. None was added, and nothing says Approved.

## Rejected, with reasons

- F02 (human-token epoch scope): ECP §1.2, the owner the map points at, keeps two epochs. The token carries an identity-level epoch ("`max(access_epoch)` across the principal's memberships"), and the per-(tenant, principal) epoch is re-checked by an exact match ("`token_epoch == principal_entitlement.access_epoch` — an **exact match**"). The trigger fails.
- F04 (ahead-store writes): `Database-Promotion-Gates.md` rule 3 allows only additive in-lineage migrations ("`DROP` … is refused"), so the trigger's drop needs a new lineage. The three-release rollback window rests on the allow-list by recorded decision (Open question 2).
- F05 (terminal vs resource lifecycle): already fixed. At agent-harbor `agents` the Glossary reads "no further events of the session's current execution will arrive" and adds "Session Status" with the two axes. Record `4f2e8b1390` was resolved by `a643447477` today.
- F07 (manifest / revision composition): the methodology promises no manifest. The parent gitlink pins the platform revision (`git ls-tree d99fdcbdc6 platform` → `291e140e26`), and `specs/Public` is a symlink to `.`.

## Proposed corrections, below the bar (not filed, not edited)

- F06 (platform `Platform-Architecture-Map.md` §5 and agent-harbor `Glossary.md`): the map's Tenant/Org row makes `tenant_id` canonical with `org_id` as alias, while the Glossary makes `orgs`/`org_id` canonical. The Glossary's Team note ("the organization (`tenant_id`) stays the RLS key") also contradicts its own Tenant entry (`org_id = current_org_id()`). Proposed: name `org_id` canonical in the map and list `tenant_id` as the ECP alias of the same value, and change the Team note to `org_id`. Not applied because naming authority between the two repositories is the owner's call.
- F09 (agent-harbor `Glossary.md` "Checkout Id"; `Local-State-Channels.md` "Build channels"): for a Nix build the id comes from the flake revision, so "Two worktrees therefore never share dev state" is false for two worktrees at the same revision. Proposed: limit the claim to Cargo builds, or add a worktree discriminator for Nix dev builds. Which of the two is the owner's design choice.
- F08 (`Review-Methodology.md` §2/§5): nothing requires the supersession index or the replacement sections in a focused bundle. Proposed: add `Superseded-Models.md` next to the primer in each focused bundle. The trigger does not occur today, because Threat-Model AC-3 and the plan's banner carry the replacement.
- F10 (`Review-Methodology.md` §1, §3 step 4): the cited `platform/repomix/reviews/2026-07-05-experiment-*` files and the `*-consolidated-triage.md` rounds are not in either repository. Proposed: link to where they are kept, or define the consolidated record in the document. (This is noted in the F01 record under Related.)
- F02 residue (`Platform-Architecture-Map.md` §2): the one-line summary "rejects a request whose epoch is older than current" leaves out ECP §1.2's split into two epochs and its exact-match rule. Proposed: defer to ECP §1.2.

## What only a live run or an operator decision can settle

- The owner's review of a57c071 and 68efb7c. An agent cannot approve them, and both records stay open until the owner accepts or reverts.
- Whether any past round's integration pass actually missed a seam this way (F01). The past inventories are not in the repositories.
- The naming authority between the Glossary and the map (F06), and the Nix-worktree design (F09).
- Whether the unconfirmed bound counts per tracker or across both repositories (friction note).

## Files

`checks.json` (10 verdicts), `ledger.md`, `ledger-waiting.json` (empty), `archive-search.txt`, `friction-notes-ahp-b4.md` (5 entries). The checker worktrees were removed. The clones stay in `work/`.

STAGE F DONE
