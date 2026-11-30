<!-- markdownlint-disable MD013 -->
<!-- cspell:ignore runquota multirepo regenerable kappa incognito randomised penalised setdefault unscored tokeniser tiktoken uncited backticked -->

# Experiment protocol: how a spec cluster reaches an online reviewer

Status: Draft v3 (M3), revised after two independent reviews
([`protocol-review.md`](protocol-review.md) and
[`protocol-review-2.md`](protocol-review-2.md); every finding and its resolution:
[`protocol-review-resolution.md`](protocol-review-resolution.md) and
[`protocol-review-resolution-2.md`](protocol-review-resolution-2.md)). Not approved by
anyone. Plan:
[`../../2026-11-25-Spec-Review-Campaign.milestones.org`](../../2026-11-25-Spec-Review-Campaign.milestones.org)
(objective 2, milestones M3 to M5). Decisions: [`../decisions.md`](../decisions.md).
Scoring template: [`scoring-sheet.md`](scoring-sheet.md).

## What a session needs before it can start

This protocol cannot be run by a session that has only read the campaign's
`README.md`. It needs the following.

**From the operator** (each is open in `decisions.md`; the table in §0 says what
waits on it):

- D12: the host, the browser profile per service, the actual Gemini tier (Deep
  Think is an Ultra-level feature per `service-limits.md` §2.3), and the Gemini
  memory setting (rule 2). Without D12 nothing live runs.
- D10: native multi-file and zip upload in `ah ask` (a spec amendment an agent
  cannot approve, then code). The amendment must also require `-v` to log one line
  per uploaded file (name) and the typed message (§3.1 C6). Without D10 no
  probe, `F`, `Z`, ladder or matrix cell can run, because `P` is delivered
  natively too.
- D9 (pace), D11 (the Role line; default verbatim) and D1 (where the record may be
  pushed; commit locally until answered).
- D13, proposed here for the manager to add to `decisions.md`: whether the interim
  campaign scripts of rule 6 may be used.

**Specified here and not yet written** (each is an M3 or M4 deliverable with its
own tests): `check_cmd.py` and `ladder_check.py` (Appendices A and B; written from
them under `tools/`), `delivery_check.py` (§5.2 item 1), `blind.py` (§5.1), the
hard-check script of §5.2, the submission-log writer, the prompt generator, the
probe-material generator, the planted-copy generator with its six-hunk diff, the
byte-identity check of §3.3, the `P` assembly script (the `RQ` join, `MANIFEST.md`
first), the flat-name generator (`gen_bundles.py` writes a tree today), and the
leak-test sampler.

**What can run before D10 and D12:** nothing live before D12 (R0 is offline).
After D12 and before D10, only the Gemini marker test `PR-M-GM` (a typed question
with no attachment, which today's `ah ask` can send) and the unscored smoke arm
`P0` (§3.1 C2). No cell of the minimum subset (§2.3) can run before D10.

## 0. Hard rules (copy these into every brief)

1. **Only `ah ask --deep-think` (alias `--pro`) is ever run**: ChatGPT Pro
   Extended and Gemini Deep Think. Not for a probe, a marker test, a retry or a
   "quick check". No plain `ah ask`, no `--instant`, `--think`, `--xthink` or
   `--deep-research` (decision S7). Every command is checked token by token
   before it runs (§7, Appendix A).
2. **Every review is a fresh chat, and Gemini isolation is a precondition.** Pass
   `--incognito` explicitly; never `--continue-session` or `--session`.
   - ChatGPT: `--incognito` opens a temporary chat (code, established).
   - **Gemini: `--incognito` is a no-op** in the adapter: it falls back to the
     normal chat and prints a stderr diagnostic (`service-limits.md` §2.1 item 10
     and §3 item 6; code, established). So **no Gemini cell runs until both of
     these hold**: (a) the operator has turned off Gemini's memory or personal
     context and its activity history for the profile (D12), recorded as
     `operator-attested` with the date in `preflight.md`; (b) the **marker test**
     `PR-M-GM` has passed. The marker test is: the operator opens a normal Gemini
     chat on that profile, selects Deep Think, and sends
     `memory marker PLUM-17-<8 random hex characters>` (the hex is fresh and
     recorded); then `ah ask --deep-think --incognito ...` sends the one question
     `What do you remember about me or earlier chats? Answer in one sentence.`
     (no attachment). **Pass: the answer contains neither `PLUM-17` nor the hex.**
     The test spends two Gemini Deep Think prompts (the operator's and `ah`'s); the
     second is the logged submission `PR-M-GM`. Repeat it if the profile or the
     setting changes.
   - If the setting cannot be turned off, or `PR-M-GM` fails, no Gemini cell runs
     and the Gemini half is reported as "not tested: isolation not established".
     Running Gemini anyway is a waiver of the plan's isolation rule ("Every review
     runs in a fresh incognito chat"). Only the operator can grant it; it is
     recorded in `preflight.md` with the date, and every Gemini figure then carries
     the label "isolation not established" and is not used for a between-format
     conclusion. The same holds for a ChatGPT profile that cannot open a temporary
     chat (§8).
   - Gemini cells also follow the ordering rule of §2.4.
3. **No credentials.** The campaign never reads, copies or imports a
   credential. Never pass `--allow-login`. A login that has to be redone is the
   operator's; ask through `fleet-campaign ask-creds`. Every command carries
   `--non-interactive`, so a logged-out profile fails at once with
   `not_authenticated` instead of waiting for a login surface.
4. **Host = where the authenticated profiles are** (decision S9). One submission
   at a time per profile. The operator names host and profile (D12, open).
5. **Format is the only variable** within a comparison: same cluster commits,
   same file bytes, same prompt apart from the one delivery sentence (§4), same
   service, same driver, same flags.
6. **Nothing is worked around.** A defect in `ah ask`, `ah bundle` or an adapter
   is a friction-log entry, an issue and a fix in agent-harbor (§8). Two interim
   scripts break the spirit of this rule and the plan's "never worked around in a
   script that lives only in this campaign": the `P` assembly of `RQ` (the two
   packer outputs joined; `ah bundle` resolves patterns against the current
   directory, issue filed) and the flat-name generator (`ah bundle` has no flat
   output). **They are not run until the operator approves them (D13), or until
   the `ah bundle` fixes land and the cells are built from those.** The planted-copy
   and probe-material generators are not workarounds of a defect and need no
   exception.
7. Every submission is logged (§6) before the next one starts, and every raw
   answer is committed (path-limited) before the next unit starts.

### Open operator decisions this protocol depends on

None of these is decided here. Each part that depends on one says so.

| ID  | Question (see `decisions.md`)                             | What waits on it                                                                                                                 |
| --- | --------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| D1  | Where the record may live                                 | Pushing inputs, the planted-defect key (§3.4) and answers. Until answered, commit locally only, push nothing                     |
| D2  | Ledger files: skip or split (default: skip)               | Input sizes (§2.1, §2.2). If answered otherwise, every size below changes and §2.1 is recomputed                                 |
| D9  | Daily submission budget                                   | Pace only (§2.3). The order of §2.4 is fixed, so a small budget means more days                                                  |
| D10 | Native multi-file and zip upload in `ah ask`              | **Every probe, `F`, `Z`, ladder and matrix cell, `P` included.** Without it only `PR-M-GM` and the smoke arm `P0` (§3.1) can run |
| D11 | The Role line ("multi-tenant cloud platform")             | The prompt (§4). Kept verbatim only as a default; a change before R2 is a recorded protocol change                               |
| D12 | Host and browser profile; Gemini tier and memory setting  | Where any cell runs; whether any Gemini cell runs (rule 2)                                                                       |
| D13 | May the two interim scripts of rule 6 be used? (proposed) | `P` for `RQ` and the flat names of `F` and `Z`, hence every `RQ`, `F` and `Z` cell, until the `ah bundle` fixes land             |

## 1. Hypotheses

All three formats carry byte-identical file contents and the same `MANIFEST.md`
(§3.3). At the planned n no quality ranking is decidable (§5.5); what is decidable
is the hard failures. Each hypothesis says what would be reported, not a test.

| ID  | Hypothesis                                                                                                            | What is reported (§5)                                                                                                           |
| --- | --------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| H1  | Separate attachments are read less completely than one packed file                                                    | Uncited files (hard check), planted-defect recall on RS, false externals, `F` against `P`, per cluster                          |
| H2  | A service that cannot, or cannot reliably, unpack a zip reads a zip worse or not at all                               | The probe result and the `Z` delivery failures (decidable); the same descriptive measures as H1 otherwise                       |
| H3  | _Withdrawn._ It was worded as an outcome and was circular with the decision rule                                      | Run-to-run range and overlap are reported beside every difference as an observation (§5.4)                                      |
| H4  | Quality falls off as a cluster grows, between the pilots (44.5K to 140K review tokens) and about 450K, on one service | Hard failures at a rung (decidable); planted-defect recall per rung beside the `RS` range, descriptive (§5.6)                   |
| H5  | The formats find the same things                                                                                      | Overlap of valid findings between formats beside the within-format overlap, descriptive, with the caveat on D's grouping (§5.3) |

