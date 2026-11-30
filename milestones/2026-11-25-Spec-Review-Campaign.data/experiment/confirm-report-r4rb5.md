<!-- cspell:disable -->

<!-- cspell:disable -->

# r4rb5 report: reprobuild-specs (= reprobuild-pm), five clusters

> Manager-only. It names private repositories and paths.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Counts

|                                                                                                                                     | n                                                                                                                 |
| ----------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| Checked (one fresh checker per finding, two at a time, each in its own worktrees of reprobuild-pm `latest` and reprobuild `agents`) | 10                                                                                                                |
| Held                                                                                                                                | 0                                                                                                                 |
| Held in part                                                                                                                        | 5: F01, F03, F05, F08, F10                                                                                        |
| Rejected                                                                                                                            | 5. Does not hold: F04, F09. Already specified, reviewer miss: F02, F06, F07. Already specified, spec lags code: 0 |
| Duplicates                                                                                                                          | 2 (F01, F05): evidence added to the existing records                                                              |
| Held in part but already planned, not filed                                                                                         | 2: F03 (WR8-D3), F08 (HL-9)                                                                                       |
| Filed as provisional                                                                                                                | 0                                                                                                                 |
| Moved to open                                                                                                                       | 1 (F10, filed `open` straight away: the comparison was run before filing)                                         |
| Specs changed                                                                                                                       | 1 (F10: check.md and pull.md)                                                                                     |
| Plans filed                                                                                                                         | 0                                                                                                                 |
| Waiting in the ledger (`ledger-waiting.json`)                                                                                       | 0 (the bound of 10 was never reached)                                                                             |
| Precision                                                                                                                           | held / checked = 0/10. (Held + held in part) / checked = 5/10. Only one of the five (F10) gave a new record       |

## Where things went (Stage A)

