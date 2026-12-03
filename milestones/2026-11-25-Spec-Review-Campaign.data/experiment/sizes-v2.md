<!-- markdownlint-disable MD013 -->
<!-- cspell:ignore runquota multirepo -->

# Experiment sizes from master table v2

Status: Draft (M3), for the operator's choices in "Open choices". Not approved by
anyone. The protocol's sizes were computed from the stale v1 master table and are
wrong at mainline: the pilot `rb-store-and-local-caching` is **149,416 review
tokens** (173,417 with its primer), not 42,553 (62,808). This file records the
corrected figures, the pilot decision, the rebuilt ladder and every cell whose
feasibility changed. All figures are bytes / 4 from
[`../master-table-v2.json`](../master-table-v2.json) (every file re-resolved at its
repository's mainline ref; ledgers excluded, decision D2; primer counted once). They
are generated: `python3 -I tools/ladder_check.py --table master-table-v2.json`
exits 0 only when [`protocol.md`](protocol.md) and
[`scoring-sheet.md`](scoring-sheet.md) state them.

## Old and new figures

| Item                                   | Protocol before (v1)                     | Now (v2)                                                                 |
| -------------------------------------- | ---------------------------------------- | ------------------------------------------------------------------------ |
| `RQ` review tokens (spec files)        | 31,335                                   | 44,519                                                                   |
| `RQ` primer                            | 18,500 tokens                            | 47,257 tokens (`RunQuota-Protocol-And-Client-Libraries.md`)              |
| `RQ` `P` input                         | 49,981 (pilot pack)                      | 91,777                                                                   |
| `RQ` files in `F` and `Z`              | 9                                        | 9 (unchanged; four distinct README.md flat names)                        |
| Old pilot `rb-store-and-local-caching` | 42,553 review, 62,808 input, 7 + 5 files | 149,416 review, 173,417 input, 7 + 5 files; 4 ledgers now 167,570 tokens |
| `RS` (the pilot) cluster               | `rb-store-and-local-caching`             | `rb-test-edges-daemons-and-resources`                                    |
| `RS` review tokens                     | 42,553                                   | 96,321                                                                   |
| `RS` `P` input                         | 62,958                                   | 120,321 (9 spec + 5 primer files; 8 ledgers left out, 184,993 tokens)    |
| `RS` files in `F` and `Z`              | 13                                       | 15 (9 + 5 + MANIFEST.md); still over Gemini's 10                         |
| `BP` review tokens, `P` input          | 138,007; 138,141                         | 140,166; 140,166 (9 files, no primer)                                    |
| `BP` files in `F` and `Z`              | 10 (at the cap)                          | 10 (at the cap)                                                          |
| H4 pilot range                         | 31K to 138K tokens                       | 44.5K to 140K review tokens                                              |
| Ladder `RS` / `LD2` / `LD3`            | 62,808 / 141,667 / 398,288               | 120,321 / 239,062 / 454,432                                              |
| The old ladder recomputed at v2        | n/a                                      | 173,417 / 388,787 / 923,415 (unusable: it no longer climbs)              |
| Planned submissions                    | 43                                       | 43 (same cells; only the Gemini cap row and the sizes moved)             |
| Gemini submissions                     | 19 of 43                                 | 19 of 43                                                                 |

The packer's per-heading overhead (146 and 150 tokens on the two v1 packs, about 12
to 18 per file) is not in the v2 figures; R0 measures it on the real packs.

## The pilots

The protocol's criteria: three different repositories, one with a real past-review
baseline, each 30K to 150K review tokens, preferably one far from the top of the
range. In v2:

- **`bod-partner-finance` (`BP`, 140,166)** still qualifies: `metacraft-specs`,
  tier A, baseline past-campaign "repeated" (the only real one), mainline-resolved
  (`origin/latest`), not `needs_attention`. It is the top of the range, as before.
- **`runquota-observation-store` (`RQ`, 44,519)** still qualifies (tier A, two
  checkouts `reprobuild-specs` and `runquota`, the low end). Its `P` input roughly
  doubled because its primer is now 47K tokens.
- **`rb-store-and-local-caching`** is out: 149,416 review tokens is at the cap
  (150,000), and with the primer it is 173,417, which leaves Gemini's 192K window
  about 19K for thinking and output.

### Replacement: `rb-test-edges-daemons-and-resources`

Tier B, `ready`, mainline-resolved (`origin/latest`), `needs_attention` false, one
persona ("Test-infrastructure and daemon engineer"), one checkout
(`reprobuild-specs`), 96,321 review tokens, baseline whole-bundle (weak, like the
old pilot). Why this one:

- It is a `reprobuild` cluster from the same checkout as the old pilot, so the
  ladder stays one repository, and **the ladder can be built on it** (below). No
  other eligible cluster gives a ladder with one seam neighbour per rung.