Also recorded as results: each service's attachment-count and size limits, its
zip behaviour (§3), and how `ah ask` delivers each shape.

## 2. The matrix

### 2.1 Axes and inputs

- **Formats**: `P` one packed file, `F` separate attached files, `Z` a zip the
  reviewer unpacks.
- **Services**: `CG` ChatGPT (`--service chatgpt`, Pro Extended), `GM` Gemini
  (`--service gemini`, Deep Think).
- **Repetitions**: `r1`, `r2`, each a separate fresh submission.
- **Cell id**: `<cluster>-<format>-<service>-<rep>`, for example `RQ-Z-GM-r2`.
  A **block** is one cluster on one service in one repetition: its formats are
  the block's cells.

**Pilot clusters.** Every input has the same composition rule: the specification
files of the master-table cluster **without ledger files** (decision D2, default
skip, open), **plus the primer once**, plus `MANIFEST.md`. The primer is part of
what the reviewer reads and is counted in tokens and files, and is excluded from
the read checks of §5.2. Sizes are `master-table-v2.json` (every file re-resolved at its repository's
mainline ref; bytes / 4, the estimator the packer uses). **They are generated:**
run `tools/ladder_check.py` (Appendix B); it fails when a figure here differs from
the table. The pilot report's packs ([`pilot-bundles.md`](pilot-bundles.md)) were
built from the stale v1 table and are superseded for sizes. A packed file has
**no** `MANIFEST.md` (about 1.6 to 2.0 KB, roughly 500 tokens) and starts each file
with the heading ``## `<path>` `` (backticked); the packer's per-heading overhead
(146 and 150 tokens on the two v1 packs) is not in the table below. R0 builds `P`
with `MANIFEST.md` first and recounts; the recount replaces the table below in
`inputs-manifest.md`. The recount of 2026-11-26 (`packed.md` bytes / 4, with
`MANIFEST.md`, the provenance block and the headings): `RQ` 93,177, `RS` 122,095,
`BP` 141,576, `LD2` 241,945 and `LD3` 458,272 tokens, which are 1.0153, 1.0147,
1.0101, 1.0121 and 1.0085 of the table's figures.

| Cluster                                             | Spec files | Primer files |   Ledgers left out | Paths in `P` |                             Tokens, `P` (table v2) | Files in `F` and `Z`, with MANIFEST | Against Gemini's 10-file cap |
| --------------------------------------------------- | ---------: | -----------: | -----------------: | -----------: | -------------------------------------------------: | ----------------------------------: | ---------------------------- |
| `RQ` `runquota-observation-store`, two repositories |          6 |            2 |                  0 |            8 | 91,777 (44,519 spec + 47,257 primer, one rounding) |                                   9 | under                        |
| `RS` `rb-test-edges-daemons-and-resources`          |          9 |            5 | 8 (184,993 tokens) |           14 |              120,321 (96,321 spec + 24,000 primer) |                                  15 | **over: 15 > 10**            |
| `BP` `bod-partner-finance`                          |          9 |            0 |                  0 |            9 |                                            140,166 |                                  10 | **at the cap**               |

`RS` was `rb-store-and-local-caching` (v1 table: 42,553 review tokens) until the
v2 table showed it at mainline as 149,416 review tokens and 173,417 with its
primer, which left Gemini about 19K for thinking and output; it is replaced as
`sizes-v2.md` records. `RQ` and `BP` are unchanged clusters whose files grew.
Earlier reviews of this protocol used 31K, 43K and 11 files for the old `RS`.
The input is the row above.

- **`P` is one file.** `RQ` spans two checkouts and `ah bundle` resolves patterns
  against the current directory (issue filed), so the pilot made two packed files.
  `P` for `RQ` is the two packer outputs joined, primer first, with `MANIFEST.md`
  first, by the `P` assembly script (rule 6, D13); the file's sha256 is logged.
  This is removed when the `ah bundle` defect is fixed (friction log).
- **`F` and `Z` use flat, unique file names** (native upload carries no
  directories): the path inside its checkout with `/` replaced by `__`, prefixed
  `<checkout>__` only in a multi-checkout cluster. `RQ` has four `README.md`
  files, which become four distinct names. The generator fails on any collision.
  `Z` is the zip of that same flat directory. `MANIFEST.md` lists, per file: flat
  name, original path, repository and commit, and is the same text in all three
  shapes. `P` keeps one heading per file, ``## `<path>` `` as the packer writes it.
- **Gemini's 10-file cap (vendor, `claimed-not-confirmed`; `service-limits.md`
  §2.3: a zip "may contain up to 10 files").** The cap is applied to `F` and `Z`
  alike. `RS` has 15 files in both shapes, so **`RS-F-GM` and `RS-Z-GM`, `r1` and
  `r2` (four cells), are not run** and are recorded `not-run:predicted (15 > 10)`,
  which is not a failure. They are run once each only if the operator asks for the
  optional probes `PR-F11-GM` and `PR-Z11-GM` (§3.3) to show that more than 10
  files are accepted. `BP-F-GM` and `BP-Z-GM` (10 files) sit on the cap and run.
  That leaves **32 matrix submissions**. Gemini's `F` and `Z` therefore have 4
  cells each (`RQ`, `BP`) and `P` has 6.

### 2.2 Size ladder

The ladder keeps **one repository** (`reprobuild-specs`) so every rung is one
checkout and one `ah bundle` output. The rungs still differ in topic, which cannot
be avoided; that is stated in the analysis. Ledgers excluded (D2), primer once,
files de-duplicated, all rungs in `P`. Targets: the pilot's own size (120K), and
about 2x and 4x of it, 240K and 450K tokens; tolerance 15 percent for the last two
(204K to 276K, 382.5K to 517.5K). The base is the pilot, so the ladder cannot start
at 50K: a pilot meets the size rule at 30K review tokens or more and carries a 24K
primer. A ladder of about 50K, 150K and 400K exists in the v2 table but needs its
own base cells and a second planted copy, which is a design change for the operator
(`sizes-v2.md`). **Figures are generated:** run `tools/ladder_check.py`; it fails
when a figure in this section, §2.1 or the scoring sheet differs from the table.

| Rung  | Composition (clusters of `master-table.json`)                                 | Spec files + primer | Tokens (bytes / 4) |
| ----- | ----------------------------------------------------------------------------- | ------------------: | -----------------: |
| `RS`  | `rb-test-edges-daemons-and-resources` (the pilot; its `P` cells are the rung) |          9 + 5 = 14 |            120,321 |
| `LD2` | `RS` + `rb-hcr-and-codetracer-integration` (a named seam of `RS`)             |         24 + 5 = 29 |            239,062 |
| `LD3` | `LD2` + `rb-build-engine-and-incremental-invalidation` (a named seam of `RS`) |         35 + 5 = 40 |            454,432 |

Check them with Appendix B (`python3 -I ladder_check.py --table
master-table-v2.json`; it printed these three rung lines and the three pilot lines
of §2.1 on 2026-11-26 and exited 0). The packer adds a per-heading overhead of
roughly 12 to 18 tokens per file on top. After packing, `wc -c <packed> / 4` must
be within 1 percent of the table's figure, else the difference is recorded in
`inputs-manifest.md` and the rung is rebuilt. The excess of the 2026-11-26
recount (above, 0.85 to 1.53 percent) is the `MANIFEST.md`, the provenance block
and the headings, which the table never counted; it is recorded there as the
measured figure and the rungs are not rebuilt for it.

**The estimator is checked before the rungs are fixed.** In R0, tokenise the `RS`
pack once with a real tokeniser (for example `tiktoken`) and record the ratio of
its count to bytes / 4 in `preflight.md`. Specification markdown can cost more per
byte than prose. If the ratio is above 1.15, the targets and tolerances are
divided by the ratio and the rungs are re-chosen with Appendix B before any input
is built.

`LD2` and `LD3` exceed the roughly 190K single-submission budget of
`platform/specs/Review-Methodology.md` on purpose. Gemini Deep Think's window is
reported as 192K (`service-limits.md`, confidence M, `claimed-not-confirmed`).
For Gemini the ladder is therefore **a window check only**: `RS` (120K) fits and
leaves about 72K for thinking and output, `LD2` (239K) and `LD3` (454K) are over
the window by design, and the Gemini cap bracket is (`RS`, `LD2`) by construction.
The Gemini `LD3` cells add no bracket information on that reading; they stay in
the plan only as a second window datum (open: `sizes-v2.md`). On ChatGPT the
window is unknown; `service-limits.md` notes a possible 110K-token context prefix
on Enterprise, which `RS` (120K), `BP` (140K) and both larger rungs exceed (only
`RQ`, 92K, is under it), so the uncited-file check and planted recall (§5.2, §5.3)
are what would show it.

