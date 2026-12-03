<!-- cspell:disable -->

# Report: batch r9mdg (metacraft-dev-guidelines, cluster policies-ci-build-nix)

Date 2026-11-30. Spec read at metacraft-dev-guidelines `latest` `88c2abddca`. That is the bundle's commit and also the mainline head, so no quote moved. The tracker is `metacraft-labs/metacraft-pm` `issues/`, branch `latest`, which is private. That follows the placement rule and the precedent: dev-guidelines has no `issues/` folder and its sidecar names no governor. Both commits were pushed as a plain fast-forward, `b4cd952..109f6a8`, with no hook and no `--no-verify`.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no spec edits) · STAGE F DONE

## Counts

|                                                    |                                                                   |
| -------------------------------------------------- | ----------------------------------------------------------------- |
| Checked                                            | 10 (two independent checkers, five claims each, own clones)       |
| Held                                               | 2 (1, 8)                                                          |
| Held in part                                       | 7 (2, 3, 5, 6, 7, 9, 10)                                          |
| Rejected                                           | 1 (4)                                                             |
| Duplicates (evidence added to the existing record) | 4 (2, 3, 6, 7)                                                    |
| Filed as provisional                               | 0 (the bound was already reached)                                 |
| Filed `open` from a comparison                     | 1 (5), status `open (awaiting decision)`                          |
| Moved to open                                      | 0 provisional records (5 went straight to open on its comparison) |
| Specs changed                                      | 0                                                                 |
| Plans filed                                        | 0                                                                 |
| Waiting in the ledger                              | 4 (1, 8, 9, 10) → `ledger-waiting.json`                           |

**Precision:** 9 of 10 checked held fully or in part, which is 0.9. Counting only full holds, it is 2 of 10, which is 0.2. Four of the nine were already in the tracker from earlier rounds of this same cluster.

**Bound:** before this batch the tracker already held 11 unconfirmed records observed in metacraft-dev-guidelines: 6 `provisional` and 5 `provisional (awaiting decision)`. So no provisional record could be filed.

## Per finding

| #   | Verdict                                                                                                                                                                                                                                                                                                                                    | Disposition                         | Record / commit                                                                                                                           |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | holds (design, high). The App PEM is a secret in every consumer repository. Any job that receives it can mint org-wide tokens.                                                                                                                                                                                                             | ledger                              | —                                                                                                                                         |
| 2   | holds in part. The required matrices never request `ephemeral`, and Windows x64 lands on persistent runners while `eph-win-x64` is disabled. But `ephemeral` exists as an opt-in, and the outside-author harm needs a fork PR to reach the runner.                                                                                         | duplicate                           | `2026-11-29-the-ci-policy-lets-a-credentialed-pull-request-job-run-on-a-persistent-runner-with-no-trust-rule-by-event.md`, `109f6a8`      |
| 3   | holds in part. The example contradicts the rule, and `clone-siblings` implements the example. But the default committed-lock path is correct, no repository uses record-store, and a merge-group run fails by name.                                                                                                                        | duplicate                           | `2026-11-28-the-record-store-example-resolves-siblings-from-a-commit-other-than-the-one-under-test.md`, `109f6a8`                         |
| 4   | **does not hold.** The `agents` gate is the pre-commit check set only. Required CI at promotion forbids the skip ("In CI the same skip is permitted only in a job declared non-gating"). Trusting local tests through certificates is marked as a later addition in `branching-policy.md`. The predecessor record was closed in `3357d86`. | rejected                            | —                                                                                                                                         |
| 5   | holds in part. §3.3 requires `pins.yml` on PRs into and pushes to `agents`; "No CI on `agents`" and the 2026-09-29 operator decision forbid that. The `pins.yml` on `dev` follows §3.3. The overstated part: `pins-gate` still gates the promotion into `dev`.                                                                             | **new, `open (awaiting decision)`** | `2026-11-30-the-reprobuild-pin-bump-runs-pins-yml-on-agents-which-the-fleet-policy-forbids.md`, `d12fb7c`                                 |
| 6   | holds in part. The hosted-runner ban contradicts the mode switch, and the devops-modules chooser always sends public repos to hosted runners (S2-D1). The private-repo / org-variable half does not hold: `gh api orgs/metacraft-labs --jq .plan.name` prints `team`, so the "Free plan" sentences at lines 1708 and 1886 are stale.       | duplicate                           | `2026-09-24-ci-runner-mode-policy-conflicts-with-hosted-runner-ban.md`, `109f6a8`                                                         |
| 7   | holds in part. Windows legs have no Nix for the mirror, a missing-credential run exits 0, and retention is 1 day in one place and 30 in another. The runner-death case was rejected as a limit of Actions.                                                                                                                                 | duplicate                           | `2026-11-29-the-prescribed-s3-mirror-fails-on-every-windows-leg-with-only-a-warning-while-the-github-copy-expires-in-a-day.md`, `109f6a8` |
| 8   | holds (gap, high). The policy specifies no redaction, reader authorisation or immutability. The infra runbook gives the CI key read+write on the whole `ci-artifacts` bucket, and object keys carry no repository namespace.                                                                                                               | ledger                              | —                                                                                                                                         |
| 9   | holds in part (design, medium). The Windows `SHA256SUMS` comes from the same release as the archive, so it is no trust root. The implementation's own comment says so. The "terminal, not a cache miss" part does not hold: a mismatch already fails the job.                                                                              | ledger                              | —                                                                                                                                         |
| 10  | holds in part (gap, medium). Only for an ambient directory on a persistent runner that the job's lock and clone list do not cover. Provisioned siblings are deleted, re-cloned and verified.                                                                                                                                               | ledger                              | —                                                                                                                                         |