- Every cited document is in **reprobuild-pm** (private, ADMIN). It is the old `reprobuild-specs`, renamed 2026-10-02 (`~/ah/account-limits/repos/reprobuild-pm.toml`, `previously = reprobuild-specs`). The bundle commit `01ef6fb7` is an ancestor of `latest`. Its tracker is its own `issues/` (`AGENTS.md`, precedent `filing-report-reprobuild.md`). The records use its Markdown header-table format. Nothing was written to a public repository.
- Clones: `work/reprobuild-pm` and `work/reprobuild` (`--filter=blob:none`, `is-shallow-repository` = false). Checks ran at pm `11a22a48` and filing at `17555dd7`, against reprobuild `agents` `6d7f9babc` and `dev` `fc789981f`.
- Duplicate search: grep of open `issues/` for each finding's key terms, plus `git log --diff-filter=D` and `git log -- 'issues/*<term>*'` for resolved records. Hits: F01 → 2026-11-17 kill-before-flush record. F05 → 2026-11-16 self-attested record. F02, F07 → earlier records closed by adding the riders the findings now quote (`fc97ebbe`, `9ebe9609`). F10 → the resolved hooks.md sibling (`79c95e70`).
- Push: direct fast-forward to `latest`. No hooks exist in the clone, and no `--no-verify` was used. Nothing went to the `agents` branch of any repository, so there is nothing **pending push to agents**.

## Per finding

| F                                                   | Review sev. | Verdict                                                                                                                                                                                                                 | Outcome                                           | Commit                             |
| --------------------------------------------------- | ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------- | ---------------------------------- |
| F01 Kill-before-flush graded Level 1                | CRITICAL    | holds in part (high, contradiction; reach is not the Linux default route; the IPC/external-content form is stronger than the undeclared-write one)                                                                      | duplicate, evidence added                         | reprobuild-pm `2b025e92`           |
| F02 Graph production is not an edge                 | CRITICAL    | already specified: reviewer miss. The section's own rider states it, Edge-Derived-Identities §6a designs the fix, and `ReproOS-Campaign-Completion.milestones.org` "M18: Graph production as a monitored edge" plans it | not filed                                         | —                                  |
| F03 Cache reads ignore recorded class/retention     | CRITICAL    | holds in part (low): a code divergence from §3.2. The spec already requires the stricter rule. Planned as `Warm-Runners-And-Layered-CI-Images.milestones.org` WR8-D3. No production caller sets a class today           | not filed (planned)                               | —                                  |
| F04 `repro test` certifies by default               | HIGH        | does not hold: operator decision of 2026-10-09 (Unified-Locking-And-Hooks §13.7.3). The opt-in fix was rejected in §13.7.4 C                                                                                            | not filed                                         | —                                  |
| F05 Pre-receive visibility is self-attested         | HIGH        | holds in part (medium, design): the spec disclaims the guarantee                                                                                                                                                        | duplicate, evidence added (awaits owner decision) | reprobuild-pm `ea1a5213`           |
| F06 Cache mapping omits observations                | HIGH        | already specified: reviewer miss. A non-normative comparison. Filesystem-Policy-And-Observed-Inputs §Absent path probe and Caching-Architecture specify it                                                              | not filed                                         | —                                  |
| F07 test/bench/lint aliases don't auto-enrol        | HIGH        | already specified: reviewer miss. The pages' riders and Build-Graph-Collections say so. Deferred to M3+ in `Spec-Implementation.milestones.org`                                                                         | not filed                                         | —                                  |
| F08 Pre-push gate can't parse participation records | HIGH        | holds in part (medium): only public-layer pushes that touch such a record. Planned as `Unified-Locking-And-Hooks.milestones.org` HL-9 (deliverable and named test, Q-E owner decision)                                  | not filed (planned)                               | —                                  |
| F09 "Provider execution" boundary                   | HIGH        | does not hold: Planner-Apply-Refresh-Model, Low-Level-Provider-Protocol §3.4 and Terraform-Provider-Host §3.4, §12 separate evaluation, observation and apply                                                           | not filed                                         | —                                  |
| F10 `repro check` flag contract                     | HIGH        | holds in part (low, contradiction): only the "as implemented" list contradicts its own preamble. The rest of the contract agrees                                                                                        | filed **open**, spec changed                      | record `80840d48`, spec `2d363a2c` |

All verdicts, quotes, defeaters and corrections are in `checks.json` (raw checker answers in `work/checks/F*.json`).

## Stage D

- F10 → `open`. The record's Evidence section holds the loop that compares each page's "Flags of" list with `repro <verb> --help` (repro 0.2.35), and its output. Check and pull were also read against `cli_description.nim` at `agents` `6d7f9babc`. Beyond the finding, the same comparison shows sync, switch, branch and push lists missing declared flags. The record covers all six pages.
- No record was left provisional by this batch.

## Stage E: spec commits and their gap records

| Commit                                                                                                   | Change                                                                | Gap record                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| -------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| reprobuild-pm `2d363a2c` `spec/CLI/check.md`, `spec/CLI/pull.md` § "Command-line flags (as implemented)" | the lists carry every declared flag, with the declaration's help text | None needed for these two pages: the code already matches (`subcmd "check"` and `proc pullFlags` at reprobuild `agents` `6d7f9babc`, and `--help` output in the record). `scripts/generate_cli_contract_fixture.py` gives the same fixture before and after. The four other pages are planned in the record itself: `issues/2026-11-29-six-cli-pages-list-fewer-flags-as-implemented-than-their-command-declares.md` §"2026-11-29: check.md and pull.md lists completed" |

DRY check of F10: the flags appear in the synopsis, the prose and the list by the repository's convention (CS-M6). The drift is guarded in principle by `t_cs_m6_spec_pages_match_declarations`, but that test reads flags from the whole page, so it did not catch the list. The record suggests a list-vs-help check. I did not restructure the convention.

The pushed records and the spec edit were not linted: `markdownlint-cli2`, `lychee` and `typos` are not on this host (friction note).

## Proposed amendments (not made)

1. **Riders that record the implementation state** (F02, F03, F07, F08). Under the operator's 2026-11-29 rule these belong in the milestone, and each already has one: Build-Engine-And-Scheduler §"Universal Edge-Based Execution" "Known gap … (campaign M18)" and its Bootstrap-order sentence → ReproOS-Campaign-Completion M18. Edge-Determinism §3.2 "Known gap(s) … WR8-D3" → WR8-D3. CLI/test.md, bench.md, lint.md "What the code does" and Build-Graph-Collections' rider → Spec-Implementation M3+. Unified-Locking-And-Hooks banner/§12 "remain OPEN" → HL-9 (Q-E itself is a legitimate open decision and stays). I did not remove them, for two reasons. Two of them are required by gates (`tools/check_graph_production_known_gap.py`, `tools/check_verb_alias_enrolment_gap.py`, in `lint-plan`). And the riders were added deliberately to close earlier issues. This needs an operator decision to retire the gates with the riders.
2. **Concept-Comparisons** (F06, F09, below the bar): the Bazel row "declared plus observed relevant inputs" could link to Filesystem-Policy-And-Observed-Inputs. The BuildXL row could say "project-provider (graph) evaluation".
3. **"campaign M18"** should name its file or use a namespaced ID (nine files have an M18).

## Only a live run or an operator decision can settle

- F01: the owner's choice of mechanism (option 1 = the review's fix) and the macOS/Windows confirmation test the record describes.
- F05: the owner's choice among options 1–4 of the 2026-11-16 record.
- F08: the Q-E decision (separate `participation/` namespace, schema discriminator, or neither). Also whether `metacraft-manifests` is a public layer, which would make branch creation there hit `lock-parse-failed`.
- F10: regenerate the sync, switch, branch and push lists from a build whose commit is known (the installed 0.2.35's commit was not established).
- Amendment 1: whether known-gap riders and their gates stay.

## Cleanup

The checker worktrees were removed (`git worktree remove`). The clones under `work/` stay; they are clean, and reprobuild-pm equals `origin/latest` `2d363a2c`.