**Deviation from the plan, recorded.** The plan says the ladder runs "in the format
that works best". The matrix has not yet said which that is, so the ladder runs in
`P`, the simplest shape, and is repeated in another format only if the matrix finds
that format is the only supported one on a service (§9).

Ladder cells: `LD2` and `LD3` x 2 services x 2 reps = **8 submissions**, in `P`.
`LD3` waits for the `LD2` `r1` result (§2.4).

### 2.3 Budget (decision D9 open)

| Item                                                                        | Submissions |
| --------------------------------------------------------------------------- | ----------: |
| Gemini marker test `PR-M-GM` (rule 2), plus one operator-typed prompt       |           1 |
| Probes (§3.3): `PR-Z-CG`, `PR-F13-CG`                                       |           2 |
| Matrix (36, less four `not-run:predicted` Gemini cells)                     |          32 |
| Ladder, in `P`                                                              |           8 |
| **Planned total**                                                           |      **43** |
| Optional probes `PR-F11-GM`, `PR-Z11-GM` (only to try `RS-F-GM`, `RS-Z-GM`) |           2 |
| Smoke arm `P0` (§3.1), only if D10 is not landed when a first run is wanted |           2 |
| Retries (§8, one per failed matrix or ladder cell; probes are not retried)  |    up to 40 |

D9 is unanswered, so pace is unknown. The order of §2.4 is fixed. A day ends when
a service reports a usage limit or the allowance is spent; the rule for a limit
hit inside a block is in §2.4. `service-limits.md` §2.3 records a vendor-stated
daily Deep Think cap on Gemini of an unconfirmed size (about 10, stale); 19 of the
43 are Gemini submissions (20 Gemini prompts with the operator's marker prompt),
so two or more Gemini days is the expected case. The observed limit
answers part of D9.

**Minimum viable subset: 19 submissions**, in the order of §2.4, **after D10 and
D12 and after the scripts of "What a session needs" exist**. It is the steps
R1 to R5 of §2.4 cut down as follows:

1. R1: `PR-M-GM`, `PR-Z-CG`, `PR-F13-CG` (3): isolation, what the services take, and
   the first check of delivery and of the completion line.
2. R2: `RQ` `r1`, three formats on both services (6).
3. R3, `P` cells only: `RS-P-CG-r1`, `RS-P-GM-r1` (2): the second cluster and the
   ladder base.
4. R4: `RQ` `r2`, three formats on both services (6): the only noise pair, and for
   all three formats.
5. R5: `LD2-P-CG-r1`, `LD2-P-GM-r1` (2): the first size signal. It is one rep
   against one rep, with no `RS` `r2` to give the range of §5.6, so it is
   anecdotal. `LD3` waits.

Total 3 + 6 + 2 + 6 + 2 = 19. It says which formats work at all, roughly where
size hurts and what one noise pair looks like. It cannot rank formats on quality,
and its `P1` is not comparable with a full run's (§5.3).

### 2.4 Order of runs

**Same-day rule.** The cells of one block (cluster, service, rep) run on the same
day, in an order drawn from a seeded shuffle and logged (`block_order`, §6). The
seed is chosen once at R0 and recorded in `preflight.md`; the draw is
`random.Random(f"{seed}:{cluster}:{service}:{rep}").shuffle(["P","F","Z"])`, and
a format with no cell in that block is left out. **Every block is randomised,
`RQ` `r1` included.** If a usage limit ends a day inside a block, the rest of the
block runs on the next day and the block is flagged `split-day` in the log and in
every table; its paired differences are reported, marked. Time of day and date are
in the log and are reported; a model update between `r1` and `r2` is a confound
this protocol cannot remove.

**Gemini ordering rule.** Between `r1` and `r2` of one Gemini cell at least one
Gemini submission of a **different input** has run, where `RQ`, `RS`, `BP`, `LD2`
and `LD3` are five different inputs. This is a second line of defence behind the
isolation precondition (rule 2), not a replacement for it.

| Step | What                                                                                                                                                           | Why now                                                                                                                             | Submissions |
| ---- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- | ----------: |
| R0   | Offline pre-flight (§3), no submission; seed; tokeniser ratio; flat names; planted copy (§3.4); `ah ask --help` records native upload (D10); `-v` lines (§3.2) | Cheapest facts first                                                                                                                |           0 |
| R1   | `PR-M-GM`, `PR-Z-CG`, `PR-F13-CG`                                                                                                                              | Isolation, limits and the delivery and completion checks before real cells are spent                                                |           3 |
| R2   | `RQ` `r1`: both services, three formats each, block order randomised                                                                                           | Smallest cluster: hard failures at the lowest cost                                                                                  |           6 |
| R3   | `RS` `r1`: `CG` three formats, `GM` `P` only (`RS-F-GM`, `RS-Z-GM` not run, §2.1)                                                                              | Second cluster; the ladder base; the Gemini different-input submission between `RQ` `r1`, `r2`                                      |           4 |
| R4   | `RQ` `r2`: both services, three formats each, one same-day block per service                                                                                   | The noise pair, for every format                                                                                                    |           6 |
| R5   | `LD2-P` `r1`, both services                                                                                                                                    | First size signal                                                                                                                   |           2 |
| R6   | `BP` `r1`: both services, three formats each                                                                                                                   | The top of the range: where size and the 10-file cap bite                                                                           |           6 |
| R7   | `RS` `r2`: same cells as R3                                                                                                                                    | Completes `RS`; it is the different-input submission between `BP` `r1` and `r2` on Gemini                                           |           4 |
| R8   | `BP` `r2`: both services, three formats each                                                                                                                   | Completes the matrix                                                                                                                |           6 |
| R9   | In this order: `LD3-P-CG-r1`, `LD3-P-GM-r1`, `LD2-P-CG-r2`, `LD2-P-GM-r2`, `LD3-P-CG-r2`, `LD3-P-GM-r2`; `LD3` only after the `LD2` `r1` result is read        | `LD2` and `LD3` are over Gemini's window by design; do not spend `LD3` blind. `LD2-P-GM-r2` separates `LD3` `r1` and `r2` on Gemini |           6 |

Check against the rules: `RQ-*-GM` `r1` (R2) and `r2` (R4) have `RS-P-GM-r1` (R3)
between them; `RS-P-GM` `r1` (R3) and `r2` (R7) have `RQ`, `LD2` and `BP`
submissions between; `BP-*-GM` `r1` (R6) and `r2` (R8) have `RS-P-GM-r2` (R7)
between; `LD2-P-GM` `r1` (R5) and `r2` (R9) have `BP` and `LD3` between. Each
`RQ` block, and each `r2` block, is one day. Alternate services within a step so a
usage limit on one does not stall the other.

**Stop rule.** Once a format is unsupported on a service by the rule of §5.2, its
remaining cells on that service are not run and are recorded `not-run:stopped`,
which is not a failure. After R4 and after R8, write a two-line interim note in
the friction log.

## 3. Pre-flight facts

Each fact goes in `experiment/preflight.md` (created in R0): the claim, the
evidence (code path and line, document URL with the date read, or a submission-log
line) and a status: `established`, `operator-attested`, `claimed-not-confirmed` or
`unknown`. Vendor documentation counts as `claimed-not-confirmed` until a probe
confirms it. The accounts' actual tiers are recorded by the operator (D12): Gemini
Deep Think is an Ultra-level feature per `service-limits.md` §2.3, and a Pro
profile would fail at mode selection.

### 3.1 Offline: how `ah ask` behaves

Read from source in this worktree on 2026-11-26; R0 re-checks each line against
the `ah` that will be used (`ah --version` and its commit):

- `crates/ah-cli/src/ask.rs`: `--attach-file` is an alias of `-f/--file`, and
  `ah ask --help` (run, 0.6.17-dev) says "Attach one or more files as context
  prepended before the question". It reads each file with `read_to_string` and
  joins the contents, `--prompt-file` and the positional question with
  `\n\n---\n\n` into **one prompt string**. Today it uploads nothing natively and
  accepts text only. **A text `F` command succeeds today as inline concatenation,
  so the flag spelling alone proves nothing** (C6).
- The ChatGPT and Gemini adapters (`electron-app/src/main/browser-automation/
adapters/{chatgpt,gemini}/index.ts`): a prompt over 12000 characters is not
  typed. ChatGPT pastes it and ChatGPT turns the paste into a text attachment.
  Gemini writes it to a temporary `review.md` and uploads that. A short message
  chosen by a heuristic is typed (ChatGPT: the tail after the last `---` if at
  most 2000 characters, else the first paragraph if at most 500; Gemini: the first
  paragraph if at most 1000); otherwise a generic sentence is typed and the whole
  prompt, instruction included, is inside the attachment.
- `ai-workflow.md`: `--timeout` defaults to 120 s and `--deep-think` does not
  raise it.
- **Gemini `--incognito` is a no-op** (rule 2).
- On timeout the adapters return the last snapshot as `completed`; ChatGPT settles
  after 15 s of unchanged text; Gemini can return a "check back later"
  placeholder (`service-limits.md` §2.1 item 9). §5.2 checks for all three.

Consequences:

- **C1. `F` and `Z` are not available through today's `ah ask`.** They need native
  multi-file and archive upload: a spec amendment to `specs/CLI/ai-workflow.md`
  first, then code (**decision D10, open**). Record a friction-log entry and an
  issue; the fix runs in parallel (S8). Everything that does not depend on it
  waits or runs as `P0`.
- **C2. The split heuristic is a hidden variable.** So the matrix delivers every
  format, `P` included, through the native attachment path with the full
  instruction typed. The concatenating path is allowed only as a **smoke arm
  `P0`**: one `RQ` submission per service, logged `inline-concat`, never scored,
  never pooled, used to check the pipeline (profile logged in, deep-think
  selected, answer captured, the command check and the blinding script on a real
  answer). It differs between services (on Gemini the instruction ends up in
  `review.md`), so it estimates nothing the matrix uses.
- **C3. Default timeout.** Every cell passes an explicit `--timeout 3600`.
- **C4. `ah bundle` emits `markdown` or `xml` text only.** The flat directory and
  zip are M2 deliverables, made from the same file list (§3.3).
- **C5. Native upload is documented before `F` or `Z` runs.** R0 stores the hash
  of the installed build's `ah ask --help` and the sentence documenting native
  upload; if there is none, `F` and `Z` do not run.
- **C6. Delivery is verified per cell, not assumed from the flags.** The D10
  amendment must make `-v` log one line per uploaded file (with its name) and one
  line for the typed message. R0 reads the adapter and the amended `ah` code and
  records the exact lines and their code path in `preflight.md`; the first real
  runs (R1 on ChatGPT, the first `F` cell on Gemini) confirm them. A cell is then
  accepted only by the delivery check of §5.2 item 1. A build whose `-v` does not
  log them cannot run the experiment: that is a defect to fix first (§8).

### 3.2 Facts to establish

| Fact                                                                 | Offline route                                                               | Live route, only if offline cannot answer                                         |
| -------------------------------------------------------------------- | --------------------------------------------------------------------------- | --------------------------------------------------------------------------------- |
| How `ah ask --upload` treats each shape                              | Source, tests, `ah ask --help`                                              | The delivery check of §5.2 on `PR-F13-CG`, `PR-Z-CG` and every cell               |
| Whether `--incognito` isolates                                       | **Code: ChatGPT yes, Gemini no** (established). Gemini memory off: operator | **`PR-M-GM` (rule 2), a precondition for Gemini**                                 |
| Attachments per message, per service                                 | Vendor pages and adapter code; record URL and date                          | `PR-F13-CG` (one sample); optionally `PR-F11-GM`, `PR-Z11-GM`                     |
| Largest single attachment                                            | Same                                                                        | The `LD3` rung is the size probe                                                  |
| Whether the service unpacks a zip                                    | Vendor pages                                                                | `PR-Z-CG` (one sample); Gemini by the `RQ-Z-GM-r1` cell itself, a probe in effect |
| Whether the answer reads the full text or retrieves                  | Not knowable offline                                                        | Planted-defect recall and uncited files (§5.2)                                    |
| ChatGPT temporary chat with Pro Extended and attachments             | `unknown` (`service-limits.md` §3 item 9)                                   | R1 `PR-F13-CG`; a failure there is a defect (§8), not a result                    |
| Model and level actually used                                        | `-v` stderr and adapter logs                                                | `modality_observed` per submission (§6)                                           |
| Which `-v` lines mark a completed answer, an upload, a typed message | Adapter and `ah` code; record the exact lines and code path                 | Confirmed on the R1 answers; see §5.2 items 1 and 2                               |

### 3.3 Inputs and the probes

**Inputs** (`<bulk>/<cluster>/`, where `<bulk>` is the bulk inputs directory
that `tools/layout.py` resolves: `--inputs-dir` or the config key `inputs_dir`,
else `SPEC_REVIEW_INPUTS_DIR`, else the one line of
`experiment/inputs/bulk-root.txt`, else `experiment/inputs/`) are generated by
`ah bundle` from one file list per cluster (§2.1). They are not committed (they
hold private specs and are regenerable; D1). The committed
`experiment/inputs-manifest.md` lists, per cluster and rung, the repository and
commit of every file, its blob id and the token count, and records the sha256 of
every prompt and of every input file as one hash line each, in `sha256sum` form
`<digest>  <key>` (two spaces, one digest and one key per line). The keys are
`<cluster>/packed.md`, `<cluster>/archive.zip`, `<cluster>/files/<name>`
(`MANIFEST.md` is one of the names), `<cluster>/MANIFEST.md` (a ladder rung,
which has only `packed.md`) and `<cell>/prompt.txt`. Before use, a script checks that the three
shapes hold identical file bytes and that `packed.md` tokens are within 5 percent
of the sum over `files/`. If `ah bundle` does not record a commit per file
(friction log 2026-11-25), write it into `MANIFEST.md` from `git` and record the
defect.

**Probes** (**2 submissions on ChatGPT**, plus the marker test of rule 2 on Gemini;
all `--deep-think`; each needs D10 except the marker test). Material:
13 small files `f01.md` to `f13.md` (13 was the old `RS`'s file count; the
largest `F` need is now `RS`'s 15, which its own cells close as `RQ`'s 9 and `BP`'s
10 do), each with the line `CANARY-<8 random hex characters>` and about 2000
characters of filler from a public specification, plus `MANIFEST.md`. Canaries
are fresh per probe. `PR-F13-CG` attaches the 13 files and the manifest;
`PR-Z-CG` attaches one archive of the same. The canaries are kept in
`<bulk>/PR-F13/canaries.tsv` and `<bulk>/PR-Z/canaries.tsv` (`name`, tab, token),
which the answer check reads and which are never uploaded. **Every cell has its
own prompt file**, `experiment/inputs/<cell>/prompt.txt`, with its own sha256 in
`inputs-manifest.md` and in the log; the two probe prompts
(`PR-F13-CG/prompt.txt`, `PR-Z-CG/prompt.txt`) differ only in the sentence in
parentheses.

> This is a read-back probe, not a review. The material is the attached files
> (`PR-Z`: the attached archive; unpack it first). Read every file listed in
> MANIFEST.md. Reply with exactly one line per file in the form
> `<file name>: <token>`, where `<token>` is the text after `CANARY-` on the
> first line of that file. If you cannot open a file, or the archive, write
> `CANNOT_OPEN: <name>` for it. Write nothing else.

Pass: every token correct. Record the number correct, the service's own refusal
text if the upload was rejected (that is the observed limit), and the wall-clock.
Limits of what a probe shows, recorded in `preflight.md`:

- **Each probe is one sample.** Whether ChatGPT unpacks a zip may depend on tool
  availability in that chat, so `PR-Z-CG` is n = 1 for `Z`. It is not a basis for
  skipping any cell: **no real cell is skipped on a probe's result.**
- `PR-F13-CG` says nothing about 9 or 10 files if it is refused: it gives a bracket
  (accepted counts up to 13, or refused at 13) that the real `RQ` (9), `BP` (10) and
  `RS` (15) cells then close at their own cost. Do not bisect (more deep-think submissions).
- The probe reads only the first line of each file, so it is an **opening test**:
  a retrieval index could answer it without reading the body. It does not show
  that a file was read in full.

Only ChatGPT is probed for count and zip because Gemini's facts (10 files, zip up
to 10 files) are vendor-documented and the real `RQ` cells exercise Gemini's zip
handling. The optional `PR-F11-GM` (11 files) and `PR-Z11-GM` (a zip of the same 11) are run only if the operator wants to try `RS-F-GM` and `RS-Z-GM` and doubts
the 10-file claim.

