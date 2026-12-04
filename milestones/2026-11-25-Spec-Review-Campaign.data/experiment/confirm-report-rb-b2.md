<!-- cspell:disable -->

# Filing report: batch rb-b2 (reprobuild-specs: rb-cli-surface, rb-commercialization-strategy, rb-cra-marketing-legal)

> Manager-only document. It names a private repository and private paths. Do not paste it into a public tracker.

2026-11-28. STAGE A DONE, STAGE B DONE, STAGE C DONE, STAGE D DONE, STAGE E DONE, STAGE F DONE.

## Where the records went

- Every cited document is in `reprobuild-specs`, renamed `reprobuild-pm` (precedent `filing-report-reprobuild.md`). The bundles' commit `c40c09c3` is an ancestor of `reprobuild-pm` `latest`. Tracker: `reprobuild-pm/issues/` (Markdown, `| | |` header table). The repository is **private** (`gh repo view`: `PRIVATE`, permission `ADMIN`). Nothing was written to a public repository; the reprobuild checkout was only read.
- Fresh clone, full history (`--filter=blob:none`, not shallow), mainline `latest`, direct fast-forward push. There are no managed hooks in the clone. One push after a rebase over 6 new upstream commits that touched none of my files: `eac81039..0fde66bc`, and `git ls-remote` equals local HEAD `0fde66bc`.
- Read at `latest` = `d0196415`. Of the cited documents, only `spec/CLI/test.md` and `spec/CLI/build.md` changed since the bundle commit. The checkers read the head.
- Code was read, not built or run, at reprobuild `origin/agents` `30f88b48a2`.

## Counts

|                                                                                   |                                                                                                                   |
| --------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| Findings checked (`file_first`)                                                   | 10                                                                                                                |
| Held                                                                              | 7 (F1, F3, F4, F5, F6, F7, F10)                                                                                   |
| Held in part                                                                      | 3 (F2, F8, F9)                                                                                                    |
| Rejected                                                                          | 0                                                                                                                 |
| Held but below the bar (not filed)                                                | 2 (F3, F10)                                                                                                       |
| Duplicates (evidence added to an existing record)                                 | 1 (F7)                                                                                                            |
| New records filed                                                                 | 7 (F1, F2, F4, F5, F6, F8, F9)                                                                                    |
| Filed as provisional                                                              | 0 at filing. Now 1: F4's record became provisional when the spec fix left only the code gap                       |
| Moved to / filed as open (demonstrated by a calculation or a document comparison) | 7 at filing. 6 remain `open` (F1, F2, F5, F6, F8, F9); 4 of these are `open (awaiting decision)` (F1, F2, F6, F9) |
| Specs changed                                                                     | 2 (F4: `watch.md`, `why.md`, `README.md`; F7: `store/copy.md`)                                                    |
| Gaps filed after a spec change                                                    | 2, as issues, no plans: F4's rewritten record; F7's code half in the existing store-copy record                   |
| Plans filed                                                                       | 0                                                                                                                 |
| Waiting in the ledger                                                             | 0 (`ledger-waiting.json` is empty)                                                                                |
| Precision                                                                         | 10/10 held at least in part (1.00); 7/10 held as written (0.70); 8/10 cleared the bar (0.80)                      |

Checker verdicts, with the corrections each checker made, are in `checks.json`. There were two checkers, each with its own clone. Each got only the finding text and the repositories. Checker 1 took the six business/CRA findings, checker 2 the four CLI findings.

## Records and commits (reprobuild-pm `latest`, all pushed)

| F        | Record (`issues/`)                                                                                                                                  | Status now                               | Commit                                           |
| -------- | --------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------- | ------------------------------------------------ |
| F1       | `2026-11-28-the-cra-early-warning-sla-counts-business-hours-from-confirmation-so-it-can-end-after-the-24-hour-deadline.md`                          | open (awaiting decision)                 | `9bcffa56`                                       |
| F2       | `2026-11-28-a-certifying-repro-test-under-strategy-or-lock-still-rewrites-and-stages-the-committed-locks.md`                                        | open (awaiting decision)                 | `1a4068bf`                                       |
| F8 (+F3) | `2026-11-28-option-e-is-said-to-guarantee-positive-unit-economics-on-every-run-against-a-fixed-server-cost.md`                                      | open                                     | `3a9efd4b`                                       |
| F4       | `2026-11-28-repro-watch-takes-its-watched-set-from-cache-evidence-that-measure-none-turns-off.md`                                                   | provisional (code half; macOS test plan) | `9574d732` (filed open), rewritten in `6b09ff91` |
| F6       | `2026-11-28-the-cra-psirt-service-promises-severe-incident-reporting-but-every-mechanism-starts-from-an-exploited-cve.md`                           | open (awaiting decision)                 | `838d85ac`                                       |
| F9       | `2026-11-28-the-psirt-loop-submits-reports-to-enisa-while-the-quote-says-the-vendor-never-files.md`                                                 | open (awaiting decision)                 | `b55bdf62`                                       |
| F5       | `2026-11-28-the-scrutiny-calls-the-option-e-sandbox-price-3x-above-market-by-reading-a-per-sandbox-rate-as-per-vcpu.md`                             | open                                     | `743bc7ea`                                       |
| F7       | existing `2026-11-12-repro-store-copy-misses-references-embedded-in-binaries-so-copies-silently-depend-on-the.md` (evidence entry dated 2026-11-28) | provisional (unchanged)                  | `9247137a`, quote update in `0fde66bc`           |

