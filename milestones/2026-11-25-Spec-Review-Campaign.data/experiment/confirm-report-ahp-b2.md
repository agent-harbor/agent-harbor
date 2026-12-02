<!-- cspell:disable -->

# Filing report: batch ahp-b2 (agent-harbor\_\_platform)

> Manager-only document. It names private paths and private specifications.

Date: 2026-11-28. Ten `file_first` findings from three clusters (platform-identity-access,
platform-go-to-market, platform-partner-program). Each one was checked by one of two independent
sub-agent checkers, each in its own worktree, one claim at a time. Verdicts and quotes are in
`checks.json`.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Where the records go

- `specs/Marketing/*`, `specs/Platform-Partner-Program.md` and `specs/Platform-Threat-Model.md` are
  in **platform** (`agent-harbor/platform`, INTERNAL, admin). Records go in `platform/issues/*.md`
  in that tracker's Markdown header-table format, landed directly on `agents` as in precedent
  IR-08..10.
- `specs/Platform-Login-and-Credential-Sync.md` and `specs/Glossary.md` are in **agent-harbor**
  (INTERNAL, default branch `stable`, admin). Records go in `agent-harbor/issues/*.org` on `agents`,
  as in precedent IR-01/02. No agent-harbor record quotes a platform specification.
- There is no `-pm` repository for either (`~/ah/repos/{platform,agent-harbor}.toml` name none).
- Clones: `git clone --filter=blob:none` of both, full history (`is-shallow-repository` = false).
  The mainline snapshot `dev` (platform f505866, agent-harbor d99fdcbdc6) is weeks behind `agents`,
  so quotes were checked at the `agents` tips (platform 9c1fe4b, agent-harbor 870cf0629) and every
  difference from `dev` is recorded.

## Counts