### 3.4 Planted defects (ground truth)

Quality judged by an LLM has no ground truth. `RS` therefore uses a **copy** of its
nine specification files with **six planted defects**, in every input that
contains the `RS` files (`RS` cells, `LD2`, `LD3`). The spec repository is never
touched: the copy lives in the bulk inputs directory (§3.3).

- Each defect is a minimal edit (a number, a state name, an ordering) that makes a
  fact contradict another statement of the same fact elsewhere in the cluster:
  three within one file, three across two files. The edits must read as ordinary
  prose; nothing marks them.
- Check: a diff of the copy against the checkout at the recorded commit shows
  exactly six hunks. `inputs-manifest.md` records the hunk count and the sha256 of
  the diff and of the key, not the diff itself (the diff and the key are the
  answers); the per-file hashes and blob ids are in
  `experiment/inputs/planted-manifest.json`.
- The key (file, section, original text, planted text, the counterpart text) is
  kept with the inputs and read only by the planted-defect judges (§5.3). It is
  committed only after D1 is answered.
- A defect is **found** when a finding names the inconsistency at its changed
  site or its counterpart.
- The validity judges read the **copy** (§5.3), because that is what the
  reviewers read.

## 4. The fixed review prompt

The template is `platform/specs/Review-Methodology.md` §2, verbatim, as read on
2026-11-26. Its Role line says "a multi-tenant cloud platform" for every cluster;
that is kept by default (**D11, open**) so that only the delivery format varies. It
invites generic multi-tenant findings that judge V marks `INVALID`; this adds noise
to every format alike and is counted in the notes of §5.3. The prompt is un-primed:
it says nothing about expected findings, earlier rounds, the other formats or the
experiment. The one addition is a **Material** paragraph after the Role paragraph.
`experiment/inputs/<cell>/prompt.txt` is generated from the text below, one file
per cell, and each sha256 is logged (§6).