Spec changes:

- `6b09ff91` `spec(CLI): watch collects its dependency evidence whatever --measure selects`. Applies README's normative rule ("if anything in the correctness path consumes the data, it is inherent, not a category") to watch.
- `0fde66bc` `spec(store): repro store copy follows the prefix references the index records`. Brings copy.md into line with the 2026-11-23 `prefix_references` amendment that gc.md already follows.

Each spec commit is path-limited and also carries the rewrite of its issue record. Neither touched a status line. copy.md's status stays "Draft design", and the other pages have none.

Lint of the new and changed records: markdownlint-cli2 clean for these files (it reports only errors in pre-existing files), typos clean, lychee offline 17/17 links OK. These tools came from `nix shell nixpkgs#...`. They are not in the repository's dev shell here. `ah lint` does not apply: the records are `.md`, not `.org`.

## Demonstrations (stage D)

- F1: a script adds 8 business hours (Mon–Fri 09–17) to a confirmation time. Friday 16:00 gives 72 h elapsed, Wednesday 12:00 gives 24 h, against a 24 h deadline from awareness. `grep -i aware` over `Research/CRA-Compliance/` finds nothing.
- F5 and F8: arithmetic over the documents' own figures. Like for like, a sandbox costs $0.1656 (2 vCPU/4 GiB) or $0.3312 (4 vCPU/8 GiB) per hour at the comparator's rates. After the recommended 3x cut the margin is 9.4%. Break-even occupancy is 9.0% (27.1% after the cut).
- F2, F4, F6, F9: greps that show the conflicting passages standing together, or the absence of any reconciling rule. The commands and outputs are in each record.
- F4's runtime consequence and F7's code half need running software (watch is macOS-only; `repro store copy` needs a reprobuild build). Each record carries a test plan. Nothing was built.

## Search for existing records

- Open records: grep of `issues/` on topic words, then reading the candidates. That found the F7 duplicate and two related records cross-referenced from F2.
- Resolved records: names of all 1,726 deleted issue files, then a content grep of the last version of 1,699 of them (33 could not be read from the parent commit). There were no duplicates. The `git log -S` pickaxe was too slow in the blob-less clone and was killed (friction note).
- F10's sharded-certification part is already in `2026-11-12-sharded-ci-can-never-produce-the-named-certificates-it-is-said-to-issue.md`.

## Not filed

- **F3** (Agent-Driven-Bootstrapping §3 break-even line uses a $99 State Cloud plan that Option C does not list; $195 baseline vs 5×$40 leaves $5): held, below the bar. It is recorded as a related correction inside the F8 record.
- **F10** (`repro certify` exits 0 when it withholds the certificate): quotes accurate, but this is a deliberate, documented choice, and the project's own gates check coverage themselves. Below the bar. A design proposal for the owner: a strict mode or a distinct exit code for automation.

## Proposed amendments I did not make (need an owner decision or are commercial)

- F1, `Quote-And-SLA.md` §4/§7: early-warning SLA in elapsed hours from awareness, distinct case timestamps, reserved customer time, escalation for late cases. Options A/B/C are in the record.
- F2, `test.md` §"Test Certificates": either `--strategy` and an alternate `--lock` certify nothing and add no lock-update node, or the certificate binds the lock actually built from.
- F3 and F8, `Agent-Driven-Bootstrapping.md` §1.2/§3: reword "guaranteeing positive unit economics on every run" as a condition on occupancy, and fix the break-even line to Option C's real prices.
- F5, `Reprobuild-Options-Scrutiny.md` §2-E/§3/§5: like-for-like comparison, and drop "repriced ~3x down" unless that comparison supports it. Also `Deep-Dive-Option-E` §5.2: price the 4 vCPU/8 GB sandbox the tier sells. The scrutiny is a dated research report, and its conclusions feed the roadmap ranking, so I did not rewrite it.
- F6, `Managed-PSIRT-Service.md` §2–3 and `Quote-And-SLA.md` §3–4: either a severe-incident case type or narrow the scope, and name the start event of each SLA clock.
- F9: decide who submits (customer, or the service as an authorised submitter), and bind the approval to the exact content.

## What only a live run or an operator decision can settle

- **Operator: the 10-issue bound.** The tracker already holds well over 100 `provisional` records from before the campaign. I counted only this campaign's unconfirmed records (now 1). If the literal reading was meant, F4's record should move to the ledger. See friction notes.
- **Owner decisions:** F1, F2, F6, F9 (`* Decision needed` in each). Also the commercial edits listed above.
- **Live runs:**
  - F4 on macOS: `repro watch --measure=none` on an all-cache-hit fixture, then edit an input, then expect a second cycle.
  - F7: a reprobuild test that copies a relocated prefix with a `prefix_references` row.
  - F2: e2e `repro test --strategy=lowest` with a moved sibling pin, asserting `repro.lock` and the git index are unchanged.
  - F8's "3x oversubscription without degradation" claim needs a benchmark once sandboxes exist.
- **Not verified here (no web access, by rule):** the CRA Art. 14 text, cited from knowledge in F1 and F6; the comparator prices E2B/Daytona in F5; ENISA's submission interface in F9.

## Cleanup

Scratch clones and helper files are under the session scratchpad (`pm`, `ck1`, `ck2`, `bh.py`, `econ.py`, `rcs.nim`, `deleted-*.txt`). Nothing was written in this directory except `checks.json`, `ledger-waiting.json`, `friction-notes-rb-b2.md` and this report. No background process of mine is left running.
