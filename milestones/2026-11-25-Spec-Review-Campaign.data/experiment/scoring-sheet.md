<!-- cspell:ignore runquota kappa uncited unscored tokeniser -->
<!-- markdownlint-disable MD013 -->

# Scoring sheet (template)

Fill-in template for [`protocol.md`](protocol.md) §5 (revised after
[`protocol-review.md`](protocol-review.md) and
[`protocol-review-2.md`](protocol-review-2.md)). **Do not fill in this file.** The
definitions of failure, cell failure and "unsupported" are protocol §5.2 items 2 to
5, and nowhere else. Three places receive filled blocks, so that no judge sees a
cell id beside a blind id (protocol §6):

- `hard-checks.md`: Part 2a, once per cell, **by cell id**; judges never read it.
- `scoring-results.md`: Part 2b, once per scored answer, **by blind id only**.
- `analysis.md` (M5): the aggregate tables (Part 3), after a script has joined the
  two through the private `answers/key.tsv` (cell to blind id).

Every number cites its source: a blind answer id, a judge output, or a
submission-log line.

Codes: clusters `RQ` runquota-observation-store, `RS` rb-test-edges-daemons-and-resources,
`BP` bod-partner-finance, `LD2` and `LD3` the ladder rungs; formats `P` packed, `F`
files, `Z` zip; services `CG` ChatGPT Pro Extended, `GM` Gemini Deep Think; reps
`r1`, `r2`. A **block** is one cluster on one service in one repetition.

Judges (named, with model id, effort and date, written before the first
judgement): E extraction, JD and JD-b grouping, V1 and V2 validity, PJ1 and PJ2
planted defects.

## Part 1. Cell index (private; it holds cell ids and goes with the hard checks)

One row per planned submission. There is **no blind id column**: the map is the
private `answers/key.tsv`. `Status` is the final log status. `Order` is the
position of the format in its block's logged `block_order`; a block that crossed a
day is `split-day`.