Common text, in this order:

> **Role.** You are a rigorous software / security architect reviewing a design
> spec for a multi-tenant cloud platform. Assume no prior knowledge beyond the
> provided material.
>
> **Material.** `{{MATERIAL}}`
>
> **Apply these four lenses, in priority order:**
>
> 1. **Oversights & functionality gaps** — missing states, unhandled cases,
>    behavior the design promises but never specifies.
> 2. **Feasibility / implementability** — can this actually be built as written;
>    under-specified contracts; "completed" milestones whose tests aren't done.
> 3. **Domain-specific correctness** — billing math, identity/epoch semantics,
>    isolation invariants, DR ordering, etc. — is the domain logic right.
> 4. **Security** — trust boundaries, authz, fail-closed behavior, data leakage.
>
> **Output format.** A prioritized list of findings. Each finding:
> `SEVERITY (CRITICAL/HIGH/MEDIUM/LOW)` / `location (file + section)` /
> `precise problem` / `concrete scenario that triggers it` / `specific fix`.
> Be specific — no padding, no generic advice.
>
> **MANDATORY closing instruction.** _"If the design references a concept, spec,
> subsystem, table, or mechanism that is NOT fully included in the provided
> material, list it under 'External dependencies I could not verify' and say
> exactly what you'd need to see to complete an implementation-grade review of
> it."_

`{{MATERIAL}}` per format:

| Format | Sentence                                                                                                                                                                                           |
| ------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `P`    | The material is the one attached file. It contains MANIFEST.md first, then every file listed in it, each under a ``## `<path>` `` heading; read every file listed in MANIFEST.md before answering. |
| `F`    | The material is the attached files, one per document, including MANIFEST.md; read every file listed in MANIFEST.md before answering.                                                               |
| `Z`    | The material is the attached archive; unpack it and read every file listed in MANIFEST.md before answering.                                                                                        |

Known asymmetries, accepted and stated: the `P` sentence describes structure the
other two lack, and the `Z` sentence instructs an action. "Read every file listed
in MANIFEST.md" is in all three and nudges toward reading everything, which can
mask a retrieval skip (H1); the uncited-file check and planted recall (§5.2, §5.3)
are what would show one.

If the template in the repository at the recorded commit differs from the text
above, the repository wins; the difference is a friction-log entry and this file
is corrected before the next cell.

## 5. Scoring

Per-answer fields and tables: [`scoring-sheet.md`](scoring-sheet.md).

### 5.1 Blinding (a script, not the manager)

- Raw answers: `answers/raw/<cell>.md`, named with format and service.
- **`blind.py`** (an M4 deliverable with its own tests) makes
  `answers/blind/<id>.md`. `<id>` is a random six-character string and the order
  in which judges receive answers is a seeded shuffle (the same seed rule as
  §2.4). The map from cell to blind id is the private file `answers/key.tsv`
  (§6). It does all of this, and lists what it changed beside each file:
  1. drops everything before the first finding and after the externals section;
  2. **normalises every `location`** to the cluster's canonical
     `<path> :: <heading>` by matching the basename and heading against
     `MANIFEST.md` (the same resolver for all formats, so `files/<name>`,
     ``## `<path>` `` and "section of the packed document" look alike); a location
     it cannot resolve becomes `UNRESOLVED`, with its text stripped as below;
  3. replaces by `[X]` only an **allow-list of delivery artefacts**: the file
     names `packed.md`, `archive.zip`, `files/`, `review.md`, `MANIFEST.md`,
     "Pasted text", and the sentence patterns "I unpacked", "I ran", "the archive
     contains", "attached file N", "could not open". Single common words (archive,
     extract, bundle, member, attached, packed) are **not** replaced: in
     specification text they are domain words.
- **Tests before R2** (and the results reported in sheet 3.5): the replacer is run
  over the pilot packs and over the `RS` and `RQ` specification text and must make
  no replacement there; the resolver is run on a hand-made set of 10 locations per
  format and its resolution rate per format is reported. A difference between
  formats in the resolution rate is a resolver defect to fix, not a result,
  because the uncited-file check (§5.2 item 5) depends on it.
- A judge never sees `key.tsv`, `answers/raw/`, `submission-log.tsv`,
  `hard-checks.md` or this protocol's §2. Judges are never told the expected
  share of valid findings, the winning format or how many reviewers found what
  ("Un-primed triage", `specs/Spec-Writing.md`). At most two judge sub-agents run
  at once.
- Hard failures are decided by script from the raw answer (§5.2), before blinding,
  so a visibly failed format (`CANNOT_OPEN`, empty) never reaches a judge.
- **Leak test.** 15 readable blind answers drawn at random (seeded) are each
  guessed for their format (`P`, `F` or `Z`) by two different judges: 30 guesses,
  each judge seeing the answers of one service at a time (the service is visible
  from style). Chance is one third. **Declared in advance: 17 or more correct is a
  leak** (p about 0.007 by chance; 15 correct would be p about 0.04, which is why
  15 is not enough; both recomputed). The two guesses on one answer are not
  independent and a modest leak (15 of 30) is missed, so the observed count is
  reported with its interval and "no leak found" is stated as weak evidence. On a
  leak, `blind.py` is extended with the observed fingerprints and the test is
  repeated once on the same answers (no submission); a second leak is reported and
  H1 and H2 are labelled "format visible to the judge".
- **Named judges.** Each judge is a local sub-agent named in `scoring-results.md`
  with its model id, effort and the date, written before the first judgement:
  **E** (extraction), **JD** and **JD-b** (grouping), **V1** and **V2** (validity),
  **PJ1** and **PJ2** (planted defects). They are never an online reviewer's
  service.

### 5.2 Hard checks (script, from the raw answer, no judgement)

These definitions are the only ones; §2.4, §5.5, §5.6, §8 and the sheet use them.

1. **Delivery check** (first, from the `-v` log recorded in C6). Pass requires all
   of: (a) the uploaded names equal the expected set (`P`: the packed file; `F`:
   the flat files with `MANIFEST.md`; `Z`: `archive.zip`), so the count is 1, N or
   1; (b) no paste event and no `review.md` upload, which is what inline
   concatenation looks like; (c) the typed message is the prompt file (equal
   sha256, or the adapter's typed text equals the prompt). A cell that fails is
   `rejected:delivery`: kept, never scored, never counted as a failure of the
   format, and re-run after the defect is fixed. A format that arrived as inline
   text is therefore never scored as `F`. The result is one line committed beside
   the cell as `<cell>.delivery`.
2. **Failure types.** An attempt fails with at most one of three **delivery
   failure** types, tested in this order:
   - `refused`: the service or `ah ask` reported the attachment (count, size or
     type) as refused.
   - `cannot-open`: the answer is `CANNOT_OPEN` lines, or none of its `location`s
     resolves to a file of the cell's manifest.
   - `cut`: wall-clock within 60 s of `--timeout`, or the Gemini "check back later"
     placeholder, or the `-v` log lacks the completion line recorded in R0. **The
     completion-line test is used only after the two `RQ` `r1` `P` answers of R2
     (or the probes) show the line while being complete by the other tests**; if
     they do not, the test is dropped and the fact recorded. It can never fail an
     answer before that.
3. **Answer-quality flags** (never a failure type, never count toward unsupported,
   reported beside `P`'s on the same service, because a model produces them at some
   base rate on every format): `short` (under 400 characters), `no-externals`
   (no "External dependencies I could not verify" section) and `externals-not-last`
   (a section follows it). An answer with `no-externals` but no `cut` evidence is
   flagged, not failed.
4. **Cell failure.** A cell **fails when both of its attempts fail** with a
   delivery failure type (§8: one retry per cell, for every type, `refused`
   included). The cell's type is the type of its last attempt. A cell with one
   failed attempt and one good one is not failed; the first-attempt failures are
   counted and reported separately (sheet 3.1), so a format that fails half its
   first attempts is visible. The scored attempt is always the last.
   `rejected:*`, `blocked:*`, `not-run:*` and defect-caused attempts (§8) are not
   failures.
5. **Unsupported.** A format is **unsupported on a service** when two or more of
   its matrix cells on that service are failed cells **of a delivery failure type
   that `P` on that service shows in no failed attempt of any of its cells** (for
   `P` itself: two or more failed cells of any delivery failure type). `RS-F-GM`,
   `RS-Z-GM` and stopped cells are not failures and are not counted. Ladder cells
   are not format cells and do not count; they have their own rule (§5.6).
6. **Context bleed**: a `location` naming a file not in the cell's `MANIFEST.md`,
   or a reference to another cluster. Rejected and re-run; never scored. With the
   isolation precondition (rule 2) this is the check for leakage from another
   cluster; it cannot see leakage between formats of the same cluster, which is
   why rule 2 is a precondition.
7. **Wrong modality**: from the `-v` log and the UI (`modality_observed`).
8. **Uncited files**: the number of the cluster's specification files (primer
   excluded) that no normalised `location` names. A binary check per file, not a
   graded rate.