## Stage D evidence (finding 5)

`grep -n` over `ci-shared-dev-env.md` finds lines 286–287 and 357–358, over `ci-workflow-standards.md` finds 551–554, and over `branching-policy.md` finds 1110, 1168 and 1405. In metacraft-github-actions `dev` `dd913dd`, `.github/workflows/pins.yml:71: branches: [agents, dev]` plus an unfiltered `pull_request:`. It is the only workflow there whose filter names `agents`. The repository's own trigger guard checks only that the mainline is named, so it passes today. The commands and their output are in the record.

## Stage E: spec commits and proposed amendments

No spec was changed. I was not confident of any edit:

- **Finding 5:** the fleet rule is the recorded decision, but the actions repository uses PRs into `agents` daily (PR #150) and the distribution procedure in metacraft-pm documents it. Whether to record an exception is the owner's call; the record's "Decision needed" lists both answers. Proposed amendment if the fleet rule governs: in §3.3, "A bump lands on that repository's `agents` under the local gates and is promoted to `dev`, where `pins-gate` (`pins.yml`) is a required check", and the cache and the Windows prerelease are filled "on each push to `dev` that changes the pin". The gap record would then be the same issue, since `pins.yml` drops `agents`. No test: a document and workflow-trigger decision.
- **Findings 2, 3, 6, 7** (existing records): each needs a decision, or a design that the checks did not settle:
  - 2 is already awaiting a decision.
  - 3: who creates a record for a PR merge commit is unspecified.
  - 6: decision S2-D1 is cited in code but recorded in no policy.
  - 7: which retention is right depends on how the Windows mirror is fixed.
- **Duplication found (DRY):**
  - The five-leg matrix is stated three times without `ephemeral`, and the Windows selector is spelled two ways (finding 2).
  - The hosted-runner ban appears four times against the one switch section (finding 6).
  - Retention is given in three places (finding 7).
  - The no-CI-on-`agents` rule is in both `ci-workflow-standards.md` and `branching-policy.md`, while the opposite bump procedure is in both `ci-shared-dev-env.md` §3.3 and the metacraft-pm distribution procedure (finding 5).

  The edit for each waits on the same decision as its record.

- **Stale text, proposed and not made:** "On Free, org-level secrets and variables reach public repos only" (`ci-workflow-standards.md` line 1708) and "the org is on the **Free** plan" (line 1886). The org is on Team. These sentences carry the rationale for per-repository secrets, so correcting them reopens that design choice. That is the owner's decision.

## Only a live run or an operator decision can settle

- **Finding 5:** fleet rule or a recorded `pins.yml` exception (operator).
- **Finding 2:** whether credentialed PR jobs must use `ephemeral` runners (operator; already in the record's "Decision needed"). Also whether fork PRs can reach self-hosted legs in any public repository (GitHub settings, not readable here).
- **Finding 6:** where S2-D1 is recorded, and which rule governs (operator).
- **Ledger findings 1, 8, 9, 10:** attack-shaped tests. Each one is an exploit until fixed, so it stays as a patch in this private tracker:
  - 1: a job holding the PEM mints a token for an unrelated private repository.
  - 8: a cross-repository read and overwrite in `ci-artifacts`, and a canary secret in an uploaded log.
  - 9: replacing both release assets together.
  - 10: a planted adjacent directory on a persistent runner.

  They are filed when the bound frees.

- **Bound question:** does `provisional (awaiting decision)` count toward the 10? The guide bounds questions separately; this prompt says "in total".

## pending push to reprobuild agents

None. This batch made no reprobuild commits. The fleet-wide hold (00:11–00:56 m4) affected nothing here: the only pushes went to metacraft-pm `latest`.

## Files

`checks.json` (all 10 verdicts with the checkers' full answers), `ledger-waiting.json` (4), `checkerA.json` / `checkerB.json` (raw), `friction-notes-r9mdg.md` (6 entries). Working clones are under `work.RsBF/`, `checkA.WmhB/` and `checkB.uTCi/`, all in this directory.