Matrix (36 planned, **32 run**): every `<cluster>-<format>-<service>-<rep>` for
cluster in `RQ RS BP`, format in `P F Z`, service in `CG GM`, rep in `r1 r2`, except
`RS-F-GM-r1`, `RS-F-GM-r2`, `RS-Z-GM-r1` and `RS-Z-GM-r2` (15 files against
Gemini's 10-file cap, vendor claim, applied to files and zip alike): recorded
`not-run:predicted (15 > 10)`, which is not a failure, run only if the optional
probes `PR-F11-GM` and `PR-Z11-GM` show the cap does not bind. Ladder (8, in `P`):
`LD2-P-<service>-<rep>` and `LD3-P-<service>-<rep>`. Probes (3, plus 2 optional):
`PR-M-GM` (the Gemini marker test; one more prompt is typed by the operator),
`PR-Z-CG`, `PR-F13-CG`, optional `PR-F11-GM`, `PR-Z11-GM`. Smoke arm (2, only
without native upload, unscored, never pooled): `RQ-P0-CG`, `RQ-P0-GM`. Planned
total: **43**.

| Cell        | Step | Order in block | Log line | Delivery check | Status | Scored |
| ----------- | ---- | -------------- | -------- | -------------- | ------ | ------ |
| PR-M-GM     | R1   | n/a            |          | n/a            |        | n/a    |
| PR-Z-CG     | R1   | n/a            |          |                |        | n/a    |
| PR-F13-CG   | R1   | n/a            |          |                |        | n/a    |
| RQ-P-CG-r1  | R2   |                |          |                |        |        |
| RQ-F-CG-r1  | R2   |                |          |                |        |        |
| RQ-Z-CG-r1  | R2   |                |          |                |        |        |
| RQ-P-GM-r1  | R2   |                |          |                |        |        |
| RQ-F-GM-r1  | R2   |                |          |                |        |        |
| RQ-Z-GM-r1  | R2   |                |          |                |        |        |
| RS-P-CG-r1  | R3   |                |          |                |        |        |
| RS-F-CG-r1  | R3   |                |          |                |        |        |
| RS-Z-CG-r1  | R3   |                |          |                |        |        |
| RS-P-GM-r1  | R3   | n/a            |          |                |        |        |
| RQ-P-CG-r2  | R4   |                |          |                |        |        |
| RQ-F-CG-r2  | R4   |                |          |                |        |        |
| RQ-Z-CG-r2  | R4   |                |          |                |        |        |
| RQ-P-GM-r2  | R4   |                |          |                |        |        |
| RQ-F-GM-r2  | R4   |                |          |                |        |        |
| RQ-Z-GM-r2  | R4   |                |          |                |        |        |
| LD2-P-CG-r1 | R5   | n/a            |          |                |        |        |
| LD2-P-GM-r1 | R5   | n/a            |          |                |        |        |
| BP-P-CG-r1  | R6   |                |          |                |        |        |
| BP-F-CG-r1  | R6   |                |          |                |        |        |
| BP-Z-CG-r1  | R6   |                |          |                |        |        |
| BP-P-GM-r1  | R6   |                |          |                |        |        |
| BP-F-GM-r1  | R6   |                |          |                |        |        |
| BP-Z-GM-r1  | R6   |                |          |                |        |        |
| RS-P-CG-r2  | R7   |                |          |                |        |        |
| RS-F-CG-r2  | R7   |                |          |                |        |        |
| RS-Z-CG-r2  | R7   |                |          |                |        |        |
| RS-P-GM-r2  | R7   | n/a            |          |                |        |        |
| BP-P-CG-r2  | R8   |                |          |                |        |        |
| BP-F-CG-r2  | R8   |                |          |                |        |        |
| BP-Z-CG-r2  | R8   |                |          |                |        |        |
| BP-P-GM-r2  | R8   |                |          |                |        |        |
| BP-F-GM-r2  | R8   |                |          |                |        |        |
| BP-Z-GM-r2  | R8   |                |          |                |        |        |
| LD3-P-CG-r1 | R9   | n/a            |          |                |        |        |
| LD3-P-GM-r1 | R9   | n/a            |          |                |        |        |
| LD2-P-CG-r2 | R9   | n/a            |          |                |        |        |
| LD2-P-GM-r2 | R9   | n/a            |          |                |        |        |
| LD3-P-CG-r2 | R9   | n/a            |          |                |        |        |
| LD3-P-GM-r2 | R9   | n/a            |          |                |        |        |

Count: 3 + 6 + 4 + 6 + 2 + 6 + 4 + 6 + 6 = 43. Not run, listed here and never
failures: `RS-F-GM-r1`, `RS-F-GM-r2`, `RS-Z-GM-r1`, `RS-Z-GM-r2`
(`not-run:predicted`), and any cell stopped by the stop rule (`not-run:stopped`).
Retries get their own line in the submission log and a `.a<N>` suffix on the answer
and on each of its sidecars (`answers/raw/<cell>.a2.md`, `.a2.stderr`, `.a2.delivery`,
`.a2.meta.json`, `.a2.check.json`; attempt 1 has no suffix); the scored attempt is always the last one, and only scored attempts are pooled.

## Part 2a. Per-cell hard-check block (to `hard-checks.md`, by cell id)

```text
### <cell id>
```

Hard checks (script, from the raw answer, before blinding; protocol §5.2). The
script's record of each attempt is `answers/raw/<cell>[.a<N>].check.json`, beside
`.delivery` (the delivery line) and `.meta.json` (argv, wall-clock, prompt and input
digests); the Source column cites those files and the submission-log line:

| Field                                                                                    | Value                                    | Source |
| ---------------------------------------------------------------------------------------- | ---------------------------------------- | ------ |
| Cluster commit(s), input sha256, planted copy used (RS and ladder)                       |                                          |        |
| Delivery check (uploaded names, count, no paste or `review.md`, typed message hash)      | pass / `rejected:delivery`               |        |
| Attempt scored (the last), attempts used, first-attempt failure type, final failure type | none / `refused` / `cannot-open` / `cut` |        |
| Answer-quality flags (not failures): `short`, `no-externals`, `externals-not-last`       | which                                    |        |
| Context bleed (location outside manifest)                                                | yes / no                                 |        |
| Modality observed                                                                        |                                          |        |
| Block order of this block, position of this cell, `split-day`?                           |                                          |        |
| Date and time of day (UTC)                                                               |                                          |        |
| Wall-clock (seconds), descriptive                                                        |                                          |        |
| Answer bytes                                                                             |                                          |        |
| Uncited specification files (primer excluded), and which                                 |                                          |        |
| Externals listed, false externals, false-external share                                  |                                          |        |

## Part 2b. Per-answer judged block (to `scoring-results.md`, by blind id only)

```text
### <blind id>   judges: E <name> / JD <name> / V1 <name> / V2 <name> / PJ1, PJ2 <names> (RS and ladder)
```

No cell id, format, service, date or block order appears in this block.

Judged measures (blind):

| Field                                                                    | Value | Source |
| ------------------------------------------------------------------------ | ----- | ------ |
| Findings extracted (E), distinct findings (JD), groups tagged planted    |       |        |
| Valid / invalid / unclear (V1, after V2 disagreements set to unclear)    |       |        |
| Valid `CRITICAL/HIGH` by V's severity                                    |       |        |
| **P1.** Valid `CRITICAL/HIGH` / cluster union of such groups             |       |        |
| **P2.** Upheld rate (valid / distinct)                                   |       |        |
| **P3.** Planted defects found of 6 (RS and ladder; PJ1 and PJ2 agree)    |       |        |
| Valid groups / cluster valid union (secondary)                           |       |        |
| Valid per KB of answer (secondary)                                       |       |        |
| Valid group ids (for overlap)                                            |       |        |
| Notes (judge caveats; generic multi-tenant findings marked invalid; D11) |       |        |

Per-finding table, for traceability of V (one row per group the answer is in):

| Group id | Reviewer severity | V severity | Normalised location | V1  | V2 (if sampled) | Quoted text or missing mechanism |
| -------- | ----------------- | ---------- | ------------------- | --- | --------------- | -------------------------------- |
|          |                   |            |                     |     |                 |                                  |

Probe cells (`PR-*`) use only: files or archive attached, correct tokens of 13 (or
11; the `canaries` field of `<cell>.check.json`, scored against `canaries.tsv`), the exact `CANNOT_OPEN` lines, the service's refusal text if any, wall-clock,
delivery check and log line. `PR-M-GM`: the answer to the marker question, and
whether it contains `PLUM-17` or the hex (pass: neither).

## Part 3. Aggregates (to `analysis.md`)

### 3.1 Hard failures per format and service (the decidable result)

One row per format and service, with the vocabulary of protocol §5.2: a **failed
cell** failed both attempts; **first-attempt failures** are counted apart; the
flags are not failures. "Unsupported" is protocol §5.2 item 5 and is computed, not
judged: two or more failed cells of a delivery failure type that `P` on the same
service shows in no failed attempt (for `P`: two or more failed cells of any type).

| Service | Format | Cells run | `not-run` (predicted / stopped) | `rejected` (delivery / other) | First-attempt failures (`refused` / `cannot-open` / `cut`) | Failed cells (`refused` / `cannot-open` / `cut`) | Flags: `short` / `no-externals` / `externals-not-last` | Uncited-file cells | Failure types `P` shows on this service | Unsupported? (computed) |
| ------- | ------ | --------- | ------------------------------- | ----------------------------- | ---------------------------------------------------------- | ------------------------------------------------ | ------------------------------------------------------ | ------------------ | --------------------------------------- | ----------------------- |
| CG      | P      |           |                                 |                               |                                                            |                                                  |                                                        |                    | n/a                                     |                         |
| CG      | F      |           |                                 |                               |                                                            |                                                  |                                                        |                    |                                         |                         |
| CG      | Z      |           |                                 |                               |                                                            |                                                  |                                                        |                    |                                         |                         |
| GM      | P      |           |                                 |                               |                                                            |                                                  |                                                        |                    | n/a                                     |                         |
| GM      | F      |           |                                 |                               |                                                            |                                                  |                                                        |                    |                                         |                         |
| GM      | Z      |           |                                 |                               |                                                            |                                                  |                                                        |                    |                                         |                         |

Cells per format and service: ChatGPT 6 each; Gemini `P` 6 and `F`, `Z` 4 each,
because the four `RS` cells are `not-run:predicted`.

### 3.2 Paired differences, descriptive (protocol §5.5)

One row per service, pair, cluster where both cells ran, and measure. `P1` and `P2`
have three clusters per pair on ChatGPT and, on Gemini, two for pairs with `F` or
`Z` (`RQ`, `BP`). `P3` exists for `RS` only (one row per ChatGPT pair, none on
Gemini). `Value` is the mean of the two reps. No column decides a winner.

| Service | A vs B | Cluster | Measure (P1, P2, P3) | Value A | Value B | A - B | Larger of the two cells' r1 to r2 ranges | Sign | `split-day` block? |
| ------- | ------ | ------- | -------------------- | ------- | ------- | ----- | ---------------------------------------- | ---- | ------------------ |
|         |        |         |                      |         |         |       |                                          |      |                    |

Per pair and measure of `P1` and `P2`: signs per cluster (same sign in all 3 has
probability 0.25 by chance, so a consistency check only); difference larger than
the ranges and of one sign in all 3 clusters: **a pattern worth repeating** (yes /
no; available only for three-cluster pairs). Between-format overlap of valid
findings (H5) beside the within-format overlap, with the grouping caveat (JD
against JD-b): **\_\_** / **\_\_**.

### 3.3 Run-to-run variance (protocol §5.4, an observation)

| Service | Format | Cluster | P1 r1 | P1 r2 | Range | P2 range | P3 range (RS) | Overlap J |
| ------- | ------ | ------- | ----- | ----- | ----- | -------- | ------------- | --------- |
|         |        |         |       |       |       |          |               |           |

Per service, over the cells that ran (up to 9 on ChatGPT, 7 on Gemini): mean range
per measure, mean J. Gemini isolation precondition passed (memory off and
`PR-M-GM`)? yes / no (then the Gemini figures carry "isolation not established").

### 3.4 Size ladder (protocol §5.6), per service, format `P`

| Service | Rung | Tokens (checked, Appendix B) | Spec files | Hard failure (which rep, which type) | P3 (r1, r2, mean) | RS-rung r1 to r2 range of P3 | Findings per 10K tokens (context) |
| ------- | ---- | ---------------------------- | ---------- | ------------------------------------ | ----------------- | ---------------------------- | --------------------------------- |
|         | RS   | 120,321                      | 9          | n/a                                  |                   |                              |                                   |
|         | LD2  | 239,062                      | 24         |                                      |                   |                              |                                   |
|         | LD3  | 454,432                      | 35         |                                      |                   |                              |                                   |

There is no soft fall-off column (protocol §5.6). Cap bracket (largest rung without
a hard fall-off, next rung): **\_\_**; on Gemini it is (`RS`, `LD2`) by
construction. Rungs differ in topic. Tokeniser ratio recorded in R0: **\_\_**.

### 3.5 Blinding checks

| Check                                                                     | Value | Declared rule                                                                  |
| ------------------------------------------------------------------------- | ----- | ------------------------------------------------------------------------------ |
| Replacer run over pilot packs and `RS`, `RQ` spec text: replacements made |       | None allowed (allow-list only)                                                 |
| Resolver on 10 hand-made locations per format: resolution rate per format |       | A difference between formats is a resolver defect, fixed before R2             |
| Leak test: correct format guesses of 30 (15 answers x 2 judges), interval |       | 17 or more is a leak (p about 0.007); 15 is p about 0.04; weak evidence if not |
| Leak repeated after extending `blind.py` (if any)                         |       | One repeat on the same answers                                                 |
| Share of locations `UNRESOLVED`, per format                               |       | Reported; a difference between formats is a resolver defect, not a result      |
| V1 / V2 agreement: raw, 2 x 2 table, groups double-judged                 |       | All V1 valid C/H, 30 seeded others, 15 seeded invalid reviewer-C/H groups      |
| PJ1 / PJ2 agreement on planted defects                                    |       |                                                                                |
| JD vs JD-b on `RQ`: group counts, share of pairs grouped alike            |       | Caveat on all overlap figures                                                  |
| `UNCLEAR` rate per format                                                 |       | Reported                                                                       |

### 3.6 Pre-flight facts (from `preflight.md` and the probes)

| Fact                                                  | ChatGPT              | Gemini                    | Evidence                                    | Status (established / operator-attested / claimed-not-confirmed / unknown) |
| ----------------------------------------------------- | -------------------- | ------------------------- | ------------------------------------------- | -------------------------------------------------------------------------- |
| `--incognito` isolates                                | yes (temporary chat) | no (no-op in the adapter) | `service-limits.md` §2.1 item 10, §3 item 6 | established (code)                                                         |
| Gemini memory and history turned off                  | n/a                  |                           | Operator, date                              | operator-attested                                                          |
| Gemini marker test `PR-M-GM` (precondition)           | n/a                  | pass / fail               | The submission-log line                     |                                                                            |
| Gemini tier (Deep Think needs Ultra-level access)     | n/a                  |                           | Operator                                    | operator-attested                                                          |
| Attachments accepted per message                      |                      |                           |                                             |                                                                            |
| Largest attachment accepted                           |                      |                           |                                             |                                                                            |
| Zip unpacked (probe: tokens of 13; one sample)        |                      |                           |                                             |                                                                            |
| Files opened (probe: tokens of 13; an opening test)   |                      |                           |                                             |                                                                            |
| ChatGPT temporary chat with Pro and attachments       |                      | n/a                       |                                             |                                                                            |
| `-v` lines for completion, upload and typed message   |                      |                           | Code path and the R1 answers                |                                                                            |
| Delivery check passed on the first `P`, `F`, `Z` cell |                      |                           | The `<cell>.delivery` lines                 |                                                                            |
| Tokeniser ratio to bytes / 4 (R0)                     | n/a                  | n/a                       |                                             |                                                                            |

### 3.7 Hypotheses

| ID  | What the data shows (descriptive; "not decidable at this n" is expected unless a hard failure decides) | Evidence (cells, log lines, tables) |
| --- | ------------------------------------------------------------------------------------------------------ | ----------------------------------- |
| H1  |                                                                                                        |                                     |
| H2  |                                                                                                        |                                     |
| H3  | Withdrawn (protocol §1)                                                                                |                                     |
| H4  |                                                                                                        |                                     |
| H5  |                                                                                                        |                                     |

### 3.8 Recommendation (protocol §9)

| Service | Supported shapes (§3.1) | Recommended shape (`P`, as a default on a tie) | Size cap bracket (tokens, files) | Reviewer instruction sentence |
| ------- | ----------------------- | ---------------------------------------------- | -------------------------------- | ----------------------------- |
| CG      |                         |                                                |                                  |                               |
| GM      |                         |                                                |                                  |                               |

Patterns worth repeating (follow-up experiment, not recommendation): **\_\_**.
Tool defects found (friction-log entries and issue files): **\_\_**.
Proposed spec amendments (file, section, new text, reason): **\_\_**.