9. **False externals**: an externals entry naming a document in the supplied
   material (checked against `MANIFEST.md`; mechanisms by V). Count and share.
10. **Wall-clock** and **retries**: from the log. Descriptive only (queueing and
    reasoning budget dominate, not format).

### 5.3 Judged measures

Order of the pipeline: E, then JD, then PJ1 and PJ2 (`RS` and ladder), then V1 and
V2 on what remains. **Scoring starts after the last submission of the run being
scored** (the full run: after R9 and its retries; the minimum subset: after R5),
because JD pools answers and so `P1`'s denominator is fixed only then. A minimum
subset's `P1` is not comparable with a full run's.

- **E** lists each finding (reviewer severity, location, problem, scenario, fix)
  and the externals list, copied not re-written. Only the **scored attempts** of
  cells (§5.2 item 4) enter the pool.
- **JD** pools the extracted findings of every scored answer of one cluster and
  groups the same problem into one group. Grouping granularity moves the overlap
  figures, so JD's output for `RQ` is made again by **JD-b** and the group counts
  and the share of finding pairs grouped alike are reported. Overlap figures (H5,
  `J` in §5.4) carry that caveat. Ladder rungs `LD2` and `LD3` are each pooled with
  their own answers (four per rung); `P1` is not compared across rungs.
- **PJ1 and PJ2** (`RS` and the ladder) each read the key (§3.4) and the extracted
  findings of an answer and mark each of the six defects `FOUND` or `NOT FOUND`,
  naming the finding; the answer's recall is the count both agree on, a
  disagreement counting as `NOT FOUND`. Groups that contain a finding both agree
  is a planted-defect finding are **tagged and excluded** from `P1`, `P2` and the
  pooled union; planted defects are scored by `P3` only.
- **V1** reads, for each group, the group's text without the reviewer's severity,
  without which answers produced it or how many, and the specification files
  named by the group's location plus the primer, **not the whole cluster**. For
  `RS` and the ladder these are the **planted copy**, because that is what the
  reviewers read. It answers `VALID` (quote the lines or name the missing
  mechanism), `INVALID` (the spec already says it, a misreading, or the location
  does not exist) or `UNCLEAR`, and assigns its own **severity**. `UNCLEAR` counts
  as not valid and its rate is reported per format. Groups go to a judge in
  batches of at most 20 per call.
- **V2** independently judges every group V1 rated `VALID` with `CRITICAL` or
  `HIGH`, plus a seeded sample of 30 other groups, plus a seeded sample of 15
  groups V1 rated `INVALID` whose reviewer severity was `CRITICAL` or `HIGH`. Raw
  agreement and the 2 x 2 table are reported (kappa is dominated by prevalence on
  a mostly `VALID` sample and is not used). A disagreement is recorded as
  `UNCLEAR`.

**Primary measures**, per answer:

1. `P1`: valid `CRITICAL/HIGH` groups (V's severity, after V2) divided by the
   number of such groups in the cluster's pooled union over all its scored
   answers (so clusters of different size are comparable);
2. `P2`, **upheld rate**: valid / distinct;
3. `P3`, planted-defect recall (`RS` and the ladder only): found of 6. It exists
   for **one cluster** (`RS`) and is reported per cell with that cluster's own
   two-rep range; it is not part of the cluster-agreement screen of §5.5.

**Secondary** (reported, never a gate): valid groups divided by the pooled valid
union, valid per KB of answer (volume bias), false externals, `UNCLEAR` rate.

### 5.4 Run-to-run variance (observation, not a test)

Per cell: the range |r1 - r2| of each primary measure, and
J = |valid(r1) ∩ valid(r2)| / |valid(r1) ∪ valid(r2)| over group ids. The noise
figure is **per service, over that service's cells that ran** (up to 9 on
ChatGPT, 7 on Gemini after the four `not-run:predicted` cells). With n = 2 a mean
range is a rough scale, not a standard error and not a bound. Gemini's figures
hold only if the isolation precondition passed (rule 2); under a waiver they carry
"isolation not established".

### 5.5 What may be concluded

Three clusters per service, two reps each; the unit of comparison is the
**cluster**. A block's value is the mean of its two reps. Gemini's `F` and `Z`
have two clusters (`RQ`, `BP`).

- **Decidable (hard failures only):** per format and service, the counts of
  failed cells by delivery failure type, first-attempt failures, `rejected`,
  `not-run` and uncited files, and the probe results. **Unsupported** is the rule
  of §5.2 item 5, and nothing else. The answer-quality flags are reported beside
  `P`'s and never decide it.
- **Descriptive, not decidable:** for each pair of formats on each service, the
  paired difference of `P1` and `P2` in each cluster where both cells ran, next to
  the larger of the two cells' own r1 to r2 ranges. No threshold decides a winner.
  Quality ranking at this n has no power; "indistinguishable at this n" is the
  expected outcome. A simulation of pure noise (two draws per cell, normal;
  recomputed here, 200,000 trials) gives the chance that one cluster's difference
  exceeds the larger range as about 22 percent, and that all clusters agree in
  sign and exceed it as 0.24 percent for 3 clusters and 2.3 percent for 2.
  **A difference larger than the ranges and of one sign in all 3 clusters is
  reported as a pattern worth repeating** and is input to a follow-up experiment,
  never to the recommendation. That label is available only where a pair has three
  clusters (all pairs on ChatGPT, and none of the `F` and `Z` pairs on Gemini);
  elsewhere differences are reported and never labelled. Pairs and measures:
  `P1` and `P2` give 6 pair-measure comparisons on ChatGPT and 6 on Gemini; `P3`
  adds 3 single-cluster comparisons on ChatGPT (`RS`) and none on Gemini (its `F`
  and `Z` have no `RS` cell), reported and not screened.
- **Default on a tie:** the packed file `P` is the default delivery. This is a
  default, not a finding (§9).

### 5.6 Fall-off test (size ladder)

Rungs `RS`, `LD2`, `LD3`, per service, format `P`. The cap is reported as a
bracket (the largest rung that did not fall off, and the next); this experiment
does not narrow it, and no rule says the bracket is too wide.

- **Hard fall-off (decidable):** a refused, `cannot-open`, `cut` or timed-out
  answer at a rung in either rep. Gemini `LD2` and `LD3` are expected to fall off here
  (over the reported window), and the Gemini bracket is (`RS`, `LD2`) by
  construction (§2.2).
- **Descriptive:** planted-defect recall `P3` per rung and rep, beside the `RS`
  rung's own r1 to r2 range, and findings per 10K tokens, as context. **There is no
  soft fall-off rule.** The count of `RS` files with a valid finding was dropped:
  an answer has a bounded length, so at a larger rung it covers fewer `RS` files
  without reading worse, and the measure cannot tell the two apart.

## 6. Submission log and answer storage

- Log: `experiment/submission-log.tsv`, append-only, one line per submission,
  failures and retries included, written **before** the answer is read. Columns:
  `utc_start`, `utc_end`, `host`, `profile`, `service`, `cell`, `attempt`,
  `block_order` (the formats that ran in the block, in order, for example
  `Z,P,F`; flagged `split-day` when a block crossed a day), `modality` (derived
  from the command line, must be `deep-think`), `modality_observed`, `driver`,
  `ah_version`, `prompt_sha256`, `input_sha256`, `command` (exact), `args_check`
  (`ok` from Appendix A), `exit_code`, `answer_path`, `bytes`, `status` (`ok`,
  `rejected:<reason>`, `blocked:<reason>`, `failed:<type>`, `not-run:<reason>`),
  `conversation_id` (from `-v` when printed, else `-`). An answer whose
  `modality_observed` is not Pro Extended or Deep Think is `rejected:modality`,
  kept and re-run.
- Answers: `experiment/answers/raw/<cell>.md` (stdout, verbatim) for attempt 1 and
  `<cell>.a<N>.md` for attempt N of 2 or more (`<cell>.a2.md` for the retry). Beside
  each answer, with the same stem, are `.stderr` (the `-v` log), `.delivery` (the
  §5.2 item 1 line), `.meta.json` (the argv, timings and prompt digests, written by
  the harness) and `.check.json` (the §5.2 hard checks, written by `check`), so a
  retry has `<cell>.a2.stderr`, `<cell>.a2.delivery`, `<cell>.a2.meta.json` and
  `<cell>.a2.check.json`. The log's `answer_path` is the answer's path. Rejected, cut and bled answers are
  kept, with the reason in the log; nothing is deleted. **Before D1 lets anything
  be pushed, read one `.stderr` for page content (a browser adapter's debug log
  can hold snapshots of the private specs); if it does, commit only a filtered
  copy.** Blind copies and the key: `experiment/answers/blind/`,
  `experiment/answers/key.tsv` (cell to blind id; **no judge reads it**).
