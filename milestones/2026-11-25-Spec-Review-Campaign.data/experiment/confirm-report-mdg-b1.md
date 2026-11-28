<!-- cspell:disable -->

# Report: mdg-b1 (metacraft-dev-guidelines, spec-review campaign), 2026-11-28

STAGE A DONE, STAGE B DONE, STAGE C DONE, STAGE D DONE, STAGE E DONE, STAGE F DONE.

## Placement and preflight

- Owning repository of every cited document: `metacraft-labs/metacraft-dev-guidelines` (private, admin), mainline `latest`, read at `120617c`. The bundles were read at `0709926`. None of the cited files changed between the two commits (`git diff --stat 0709926 120617c -- policies/` touches only `agents-landing-queue.md` and `ci-shared-dev-env.md`).
- Tracker: `metacraft-labs/metacraft-pm` `issues/` (private, admin), `latest`, starting at `564261e`. Basis: dev-guidelines `policies/recording-issues.md` § "Which repo" (cross-repo infrastructure goes to metacraft-pm, and so does a repository whose governing pm repository cannot be named), plus 6 existing records that already observe metacraft-dev-guidelines. The sidecar `repos/metacraft-dev-guidelines.md` names no governing repository (friction note).
- Both clones are blobless with full history (`is-shallow-repository` = false). Records use metacraft-pm's Markdown shape, following the other 2026-11-28 campaign records.
- Public/private: both repositories are private, so the records quote private policies freely. Nothing went to a public repository.

## Counts

|                                             | n                                                                                 |
| ------------------------------------------- | --------------------------------------------------------------------------------- |
| Findings checked                            | 10                                                                                |
| Held                                        | 5 (F3, F5, F6, F7, F8)                                                            |
| Held in part                                | 3 (F1, F2, F4)                                                                    |
| Rejected                                    | 2 (F9, F10)                                                                       |
| Duplicates                                  | 0                                                                                 |
| Filed as provisional                        | 5 (F1, F8 `provisional`; F3, F4, F6 `provisional (awaiting decision)`)            |
| Moved to open (by comparison over the text) | 3 (F2, F5 `open`; F7 `open (awaiting decision)`)                                  |
| Specs changed                               | 1 (F2)                                                                            |
| Plans filed                                 | 0. The F2 gap was appended to an existing record instead (below)                  |
| Waiting in the ledger                       | 0 (`ledger-waiting.json` is empty; 5 unconfirmed records against the bound of 10) |

**Precision** (held ÷ checked): 5/10 = 0.50 counting only full holds, and 8/10 = 0.80 counting holds in part. Every check corrected or narrowed its finding, or confirmed it with severity lowered: the finder rated F1 CRITICAL and the others HIGH, and the checkers rated every finding that held `medium` (F4 `low`).

Checkers: one fresh general-purpose sub-agent per finding, at most two running at a time. Each worked in its own working copy (`work/check-a`, `work/check-b`) and had only the finding's text and the two repositories. They made 5 to 10 tool calls each. Verdicts and quotes are in `checks.json`.

## Findings

| F   | Title (short)                                              | Verdict       | Kind / sev             | Record (metacraft-pm `issues/`)                                                                                        | Commit    | Status now                         |
| --- | ---------------------------------------------------------- | ------------- | ---------------------- | ---------------------------------------------------------------------------------------------------------------------- | --------- | ---------------------------------- |
| F1  | Installer bootstrapper unauthenticated before execution    | holds in part | design / medium        | `2026-11-28-the-install-one-liner-runs-a-bootstrapper-that-nothing-authenticates-before-it-executes.md`                | `994ba9f` | provisional                        |
| F2  | Generic reconciliation fast-forwards promotion destination | holds in part | contradiction / medium | `2026-11-28-reconciling-divergent-branches-fast-forwards-a-promotion-destination-past-unpromoted-work.md`              | `c2ceef0` | open → closed as fixed (`6108989`) |
| F3  | Tier-2 split cuts the business/queue transaction           | holds         | gap / medium           | `2026-11-28-a-tier-2-functional-split-takes-the-queue-out-of-the-business-transaction-with-no-replacement-protocol.md` | `f4a770e` | provisional (awaiting decision)    |
| F4  | Release branch has no path to `stable`/tag                 | holds in part | gap / low              | `2026-11-28-the-branching-policy-does-not-say-how-a-release-branch-reaches-stable-or-a-tag.md`                         | `9aadd70` | provisional (awaiting decision)    |
| F5  | Key-compromise runbook needs the unbuilt root/KMS          | holds         | contradiction / medium | `2026-11-28-the-licence-key-compromise-runbook-relies-on-a-root-and-a-key-management-service-that-are-not-built.md`    | `1885da4` | open                               |
| F6  | Tier-3 rebalance has no single-writer cutover              | holds         | gap / medium           | `2026-11-28-the-tier-3-rebalance-requires-no-single-writer-cutover.md`                                                 | `0522091` | provisional (awaiting decision)    |
| F7  | External-red exception vs required-checks rule             | holds         | contradiction / medium | `2026-11-28-the-external-red-promotion-exception-contradicts-the-rule-that-required-checks-pass-before-dev.md`         | `243e98e` | open (awaiting decision)           |
| F8  | Dead-man switch misses the ntfy bridge/delivery            | holds         | design / medium        | `2026-11-28-the-alerting-dead-man-switch-does-not-cover-the-ntfy-bridge-or-ntfy-delivery.md`                           | `b4f4b36` | provisional                        |
| F9  | Reclamation proof not bound to the work's lifetime         | does not hold | —                      | —                                                                                                                      | —         | —                                  |
| F10 | Mainline guarantees not established by adoption state      | does not hold | —                      | —                                                                                                                      | —         | —                                  |