| Item                                           | Count                  |
| ---------------------------------------------- | ---------------------- |
| Checked                                        | 10                     |
| Holds                                          | 5 (#1, #3, #5, #7, #9) |
| Holds in part                                  | 3 (#2, #4, #6)         |
| Rejected: already specified or planned         | 2 (#0, #8)             |
| Rejected: does not hold                        | 0                      |
| Duplicates (evidence added to existing record) | 1 (#1)                 |
| Held but below the bar (not filed)             | 1 (#6)                 |
| Filed as provisional                           | 5 (#2, #3, #4, #5, #9) |
| Moved to open (document check run)             | 3 (#2, #4, #9)         |
| Specs changed                                  | 1 commit (#9)          |
| Plans filed                                    | 0                      |
| Waiting in the ledger                          | 1 (#7)                 |

Precision: strict (holds ÷ checked) is 5/10 = **0.5**. Counting "holds in part" too, it is
8/10 = 0.8. Of what was filed or added to a record, 6/10.

The finder's severities ran high. The checkers lowered every finding they upheld: CRITICAL #1 stays
high; the HIGH findings became medium (#2, #4, #7) or low (#3, #5, #6, #9).

## Rejections and narrowings (reasons)

- **#0 CRITICAL, auth tables writable by the request role: already specified and planned.**
  `Platform-Threat-Model.md` §6 itself says "that auth/identity family is not yet registered ...
  They are among the untenanted relations to be classified in Batch 14". Agent-harbor
  `milestones/Hosted-Tenant-Isolation.milestones.org` M5 (Batch 14, planned) lists exactly the
  proposed fix: a declared scope or a revoke for `user_identities`, `passkey_credentials`,
  `refresh_token_families`, `totp_secrets`, `recovery_codes` and `auth_transactions`, plus a
  catalog-scan boot refusal with an inverse DML check. Planned work is not an issue.
- **#8 HIGH, no billable unit or quantity model: already specified.** The program text omits
  quantity, but the binding schedules it incorporates define it: `contracts/11-Schedule-B` §3 says
  "`published_price_per_seat × seats_active_in_period × months_active_in_period`", and
  `contracts/10-Schedule-A` says "Commission base = USD 9 × seats × months".
- **#6 HIGH, attribution entitlement boundary: holds in part, below the bar.** The conflict between
  Pager C and Pager G over where per-action human attribution lives is real. But Pager G already
  says export and retention are the add-on, and these are draft blind-test pagers.
- **#2 narrowed.** The S0→S1 artifact gates are in `Blind-Test-Round1.md` §5 and gate the
  validation ladder, not publication. The review's artifact list was paraphrased; the record uses
  the real one.
- **#4 narrowed.** The quoted bullet "run on our machines" exists only on `dev`. The product specs
  do define where the Manager runs and the `NoMatchingExecutor` outcome. The defect is the conflict
  between Pager B's TEE route and O1, which says "v0 does not offer it".

## Records and commits (all pushed, all verified as ancestors of the remote `agents`)

| #   | Tracker      | File under `issues/`                                                                                                                        | Status at end                   | Commits                                                            |
| --- | ------------ | ------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------- | ------------------------------------------------------------------ |
| 1   | agent-harbor | `2026-11-28-adding-a-team-member-wraps-the-team-key-to-a-server-supplied-public-key-that-nothing-authenticates.org` (existing, batch ah-b1) | provisional (unchanged)         | `7cb1e42c5` (dated evidence entry)                                 |
| 2   | platform     | `2026-11-28-the-website-claims-firewall-admits-pager-claims-whose-round-1-artifact-gates-no-publication-gate-carries.md`                    | **open**                        | `dc03d56` filed, `e5ca71b` open, `e29902e` check follows `224da9c` |
| 4   | platform     | `2026-11-28-pager-b-sells-laptop-closed-operation-through-a-tee-cloud-that-the-o1-decision-says-v0-does-not-offer.md`                       | **open**                        | `3c1a02d` filed, `aecc787` open                                    |
| 9   | platform     | `2026-11-28-pager-d-bills-every-os-per-second-...-p2-mac-number.md`                                                                         | closed (deleted by the fix)     | `fa3c248` filed, `535e033` open, `224da9c` spec fix + close        |
| 3   | platform     | `2026-11-28-a-subscription-sold-on-behalf-of-a-customer-has-no-specified-owning-organization-or-partner-access-scope.md`                    | provisional (awaiting decision) | `8364ee7`                                                          |
| 5   | platform     | `2026-11-28-partner-attribution-rules-name-the-billing-flow-but-not-which-partner-owns-a-sale-or-its-renewals.md`                           | provisional (awaiting decision) | `8969c49`                                                          |

Findings 2, 4 and 9 were moved to `open` by a check over the documents. The command and its literal

output are in each record's `## Confirmation`, and I re-ran each stored command from the record
and got the same output. Each check was run against `agents` after the record was filed.

**Spec change** (`224da9c`, platform, `specs/Marketing/Product-One-Pagers.md`,
`Product-One-Pagers.Closed.md`, `Website-IA.md`):

- Pager D's lead now bills Linux per second and dedicated macOS runners by the month. It drops
  Windows, which has no rate under O2, from the billing sentence.
- "No monthly minimum" now covers the per-second machines only.
- Website-IA §5 now gates the executor page on the Linux per-second price, and only the on-demand
  macOS offer on the pooled-macOS break-even. This follows Rollout-Roadmap P0/P2.

The edited documents carry no history and no mention of the review. They have no status markers,
and I added none. **Gap filed:** none. Nothing is built or published from these pages, so there is
no implementation gap to plan.

Bound: `platform/issues/` holds 9 provisional records at `e29902e` (7 from batch b1, plus findings 3 and 5), within 10. Agent-harbor's tracker held 10 provisional records (batch ah-b1), so #7 waits.

## Waiting in the ledger (`ledger-waiting.json`)

- **#7, organizational escrow wraps the global UMK** (holds; design; medium). One organization's
  recovery key reaches the user's personal secrets and other organizations' Team Keys. The spec
  (`Platform-Login-and-Credential-Sync.md` "Recovery" and "Key hierarchy") and
  `crates/ah-vault/src/recovery.rs` ("another parallel wrapping of the UMK") agree, and M11 is
  completed. No duplicate exists (no record mentions escrow). The record text and an attack-shaped
  confirmation plan are in the ledger. File it in `agent-harbor/issues/` when a place frees.

## Proposed amendments (not made: they need an owner's choice)

1. **#2, Website-IA claims firewall.** Either have §5 carry, per page, the S0→S1 artifacts of its
   pager and make the firewall require the named proof artifact, or create the evidence-tagged
   `Marketing/Ops/Claims.md` that agent-harbor `Spec-Writing.md` prescribes and gate publication on
   it. Choosing between them is the founder's call.
2. **#4, Pager B.** Drop the TEE-cloud parenthetical, as O1 requires, and say what keeps the
   Manager and scheduled tasks running with the laptop closed. I did not edit this, because O1
   implies that without the TEE, subscription credentials do not move to AH cloud machines. So
   "use metered fleet compute" may not be true for the Manager. Whether $9 Team includes any
   capacity is a pricing decision.
3. **#6, Product-One-Pagers.md and the `.Closed` variant.** Say which attribution every tier gets
   (30-day evidence, initiator identity) and which the Governed Agents add-on adds (SSO-verified
   human, role and grant linkage, export, retention). Pagers C, F and G should then match.
4. **#8 residuals in the contracts.** Schedule B names `cp-team` where Schedule A's seat SKU is
   `cp-pro`. Schedule A prices executors per minute, while §7.2 and Schedule B say per second.
   Schedule B does not say how a mid-period seat change counts. Program §7.2 could point at
   Schedule B's formula.
5. **Side observation (#9 checker):** `specs/Platform-Commercial.md` says "Executor metering grain
   is per-minute everywhere", while Pager D, Website-IA and Schedule B say per second. I did not
   file it (it is outside the batch's findings) and did not check it for duplicates.

## What only a live run or an operator can settle

- #1: whether any caller of `TeamState::add_member` (the M7 share commands) checks the fetched key.
  If none does, the attack-shaped test in the record should fail today, and severity should rise to
  `high` (the checker's rating). I appended this as evidence and did not change the record's
  `:severity: medium`, because appending must leave the existing text as written.
- #7: the attack-shaped escrow test in `crates/ah-vault`.
- #3 and #5: business decisions, stated under `## Decision needed` in each record.
- #2 and #4: the founder's choices listed above.

## Process notes

- `ah lint` 0.6.17-dev rejects `:status: provisional`. It fails on the existing agent-harbor record
  for that reason alone, so the "run `ah lint`" step cannot pass for any provisional `.org` record
  (friction note).
- Platform records passed prettier and markdownlint-cli2 with the parent configs. I ran the
  binaries from `~/ah/agent-harbor/node_modules/.bin`, read-only, with Node from the Nix store.
  **cspell checked 0 files**: the platform `.cspell.json` imports `../.cspell.json`, which a
  standalone clone lacks. Spelling is not verified.
- The pushes came from fresh blobless clones with no hooks installed. `--no-verify` was neither
  needed nor used. `repro check` did not run, because the full pre-push setup that `AGENTS.md`
  describes was not present. Every commit is docs-only (friction note).
- Checker independence: two checkers were re-used, one claim at a time. Each was told every new
  claim was unrelated, and neither saw the answers. Friction notes are in
  `friction-notes-ahp-b2.md`.
- No online reviews were run. No builds or tests were run.