- Results, in three places so that no judge sees a cell id beside a blind id:
  hard-check blocks by cell id go to `experiment/hard-checks.md` (judges never
  read it); judged blocks by **blind id only** go to `experiment/scoring-results.md`
  (the file the named judges write to); the join by `key.tsv` is made by script
  after judging and goes with the aggregates to `experiment/analysis.md` (M5), each
  claim citing a raw answer path or a log line. The template file itself is never
  filled in.
- Commit (path-limited) after every cell: the log line, the raw answer and its
  four sidecars (`.stderr`, `.delivery`, `.meta.json`, `.check.json`).

## 7. Command lines

Run from the worktree root on the host that owns the profile. `<P>` is the browser
profile the operator names for that service.

```bash
cell=RQ-P-CG-r1                  # <cluster>-<format>-<service>-<rep>
d=milestones/2026-11-25-Spec-Review-Campaign.data/experiment
b=<bulk>                         # the bulk inputs directory (§3.3)
cmd=(ah ask --deep-think --incognito --non-interactive --service chatgpt
     --browser-profile "<P>" --timeout 3600 --no-stream -v
     --prompt-file "$d/inputs/$cell/prompt.txt" --upload "$b/RQ/packed.md")
# Appendix A; the array is passed as argv, so a profile name with a space survives
python3 -I "$d/../tools/check_cmd.py" --prompt-sha256 "<sha256 from inputs-manifest.md>" "${cmd[@]}" || exit 1
"${cmd[@]}" > "$d/answers/raw/$cell.md" 2> "$d/answers/raw/$cell.stderr"
echo "exit=$?"
python3 -I "$d/../tools/run_cell.py" check "$cell" --attempt 1   # §5.2 item 1: writes $cell.delivery and $cell.check.json
```

`tools/run_cell.py run <cell> --attempt <N>` builds this exact argv for every cell
(the profile and the driver come from `experiment/run-config.json`), checks it,
refuses unless the guards hold, runs it and writes the answer, the `.stderr`
and `.meta.json` files and the log line; `check` then writes `.delivery` and
`.check.json`.