The tracker went `564261e..b4f4b36` (8 records, one commit each) and then `b4f4b36..6108989` (closing F2). Both pushes were plain fast-forwards. No hook is installed in a fresh clone, so nothing was bypassed and nothing ran automatically. Checks run by hand: markdownlint-cli2 over all 491 files (9 errors, all pre-existing, none in the new records), `typos` on the 8 records (rc 0), and `check-links` (no error in the new records; the 54 errors are pre-existing).

**Rejections.**

- **F9.** The cited section names the claimed hazard itself ("The work it launched may still be running, so releasing its reservation could hand the same resource to a second tenant") and treats an unknown answer as "still held". What remains is below the bar.
- **F10.** Both cited documents state the gap and the interim rule themselves ("Until a repository declares its required checks, "green checks" is a discipline of the person landing, not a rule GitHub enforces."). The adoption is already tracked: infra `DEFERRED.md` item (h), and the metacraft-pm issues `2026-10-04-runquota-dev-does-not-declare-required-ci-checks.md` and `2026-10-17-twelve-agents-to-dev-promotions-...`.

**Confirmation (Stage D).** F2, F5 and F7 were demonstrated by `grep` comparisons over the documents. The commands and their output are in each record's Evidence section. F3, F4 and F6 are text-only gaps with no implementation behind them (no service is at Tier 2 or 3, and no release branch is cut from `dev`). They are marked awaiting decision, with a `## Decision needed` section. F1 and F8 need running software and stay provisional with their plans: an attack-shaped installer test, kept as a patch in the private tracker, and a VM test of the alert stack with the bridge or ntfy blocked. Nothing was built or run on this host.

## Spec change and gap

- **F2.** metacraft-dev-guidelines `cff5b37` on `latest` (`120617c..cff5b37`), `policies/branching-policy.md` only: "docs(policies): reconcile a promotion pair in one direction only".
  - What it adds: a "promotion pair is reconciled in one direction only" paragraph in § Reconciling Divergent Branches, and a "Promotion pair" column in the § Which case you are in table.
  - What it rewords: the reasoning for step 3, the compliance-matrix "Divergence" row, and the pointer in the rebase section.
  - Checks: markdownlint reports 0 findings for the file before and after; check-links reports 0 in-repo broken links (budget 0). The repo-wide markdown budget cannot be reproduced with the nixpkgs linter (friction note).
  - No status marker was added.
- **F2 gap.** metacraft-pm `6108989` deletes the F2 record as fixed and appends a dated entry to the existing `2026-10-01-merge-only-promotions-lack-a-final-branch-synchronization-path.md`. What stays open is Package Distribution § 12 step 5 ("fast-forward `stable` to the tag"), which still moves `stable` outside a promotion pull request, together with the operator's request for identical tips. Both already wait on that record's operator decision. No milestones plan was filed: the remaining work is a decision, not a sequence of deliverables.

## Proposed amendments (not made)

- **F5, `license-signing-operations.md` § Key compromise.**
  - Step 4 would say what the implemented arrangement can do: ship rebuilt binaries whose keyring retires or revokes the key, while installations that are not rebuilt keep trusting it.
  - The root-signed keyring update would move to the per-product section's procedure.
  - The risk acceptance in step 4 and in § No binary expiry would name the actual protection of an agenix-decrypted raw seed, not a key-management service.
  - Not made because it changes the stated basis of an owner's risk acceptance (decision of 2026-10-14). The owner should restate it.
- **F7.** Either `branching-policy.md` § `dev` and § Landing on PR-Gated Mainlines adopt the 2026-11-11 external-red exception (answer A), or the guide's section is reduced to how to record and fix an external cause (answer B). The owner chooses. Note that the project's order of authority points both ways.

**Corrections below the bar** (one list per document):

- `code-quality-guidelines.md` § Reclaim What a Dead Client Held: "a pid that is gone" should name whose PID it is, and say that a process-tree identity (a cgroup or job object) proves the work ended, since descendants survive their parent and PIDs get reused.
- `how-to-promote-agents-to-dev.md` Step 4: "Its tree is the one CI tested, because the checks ran on the up-to-date merge" holds only if the lander confirmed the branch was up to date. Say so.

## What only a live run or an operator decision can settle

- **Live runs:** F1, serving an altered `/sh` to the advertised one-liner, kept as a patch in the private tracker. F8, the standard alert stack with the bridge blocked and then ntfy blocked.
- **Operator decisions:**
  - F3: which protocol replaces the cut transaction.
  - F4: how a release-branch release is published.
  - F6: whether the policy prescribes the invariant only or the mechanism too.
  - F7: which text governs.
  - F5: restating the risk acceptance.
  - The F2 remainder, already in the 2026-10-01 record: an authorized path for `stable` after a release.
- **Manifest:** `repos/metacraft-dev-guidelines.md` names no governing pm repository. Under `recording-issues.md` that is a manifest defect. It is not filed: it is outside this batch.

## Leftovers

Working copies are kept under `~/spec-review-filing/mdg-b1/work/`: `main`, `pm`, `check-a` and `check-b`, about 44 MB in total. They can be deleted. The deleted-issue read-back is at `/tmp/claude-1013/-home-zahary-spec-review-filing-mdg-b1/715b6c82-054e-4c25-9abd-1e2510ed1ad7/scratchpad/deleted.x6ob`. No background process is running.