- It has 15 files in `F` and `Z`, the lowest of the candidates that carry the
  24K reprobuild primer except the old pilot (13); more files than the 13-file
  probe is the cost (see "Feasibility").
- Eight ledgers are left out (184,993 tokens, almost twice the review text), so
  the pilot also exercises decision D2.
- It sits in the 40K to 100K band at the top (96K), so the spread across pilots is
  44.5K, 96K and 140K review tokens: low, high-middle, top. Its drawback is the
  closeness to the top; the "far from the top" pilot is `RQ`.

Alternatives, all from v2, with the reason each lost:

| Cluster                                 |  Review | `P` input | Files in `F` | Why not                                                                                                                                                                                                                                                                              |
| --------------------------------------- | ------: | --------: | -----------: | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `rb-provider-protocols-and-composition` |  77,857 |   101,857 |           22 | Best mid-range size and under ChatGPT's possible 110K prefix, but 22 files in `F` are above the 20-file upload figures `service-limits.md` records for other ChatGPT contexts (the per-message count is unknown), so `RS-F-CG` could fail on count and lose its cells. The runner-up |
| `rb-distributed-cache-and-peer-cache`   |  73,950 |    97,951 |           23 | Two checkouts (`reprobuild` and `reprobuild-specs`): cannot be a one-repository ladder base, 23 files                                                                                                                                                                                |
| `runquota-shared-memory-transport`      |  50,764 |    98,021 |            7 | Same domain and the same 47K primer as `RQ`: two of three pilots would read the same RunQuota protocol spec                                                                                                                                                                          |
| `rb-cra-marketing-legal`                |  55,204 |    61,238 |           23 | Go-to-market and legal text, not a spec-review population; 21 spec files                                                                                                                                                                                                             |
| `rb-platform-monitoring-backends`       |  71,488 |    95,489 |           16 | Two checkouts                                                                                                                                                                                                                                                                        |
| `rb-sandbox-and-io-monitor`             | 104,434 |   128,435 |           23 | Over 100K, two checkouts                                                                                                                                                                                                                                                             |
| `rb-hcr-and-codetracer-integration`     | 118,740 |   142,741 |           21 | Near the top, duplicates `BP`'s position; it is a ladder rung instead                                                                                                                                                                                                                |
| `rb-foundations-and-invariants`         | 100,137 |   100,137 |           25 | `needs_attention`                                                                                                                                                                                                                                                                    |

Checked by `python3 -I tools/ladder_check.py` (it recomputes the three pilot
rows) and by the `test_selected_pilot_meets_the_selection_criteria` test.

## The ladder

**What the protocol runs.** The base rung is the pilot (its `P` cells, its planted
copy and its range are the rung), so the ladder cannot start at 50K: every pilot
carries a 24K primer and the size rule's floor is 30K review tokens. One
repository (`reprobuild-specs`), ledgers excluded, primer once, each rung the
previous plus a named seam neighbour:

| Rung  | Composition                                                           | Spec + primer files |  Tokens |
| ----- | --------------------------------------------------------------------- | ------------------: | ------: |
| `RS`  | `rb-test-edges-daemons-and-resources`                                 |          9 + 5 = 14 | 120,321 |
| `LD2` | `RS` + `rb-hcr-and-codetracer-integration` (seam of `RS`)             |         24 + 5 = 29 | 239,062 |
| `LD3` | `LD2` + `rb-build-engine-and-incremental-invalidation` (seam of `RS`) |         35 + 5 = 40 | 454,432 |

Targets 120K, 240K and 450K (the pilot, 2x and about 4x), tolerance 15 percent for
the last two. This changes the protocol's targets (63K, 150K, 400K), because no
chain starting from a pilot-eligible cluster reaches 150K and 400K in one
repository: a seam neighbour adds at least 100K to any eligible base, and none reaches both.

**The ladder as asked: about 50K, 150K and 400K, from one repository.** It exists:

| Rung  | Composition                                                                                                                                                 | Spec + primer files |  Tokens | Of target |
| ----- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------: | ------: | --------: |
| `LD1` | `rb-test-and-benchmark-designs` (25,305 spec + 24,000 primer)                                                                                               |         16 + 5 = 21 |  49,306 |      0.99 |
| `LD2` | `LD1` + `rb-hcr-and-codetracer-integration` (seam of `LD1`)                                                                                                 |         31 + 5 = 36 | 168,046 |      1.12 |
| `LD3` | `LD2` + `rb-test-edges-daemons-and-resources` (seam of the hcr cluster) + `rb-build-engine-and-incremental-invalidation` (seam of test-edges, a second hop) |         51 + 5 = 56 | 479,738 |      1.20 |