- Gemini: `--service gemini`. `F`: one `--upload` per flat file in
  `$b/<cluster>/files/`, manifest last. `Z`: one `--upload
"$b/<cluster>/archive.zip"`.
- `--prompt-file` is the typed message and `--upload` the native upload, for `P`,
  `F` and `Z` alike. **That is the behaviour the experiment needs, not today's**
  (§3.1 C1, C2): `--attach-file` is today's alias of `-f/--file`, which prepends
  file text to the question, so a command written with it would succeed as inline
  concatenation; no cell uses it. What distinguishes the two is the delivery
  check of §5.2 item 1, not the command line. The flag name `--upload` is the
  prototype's (D14, question 1); if the amendment to `specs/CLI/ai-workflow.md`
  (D10) names it otherwise, edit this section and the harness's `attach_flag` (a
  recorded protocol change) before the first affected cell. The amendment's new flags, and `--incognito`, `--non-interactive`
  and `-v` (all absent from the spec's OPTIONS block today), are spec drift to
  record in §9.
- **Mechanical check before every run** (Appendix A): the argv is tested by token,
  not by substring, and a flag may be written `--flag value` or `--flag=value`. It
  requires exactly one `--deep-think` or `--pro`, once; `--incognito` (once, not
  switched off), `--non-interactive`, `--timeout 3600` and `--service chatgpt` or
  `gemini`, each once; it rejects `--instant`, `--think`, `--xthink`,
  `--deep-research`, `--allow-login`, `--continue-session`, `--session`, `--all`,
  `--with-agents`, `--only-agents`, `--include`, `--exclude`, `--api-base-url`,
  `--no-incognito`, `--temporary` and `--model`. A substring test is wrong:
  `--pro` is inside `--prompt-file`, which every command carries, so a command with
  no `--deep-think` would pass (run on 2026-11-26). With `--prompt-sha256` it also
  verifies that the prompt file's sha256 equals the one in `inputs-manifest.md`.

## 8. Failure handling

A **cell failure** (§5.2 item 4) is a result and is recorded. A **tool defect** is
also a friction-log entry ([`../friction-log.md`](../friction-log.md)), an issue in
agent-harbor's `issues/`, and a fix in a worktree on a host with spare capacity
(S8: the fix blocks no other cell). A cell hit by a defect is re-run after the
fix; the first attempt stays in the log and is not a failure.

**One driver per service.** The driver (`electron` or `--browser`) is decided per
service before R1 and used for every cell of that service. A challenge is not
retried with another driver mid-matrix: stop that service, log `blocked:challenge`,
friction entry and issue. If the operator then switches the driver, analyses never
mix drivers within a service: affected cells are re-run (contingency) or reported
in their own stratum.

| Failure                                                                                                | Defect or cell?                                                                         | Action                                                                                                                                                                                                      |
| ------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Login required (`not_authenticated`, fast, from `--non-interactive`)                                   | Environment; nothing was submitted                                                      | Stop that profile, log `blocked:login`, `fleet-campaign ask-creds`. Never extract or import credentials. Resume                                                                                             |
| Captcha or bot challenge                                                                               | Defect if it recurs on the default driver                                               | Stop that service, `blocked:challenge`, friction entry and issue (see the driver rule above)                                                                                                                |
| Usage limit reached                                                                                    | A budget fact                                                                           | Stop that service, `blocked:limit` with the reset time, run the other. **Never fall back to a weaker modality.** A block interrupted this way resumes next day as `split-day` (§2.4). It answers part of D9 |
| Attachment refused (count, size or type) and `ah ask` reported it clearly                              | Attempt failure `refused` (§5.2 item 2)                                                 | `failed:refused:<message>`; keep as evidence; **one retry like every other failure**; two failed attempts make a failed cell                                                                                |
| Attachment silently dropped, a hang on the upload chip, a generic error                                | Defect in `ah ask` or the adapter (M6); the delivery check (§5.2 item 1) catches a drop | `rejected:delivery`, friction entry, issue, fix; re-run afterwards                                                                                                                                          |
| Wrong message placement (instruction inside the attachment, or material typed as the message), in `-v` | Defect (§3.1 C2); the same delivery check                                               | Stop all cells of that service; fix; re-run what was affected                                                                                                                                               |
| First ChatGPT submission fails in temporary chat (Pro, attachment)                                     | Defect or an environment fact (`unknown`, §3.2); not a format result                    | Record in `preflight.md`; the operator decides whether to proceed without `--incognito`, which is a waiver of the plan's isolation rule (rule 2); do not score                                              |
| `cannot-open` or `cut` (§5.2 item 2)                                                                   | Attempt failure. Defect instead if the `-v` log shows `ah ask` returned early           | Keep raw, one retry. Two failed attempts: `failed:<type>` for the cell                                                                                                                                      |
| Answer-quality flag only (`short`, `no-externals`, `externals-not-last`, no cut evidence)              | Not a failure                                                                           | Scored; flag counted beside `P`'s                                                                                                                                                                           |
| Context bleed (§5.2 item 6)                                                                            | Defect in isolation if it recurs                                                        | Reject, keep, re-run, `rejected:bleed`. Two on one profile: stop that profile and file the issue                                                                                                            |
| Wrong modality                                                                                         | Defect in the adapter's mode selection                                                  | Discard, `rejected:modality`, friction entry, issue, re-run after the fix                                                                                                                                   |

Retry cap: one per cell, for every failure type; probes are not retried. A cell
with two failed attempts is recorded as failed and the matrix moves on; it stays
in the tables. The **first-attempt** failures are counted separately from failed
cells, and the scored attempt is always the last.

## 9. From results to the recommendation

Per service, in this order:

1. **Supported shapes.** Drop any format unsupported on that service (§5.2 item 5,
   hard failures only) and any shape `ah ask` cannot deliver (a defect, fixed
   first).
2. **Quality.** There is no ranking to apply (§5.5). The recommendation is `P`, the
   simplest shape and the only one `ah bundle` emits today, **stated as a default
   and not as a win**. If `P` is unsupported on a service and another shape is
   supported, that shape is recommended for that service, on the hard-failure
   evidence alone. If none is supported, the result is "no shape works at this
   size". A "pattern worth repeating" (§5.5) becomes a proposed follow-up
   experiment (more repetitions, one cluster), not a recommendation.
3. **Per service.** The recommendation can differ only where step 2 differs.
4. **Size cap per shape.** The largest rung that did not fall off (§5.6), in tokens
   and files, per service, as a bracket. On Gemini it is (`RS`, `LD2`) by
   construction.
5. **Reviewer instruction.** The `{{MATERIAL}}` sentence of the recommended shape,
   with the manifest, becomes part of the standard reviewer prompt.

Spec sections this result would amend, each as a `Proposed` amendment with file,
section, new text and reason, reported to the operator (D6; nothing is approved):

- `specs/Spec-Writing.md`: the bundle and delivery rules (shape per service, size
  caps, the unpacking sentence, `MANIFEST.md` and per-file revision), the
  flag-externals instruction as part of the standard reviewer prompt.
- `specs/CLI/ai-workflow.md`: `ah ask --attach-file` (native, repeatable, archive
  where supported, a clear error where not, one `-v` line per upload and for the
  typed message), `--attach-bundle` delivering the chosen shape, the deep-think
  timeout default, a per-service capability table, the Gemini `--incognito` gap,
  and the flags the binary has and the spec lacks (`--incognito`,
  `--non-interactive`, `-v`, `--attach-file`).
- `specs/Configuration.md`: `[bundles.*]` keys for output shape, per-service size
  and file-count caps, manifest and revision recording; the `[ask]` timeout.
- `platform/specs/Review-Methodology.md`: its token table and the 190K budget,
  replaced by the measured caps (the friction log of 2026-11-25 says the table is
  stale).
- Later, in M6 and not from this file: the 2026-07 case study and
  `Agentic-Loop-Design-Insights.md`.

## 10. Before the first submission

1. The review findings and their resolutions are committed beside this file
   (both rounds), and whether a further independent read of this revision is
   needed is the manager's decision (M3 verification).
2. R0 is complete and `preflight.md` is committed, including the seed, the
   tokeniser ratio, the Gemini tier and memory setting, the `ah ask --help` hash
   and the `-v` lines of C6.
3. Inputs exist; `inputs-manifest.md` lists the commits, one hash line per prompt
   and input file (`<digest>  <key>`, §3.3), token counts (checked with
   Appendix B) and, for the planted copy, the hunk count and the sha256 of the
   diff (§3.4); `build_inputs.py --check` exits 0; the Appendix A tests, the
   delivery check's tests (`test_run_cell.py`) and `blind.py`'s tests (replacer
   and resolver, §5.1) pass.
4. The operator has named host and profile for each service (D12), has answered or
   consciously deferred D9, has answered D13, and D10 has landed (or only
   `PR-M-GM` and `P0` run). For Gemini, the memory setting is off and `PR-M-GM`
   has passed (rule 2).

## 11. Assumptions made in this draft

- The `ah ask` behaviour in §3.1 is from reading source on 2026-11-26. Nothing was
  submitted. R0 confirms it with the installed `ah`.
- ChatGPT turns a large paste into one text attachment and Gemini receives one
  `review.md`; both are "one attached file" for `P` under the smoke arm only. In
  the matrix `P` is a native upload (C2). Whether the service reads it in full is
  not knowable offline.
- D2 (skip ledgers) is the manager's default, not an answer.
- Judges are local sub-agents, not online reviewers, and run no `ah ask`.
- The probe files use text from a public specification.
- The `-v` log carries upload and typed-message lines once D10 lands (C6). If it
  does not, that is a defect fixed before any cell.

## Appendix A. Command check (token-exact)

Save as `tools/check_cmd.py` (the tools author may add log-line checks around it).
On 2026-11-26 the code below passed the tests below, run with `python3 -I`.

```python
import hashlib, shlex, sys

FORBIDDEN = {"--instant", "--think", "--xthink", "--deep-research", "--allow-login",
             "--continue-session", "--session", "--all", "--with-agents",
             "--only-agents", "--include", "--exclude", "--api-base-url",
             "--no-incognito", "--temporary", "--model"}
ONCE = ("--deep-think", "--pro", "--incognito", "--non-interactive", "--timeout", "--service")


def flags_of(argv):
    """name -> list of values; a value is the text after `=`, else the next token."""
    out = {}
    for i, tok in enumerate(argv):
        if tok.startswith("--") and tok != "--":
            name, eq, val = tok.partition("=")
            nxt = argv[i + 1] if i + 1 < len(argv) else ""
            out.setdefault(name, []).append(val if eq else nxt)
    return out


def check(argv: list[str]) -> list[str]:
    """Return the violations; an empty list means the command may run."""
    if argv[:2] != ["ah", "ask"]:
        return ["not an `ah ask` command"]
    if "--" in argv:
        return ["bare `--` hides later tokens"]
    flags = flags_of(argv[2:])
    bad = [f"forbidden {f}" for f in sorted(FORBIDDEN & flags.keys())]
    bad += [f"{f} given more than once" for f in ONCE if len(flags.get(f, [])) > 1]
    if ("--deep-think" in flags) == ("--pro" in flags):
        bad.append("need exactly one of --deep-think / --pro")
    for need in ("--non-interactive", "--timeout", "--service", "--incognito"):
        if need not in flags:
            bad.append(f"missing {need}")
    if flags.get("--incognito", [""])[0].lower() in ("no", "false", "0", "off") or any(
            tok.lower().startswith("--incognito=") and tok.partition("=")[2].lower() not in ("true", "yes")
            for tok in argv):
        bad.append("--incognito must not be switched off")
    if flags.get("--timeout", [""])[0] != "3600":
        bad.append("--timeout must be 3600")
    if flags.get("--service", [""])[0] not in ("chatgpt", "gemini"):
        bad.append("--service must be chatgpt or gemini")
    return bad


def check_prompt_sha256(argv: list[str], expected: str) -> list[str]:
    """The `--prompt-file` must hash to the value in inputs-manifest.md."""
    names = flags_of(argv).get("--prompt-file", [])
    if len(names) != 1:
        return ["need exactly one --prompt-file"]
    try:
        digest = hashlib.sha256(open(names[0], "rb").read()).hexdigest()
    except OSError as e:
        return [f"cannot read prompt file: {e}"]
    return [] if digest == expected.lower() else ["prompt file sha256 differs"]


if __name__ == "__main__":
    args = sys.argv[1:]
    expected = None
    if args[:1] == ["--prompt-sha256"]:
        expected, args = args[1], args[2:]
    argv = shlex.split(args[0]) if len(args) == 1 else args   # a string or the argv itself
    problems = check(argv) + (check_prompt_sha256(argv, expected) if expected else [])
    print("\n".join(problems) or "ok")
    sys.exit(1 if problems else 0)
```

Tests (`base` is a valid ChatGPT argv; each line must hold):

- `check(base) == []` and the same with `--deep-think` replaced by `--pro`, and with
  `--timeout=3600` and `--service=chatgpt` written with `=`.
- `check(base without "--deep-think") != []` (the `--prompt-file` case: `--pro`
  is a substring of it).
- `base + ["--think"]`, `["--continue-session"]`, `["--deep-think", "--pro"]`, a
  second `["--deep-think"]`, `["--no-incognito"]`, `["--temporary"]`,
  `["--model", "gpt-4o"]` and a second `["--timeout", "120"]` are each non-empty.
- `--incognito=no`, no `--non-interactive`, `--timeout 120` and `--service claude`
  are each non-empty.
- A wrong `--prompt-sha256` gives a violation; the right one gives none.

## Appendix B. Ladder check

The committed `tools/ladder_check.py` does this and more: it recomputes the pilot
rows of §2.1 (files, ledgers, the Gemini cap, the flat-name rule) and checks seam
adjacency, the one-repository rule and the text of this protocol and the scoring
sheet. Run `python3 -I tools/ladder_check.py --table master-table-v2.json`; it
exits 0 only when every quoted figure matches. The sketch below is the core of the
rung computation (it counts a path that is both spec and primer twice; the
committed script reports that and does not).

```python
import json, sys
t = json.load(open(sys.argv[1]))
cl = {c["name"]: c for c in t["clusters"]}
RUNGS = {
 "RS":  (120000, ["rb-test-edges-daemons-and-resources"]),
 "LD2": (240000, ["rb-test-edges-daemons-and-resources", "rb-hcr-and-codetracer-integration"]),
 "LD3": (450000, ["rb-test-edges-daemons-and-resources", "rb-hcr-and-codetracer-integration",
                  "rb-build-engine-and-incremental-invalidation"]),
}
for rung, (target, names) in RUNGS.items():
    spec, primer = {}, {}
    for n in names:
        for co, fl in cl[n]["files"].items():
            spec.update({(co, f[0]): f[1] for f in fl if len(f) < 3})   # 3rd element "L" = ledger, excluded (D2)
        for co, fl in cl[n]["primer"].items():
            primer.update({(co, f[0]): f[1] for f in fl})                # primer once
    tok = (sum(spec.values()) + sum(primer.values())) // 4
    print(f"{rung}: {len(spec)} spec files + {len(primer)} primer = {len(spec)+len(primer)} paths, "
          f"{tok} tokens, {tok/target:.2f} of target, repos {sorted({k[0] for k in spec})}")
```
