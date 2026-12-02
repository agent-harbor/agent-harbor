<!-- cspell:disable -->

# Report: batch rb-b5 (reprobuild-specs → reprobuild-pm)

> Manager-only. It names private paths and a private repository.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Where the records went

- Every document in `file_first` is in `spec/` of **reprobuild-pm** (private; `reprobuild-specs` is its old name, renamed 2026-10-02). Its tracker is its own `issues/` (AGENTS.md: "Our own software … goes in `issues/` here"), with mainline `latest` and direct push. This is the same placement as `precedent/filing-report-reprobuild.md`.
- I made a fresh full-history blobless clone (`--filter=blob:none`, no `--depth`). The repository has no managed hooks, so no gate refused anything and nothing was bypassed. There were two pushes, each a fast-forward on the first attempt; `git ls-remote` equalled local HEAD after each.
- Nothing was written to any public repository. The public reprobuild was read only, through the checkers' blobless clone and the existing `~/m/reprobuild` checkout.

## Counts

|                                                   | n                                                                       |
| ------------------------------------------------- | ----------------------------------------------------------------------- |
| Findings checked (`file_first`)                   | 10                                                                      |
| Holds                                             | 2 (P3, P5)                                                              |
| Holds in part                                     | 8 (L1–L5, P1, P2, P4)                                                   |
| Does not hold                                     | 0                                                                       |
| Duplicates (evidence added to an existing record) | 2 (L1, P1)                                                              |
| Filed as new records                              | 8                                                                       |
| Of those, left `provisional`                      | 6 (L2, L4, L5, P2, P3, P4)                                              |
| Moved to `open` (demonstrated by comparison)      | 2 (L3, P5)                                                              |
| Specs changed                                     | 1 (for P5)                                                              |
| Gap plans filed                                   | 1 (the P5 record's "what remains" section; no separate milestones file) |
| Waiting in the ledger                             | 0 (`ledger-waiting.json` is `[]`; the bound of 10 was not reached)      |

**Precision:** the checkers upheld 10 of 10 findings, counting partial holds (1.0). Only 2 of 10 held exactly as written (0.2). Severity was the most common correction: every HIGH became Medium, except L5, which became Low.

What "in part" corrected:

- **L1:** the gap is real but is the open remainder of an existing record.
- **L2:** §14.5 says nothing about mixed-tier closures. It does not forbid a join, so the finding is a gap, not a contradiction with a stated rule.
- **L3:** the backend is a sha-keyed records tree, not one named file. The existing test does assert a clean tree, but only for a backend outside the repo. The kind is a contradiction between §13.1 and §8.1.
- **L4:** severity only.
- **L5:** this is a recorded, dated decision (2026-11-23), and every remote in use is HTTPS, so Low.
- **P1:** the finding says "every top-level Nim value"; the rule covers top-level `let`/`var` of `build:` only, and production exports fewer. Thin-interface mode is Draft.
- **P2:** the spec's `default(T)` sentence is stale, because production raises `ValueError` on an early read. The declaration-time snapshot and the lack of a reset stand.
- **P4:** §"Targets And Aggregates" already states the outcome (a MUST). What is missing is the mechanism and the rule for when a loop body counts as independent.

## Records (reprobuild-pm `latest`, all pushed)

| Finding  | File under `issues/`                                                                                                                              | Status                                       | Commit                             |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------- | ---------------------------------- |
| L2       | `2026-11-29-ci-reads-one-lock-source-per-project-so-a-team-project-with-public-siblings-has-no-specified-read-path-for-half-its-pins.md`          | provisional                                  | `e4405596`                         |
| L3       | `2026-11-29-a-routed-committed-file-backend-inside-the-repo-is-written-by-post-commit-although-in-tree-backends-are-pre-commit-only.md`           | open (decision needed)                       | `c239bc20`                         |
| L4       | `2026-11-29-the-gate-closure-walks-a-pinned-siblings-own-lock-so-a-clone-only-pin-pulls-in-the-closure-it-excludes.md`                            | provisional                                  | `89677a24`                         |
| L5       | `2026-11-29-the-lock-url-rewrite-turns-ssh-and-git-remotes-into-https-urls-that-may-not-exist-and-merges-port-distinct-repositories.md`           | provisional (challenges a recorded decision) | `672d197b`                         |
| P2       | `2026-11-29-a-cross-project-build-binding-is-published-at-its-declaration-and-never-reset-so-a-consumer-can-read-a-superseded-value.md`           | provisional                                  | `940c4a89`                         |
| P3       | `2026-11-29-the-approach-c-example-depends-on-a-producer-through-a-string-path-that-no-rule-turns-into-a-dependency.md`                           | provisional                                  | `b7e46817`                         |
| P4       | `2026-11-29-per-member-refresh-does-not-say-how-the-parent-fragments-aggregate-and-child-lists-follow-a-membership-change.md`                     | provisional                                  | `91643d1f`                         |
| P5       | `2026-11-29-a-build-reference-to-a-project-outside-uses-is-accepted-though-the-composition-milestones-that-promise-its-rejection-are-complete.md` | open                                         | `b49a274f`, gap section `24cd512a` |
| L1 (dup) | `2026-11-12-workspace-lock-names-two-different-artifacts-and-named-locks-are-invisible-to-hooks-ci-and.md` (dated section added)                  | unchanged (provisional)                      | `3f4bcd4a`                         |
| P1 (dup) | `2026-11-12-build-body-bindings-are-exported-by-default-which-breaks-the-interface-boundary.md` (dated section added)                             | unchanged (provisional)                      | `8148a4d4`                         |

**Spec change:** `ee045158` edits `spec/Project-Composition-And-Edge-References.md`. It states the rule that a build reference to a project outside the consumer's `uses:` is a compile error, removes the open item that rule replaces, and splits the Status line: Implemented for the reference surface, Draft design for the rejection, with the wording marked "Proposed … not yet approved". The status check (`tools/check_spec_status_lines_use_taxonomy.py`) does not flag the file. That check fails repository-wide on 4 other specs that were already failing before this change.

The tip is `24cd512a`. Verdicts for all 10 findings are in `checks.json`.

## Search for duplicates

I searched the open `issues/` with grep on each finding's key terms, and the deleted-issue history (`git log --diff-filter=D --name-only -- issues`, 1839 paths). Two findings are duplicates (L1, P1). The related records I found are cross-referenced in the new ones:

- closed: `…post-commit-hook-still-refreshes-the-in-tree-lock` (L3), `…lock-refresh-records-a-siblings-local-origin-url…` (L5), `…push-of-a-repo-in-another-partition…` (L2);
- open: `…record-store-projects-have-two-locks-for-one-commit` (L2), `…a-certifying-repro-test-under-strategy-or-lock…` (L1).

## Proposed amendment (not made: needs the owner)

- **L3:** `Unified-Locking-And-Hooks.md` §8.1/§11 should say what happens to a committed-file route whose path is inside a repository it records for. **A:** refuse it at route load and in `repro health`. **B:** key the record by the parent commit and write it at pre-commit. The records are keyed by the commit's sha, which does not exist yet at pre-commit, so §13.1's rule does not carry over directly. That is why I did not choose.
- **L5, L2, L4, P2, P3, P4:** each record carries a "Proposed" expectation. None was written into a spec, because those findings are still provisional.

## What only a live run or an operator decision can settle

- **Live runs:** the confirmation tests in the six provisional records and in L3 (each record names the test, its assertions and its control). I ran none on this host.
- **Owner decisions:**
  - L3's remedy (A or B).
  - Whether the 2026-11-23 URL decision stands (L5).
  - The four-option decision already pending in the L1 record and the three-option decision in the P1 record.
  - Approval of the Proposed `uses:` wording in `ee045158`.
  - Whether M3 item 5 in `milestones/Project-DSL-Composition.milestones.org` should be reopened. I did not edit the milestone.
- **Code not read:**
  - reprobuild's `clone-siblings` path (L2).
  - `CommittedFileLockStore` (L3).
  - `developSetClosure` (L4): if it already stops at `pinned:` entries, L4 needs only a spec correction.
  - The `shell(...)` lowering (P3).
  - The engine refresh code (P4).

## Process notes

- **Locking findings' text:** the five locking-cluster candidates had empty `fields`. I took each finding's own Problem, Trigger and Fix from the answers file by number and gave the checkers nothing else.
- **Checkers:** two, each with its own clones. One checked L1–L5, the other P1–P5.
- **Bound:** "no more than 10 unconfirmed issues for this project in total" was applied per batch, because the tracker already holds 181 provisional records.
- **Code reads:** where a record cites code at `30f88b48a2`, that is the existing full checkout `~/m/reprobuild` at its `origin/agents`. I used it because `git grep` in the blobless clone stalled.
- **Friction notes:** six entries in `friction-notes-rb-b5.md`.
- **Cleanup:** the scratch clones are removed after this report (see below).