It is the only seam chain in the repository that gets near 400K, and `LD3` lies
19.9 percent over, outside the protocol's 15 percent band (it fits a 20 percent
one, by 262 tokens). It is **not** in the protocol, because its base `LD1` is
25,305 review tokens, below the size rule, so it is not a pilot: it needs its own
`P` cells (`LD1` x 2 services x 2 reps = 4 more submissions, 47 in all, 21 of them
Gemini), and the planted-defect copy would have to move to the `LD1` files and
lose its place in the format comparison (the matrix `P3` exists only because the
planted cluster is a matrix cluster). That is a design change for the operator.
Verified by `python3 -I tools/ladder_check.py --ladder literal` (exit 0).

Verification of what the protocol runs, by command:

```text
python3 -I tools/ladder_check.py --table master-table-v2.json
RS: 9 spec files + 5 primer = 14 paths, 120321 tokens, 1.00 of target, repos ['~/m/dev/reprobuild-specs']
LD2: 24 spec files + 5 primer = 29 paths, 239062 tokens, 1.00 of target, repos ['~/m/dev/reprobuild-specs']
LD3: 35 spec files + 5 primer = 40 paths, 454432 tokens, 1.01 of target, repos ['~/m/dev/reprobuild-specs']
```

plus the pilot lines, the seam notes and the text check (exit 0 on 2026-11-26).
No file is shared between the rung clusters (de-duplication removed nothing), so
each rung is the plain sum.

## Cells whose feasibility changed

| Cell(s)                          | Before                       | Now                                                                                                                                          |
| -------------------------------- | ---------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| `RQ-*` `P`                       | 50K                          | 92K: fits Gemini's window (100K spare) and is the only input under ChatGPT's possible 110K prefix                                            |
| `RS-*` (new pilot)               | 63K                          | 120K: over the possible ChatGPT 110K prefix (as `BP`); Gemini keeps 72K for thinking and output                                              |
| `RS-F-CG`, `RS-Z-CG`             | 13 files (the probe's count) | 15 files, beyond `PR-F13-CG`; ChatGPT's per-message count is unknown, so these cells themselves close the bracket                            |
| `RS-F-GM`, `RS-Z-GM` (4 cells)   | not run (13 > 10)            | not run (15 > 10): same four cells                                                                                                           |
| `BP-F-GM`, `BP-Z-GM`             | at the cap (10)              | at the cap (10)                                                                                                                              |
| `LD2-P-GM-r1`, `-r2`             | 142K, fits, 50K spare        | **239K, over Gemini's reported 192K window**: expected hard fall-off                                                                         |
| `LD3-P-GM-r1`, `-r2`             | 398K, over the window        | 454K, over the window; now adds nothing beyond `LD2`                                                                                         |
| Gemini cap bracket               | (`LD2`, `LD3`)               | (`RS`, `LD2`)                                                                                                                                |
| `LD2-P-CG`, `LD3-P-CG`           | above 110K                   | far above 110K (239K, 454K); ChatGPT's window is unknown                                                                                     |
| 12,000-character paste threshold | n/a                          | does not depend on sizes: the threshold governs the typed prompt, and every `P` cell (at least 92K tokens) is a native attachment, as before |
| The old pilot kept as-is         | 63K                          | 173K: would have left Gemini 19K for thinking and output (the reason it was replaced)                                                        |

Unchanged: the matrix cells, the ordering rules, the budget (43 submissions) and
the minimum subset (19).

## Open choices for the operator

1. **The ladder base.** The protocol runs the pilot-based ladder
   (120K / 239K / 454K). The ladder as asked (49K / 168K / 480K) needs four more
   submissions, its own planted copy and a design change (above). Choose.
2. **Gemini `LD3` cells.** With `LD2` already over the window, the two Gemini
   `LD3` cells (and `LD2-P-GM`) most likely fall off hard. Cutting `LD3-P-GM-r1`
   and `-r2` saves two scarce Gemini submissions (43 to 41); the protocol keeps them.
3. **Pilot `RS`.** `rb-test-edges-daemons-and-resources` (this proposal) against
   `rb-provider-protocols-and-composition` (77.9K, 102K input, 22 files in `F`).
4. **Probe size.** `PR-F13-CG` attaches 13 files; `RS` now needs 15. Raising the
   probe to 15 renames `PR-F13-CG` in the harness (`check_cmd.py`, `run_cell.py`);
   the protocol keeps 13 and lets the `RS-F-CG` cells close the bracket.
5. **Planted copy.** `planted.py` hard-codes the seven old `RS` files. It must be
   rebuilt for the nine files of `rb-test-edges-daemons-and-resources` (its
   owner's file; not changed here).
6. **Cell code `RS`.** Kept as the code of the "reprobuild-specs pilot" so no cell
   id in the sheet, `run_cell.py` or the prompt files changes. It no longer means
   "store".
