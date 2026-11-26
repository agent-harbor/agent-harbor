<!-- cspell:ignore runquota kappa uncited unscored -->
<!-- markdownlint-disable MD013 -->

# Scoring sheet (template)

Fill-in template for [`protocol.md`](protocol.md) §5 (revised after
[`protocol-review.md`](protocol-review.md)). **Do not fill in this file.** Copy the
per-cell block (Part 2) into `scoring-results.md` once per cell, and the aggregate
tables (Part 3) into `analysis.md` (M5). Every number cites its source: a blind
answer id, a judge output, or a submission-log line.

Codes: clusters `RQ` runquota-observation-store, `RS` rb-store-and-local-caching,
`BP` bod-partner-finance, `LD2` and `LD3` the ladder rungs; formats `P` packed, `F`
files, `Z` zip; services `CG` ChatGPT Pro Extended, `GM` Gemini Deep Think; reps
`r1`, `r2`. A **block** is one cluster on one service (3 per service).

Judges (named, with model id, effort and date, written before the first
judgement): E extraction, D grouping (D2 for `RQ`), V1 and V2 validity, PJ1 and PJ2
planted defects.

## Part 1. Cell index

One row per planned submission. `Blind id` is filled by `blind.py`; the scorer
never sees the `Cell` column next to a blind id. `Status` is the final log status.
`Order` is the position of the format in its block's logged `block_order`.

Matrix (36 planned, **34 run**): every `<cluster>-<format>-<service>-<rep>` for
cluster in `RQ RS BP`, format in `P F Z`, service in `CG GM`, rep in `r1 r2`, except
`RS-F-GM-r1` and `RS-F-GM-r2` (13 files against Gemini's 10-file cap, vendor
claim): recorded `predicted-unsupported`, run only if the optional probe
`PR-F11-GM` shows the cap does not bind. Ladder (8, in `P`): `LD2-P-<service>-<rep>`
and `LD3-P-<service>-<rep>`. Probes (2, plus 1 optional): `PR-Z-CG`, `PR-F13-CG`,
`PR-F11-GM`. Smoke arm (2, only without native upload, unscored, never pooled):
`RQ-P0-CG`, `RQ-P0-GM`. Planned total: **44**.

| Cell        | Step | Order in block | Log line | Blind id | Status | Scored |
| ----------- | ---- | -------------- | -------- | -------- | ------ | ------ |
| RQ-P-CG-r1  | R1   | fixed first    |          |          |        |        |
| RQ-P-GM-r1  | R1   | fixed first    |          |          |        |        |
| PR-Z-CG     | R2   | n/a            |          |          |        |        |
| PR-F13-CG   | R2   | n/a            |          |          |        |        |
| RQ-F-CG-r1  | R3   |                |          |          |        |        |
| RQ-Z-CG-r1  | R3   |                |          |          |        |        |
| RQ-F-GM-r1  | R3   |                |          |          |        |        |
| RQ-Z-GM-r1  | R3   |                |          |          |        |        |
| RS-P-CG-r1  | R4   |                |          |          |        |        |
| RS-F-CG-r1  | R4   |                |          |          |        |        |
| RS-Z-CG-r1  | R4   |                |          |          |        |        |
| RS-P-GM-r1  | R4   |                |          |          |        |        |
| RS-Z-GM-r1  | R4   |                |          |          |        |        |
| RQ-P-CG-r2  | R5   |                |          |          |        |        |
| RQ-P-GM-r2  | R5   |                |          |          |        |        |
| LD2-P-CG-r1 | R6   | n/a            |          |          |        |        |
| LD2-P-GM-r1 | R6   | n/a            |          |          |        |        |
| BP-P-CG-r1  | R7   |                |          |          |        |        |
| BP-F-CG-r1  | R7   |                |          |          |        |        |
| BP-Z-CG-r1  | R7   |                |          |          |        |        |
| BP-P-GM-r1  | R7   |                |          |          |        |        |
| BP-F-GM-r1  | R7   |                |          |          |        |        |
| BP-Z-GM-r1  | R7   |                |          |          |        |        |
| BP-P-CG-r2  | R8   |                |          |          |        |        |
| BP-F-CG-r2  | R8   |                |          |          |        |        |
| BP-Z-CG-r2  | R8   |                |          |          |        |        |
| BP-P-GM-r2  | R8   |                |          |          |        |        |
| BP-F-GM-r2  | R8   |                |          |          |        |        |
| BP-Z-GM-r2  | R8   |                |          |          |        |        |
| RS-P-CG-r2  | R8   |                |          |          |        |        |
| RS-F-CG-r2  | R8   |                |          |          |        |        |
| RS-Z-CG-r2  | R8   |                |          |          |        |        |
| RS-P-GM-r2  | R8   |                |          |          |        |        |
| RS-Z-GM-r2  | R8   |                |          |          |        |        |
| RQ-F-CG-r2  | R8   |                |          |          |        |        |
| RQ-Z-CG-r2  | R8   |                |          |          |        |        |
| RQ-F-GM-r2  | R8   |                |          |          |        |        |
| RQ-Z-GM-r2  | R8   |                |          |          |        |        |
| LD2-P-CG-r2 | R9   | n/a            |          |          |        |        |
| LD2-P-GM-r2 | R9   | n/a            |          |          |        |        |
| LD3-P-CG-r1 | R9   | n/a            |          |          |        |        |
| LD3-P-GM-r1 | R9   | n/a            |          |          |        |        |
| LD3-P-CG-r2 | R9   | n/a            |          |          |        |        |
| LD3-P-GM-r2 | R9   | n/a            |          |          |        |        |

Count: 2 + 2 + 4 + 5 + 2 + 2 + 6 + 15 + 6 = 44. Retries get their own line in the
submission log and a `.a2` suffix on the answer; the index row names the attempt
that is scored.

## Part 2. Per-cell block (copy once per scored cell)

```text
### <cell id>   blind id: <id>   judges: E <name> / D <name> / V1 <name> / V2 <name> / PJ1, PJ2 <names> (RS and ladder)
```

Hard checks (script, from the raw answer, before blinding):

| Field                                                                                              | Value    | Source |
| -------------------------------------------------------------------------------------------------- | -------- | ------ |
| Cluster commit(s), input sha256, planted copy used (RS and ladder)                                 |          |        |
| Attempt scored (1 or 2), retries used                                                              |          |        |
| Unreadable (under 400 characters, no externals section, CANNOT_OPEN)                               | yes / no |        |
| Truncated (externals not last, wall-clock within 60 s of timeout, placeholder, no completion line) | yes / no |        |
| Context bleed (location outside manifest)                                                          | yes / no |        |
| Modality observed                                                                                  |          |        |
| Block order of this block, position of this cell                                                   |          |        |
| Date and time of day (UTC)                                                                         |          |        |
| Wall-clock (seconds), descriptive                                                                  |          |        |
| Answer bytes                                                                                       |          |        |
| Uncited specification files (primer excluded), and which                                           |          |        |
| Externals listed, false externals, false-external share                                            |          |        |

Judged measures (blind):

| Field                                                                    | Value | Source |
| ------------------------------------------------------------------------ | ----- | ------ |
| Findings extracted (E), distinct findings (D)                            |       |        |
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
11), the exact `CANNOT_OPEN` lines, the service's refusal text if any, wall-clock,
log line.

## Part 3. Aggregates (to `analysis.md`)

### 3.1 Hard failures per format and service (the decidable result)

Cells per format and service: 6 (3 clusters x 2 reps); `GM` `F` has 4 because the
two `RS-F-GM` cells are `predicted-unsupported`, which is not counted as a failure.

| Service | Format | Unreadable | Truncated | Refused / failed | Uncited-file cells | Cells run | Supported (fewer than 2 hard failures)? |
| ------- | ------ | ---------- | --------- | ---------------- | ------------------ | --------- | --------------------------------------- |
| CG      | P      |            |           |                  |                    |           |                                         |
| CG      | F      |            |           |                  |                    |           |                                         |
| CG      | Z      |            |           |                  |                    |           |                                         |
| GM      | P      |            |           |                  |                    |           |                                         |
| GM      | F      |            |           |                  |                    |           |                                         |
| GM      | Z      |            |           |                  |                    |           |                                         |

### 3.2 Paired differences, descriptive (protocol §5.5)

One row per service, pair, cluster and primary measure. The unit is the cluster:
3 rows per pair and measure per service. `Value` is the mean of the two reps. No
column decides a winner.

| Service | A vs B | Cluster | Measure (P1, P2, P3) | Value A | Value B | A - B | Larger of the two cells' r1 to r2 ranges | Sign |
| ------- | ------ | ------- | -------------------- | ------- | ------- | ----- | ---------------------------------------- | ---- |
|         |        |         |                      |         |         |       |                                          |      |

Per pair and measure: signs in the 3 clusters (same sign in all 3 has probability
0.25 by chance, so a consistency check only); difference larger than the ranges in
all 3: **a pattern worth repeating** (yes / no). Between-format overlap of valid
findings (H5) beside the within-format overlap, with D's agreement caveat:
**\_\_** / **\_\_**.

### 3.3 Run-to-run variance (protocol §5.4, an observation)

| Service | Format | Cluster | P1 r1 | P1 r2 | Range | P2 range | P3 range | Overlap J |
| ------- | ------ | ------- | ----- | ----- | ----- | -------- | -------- | --------- |
|         |        |         |       |       |       |          |          |           |

Per service, over the cells that ran: mean range per measure, mean J. Gemini
memory off? yes / no (then these are a **lower bound**).

### 3.4 Size ladder (protocol §5.6), per service, format `P`

| Service | Rung | Tokens (checked, Appendix B) | Spec files | Hard failure (which rep) | P3 in RS files (r1, r2, mean) | RS files with a valid finding (r1, r2) | RS-rung r1 to r2 range (P3, files) | Soft fall-off (both measures lower than RS by more than the range, both reps)? |
| ------- | ---- | ---------------------------- | ---------- | ------------------------ | ----------------------------- | -------------------------------------- | ---------------------------------- | ------------------------------------------------------------------------------ |
|         | RS   | 62,808                       | 7          | n/a                      |                               |                                        |                                    | n/a                                                                            |
|         | LD2  | 141,667                      | 18         |                          |                               |                                        |                                    |                                                                                |
|         | LD3  | 398,288                      | 99         |                          |                               |                                        |                                    |                                                                                |

Cap bracket (largest rung without fall-off, next rung): **\_\_**. Rungs differ in
topic; findings per 10K tokens (context only): **\_\_**.

### 3.5 Blinding checks

| Check                                                           | Value | Declared rule                                                             |
| --------------------------------------------------------------- | ----- | ------------------------------------------------------------------------- |
| Leak test: correct format guesses of 30 (15 answers x 2 judges) |       | 17 or more is a leak (p about 0.007); 15 is p about 0.04                  |
| Leak repeated after extending `blind.py` (if any)               |       | One repeat on the same answers                                            |
| Share of locations `UNRESOLVED`, per format                     |       | Reported; a difference between formats is a resolver defect, not a result |
| V1 / V2 agreement: raw, kappa, groups double-judged             |       | All V1 valid C/H plus 30 seeded others                                    |
| PJ1 / PJ2 agreement on planted defects                          |       |                                                                           |
| D vs D2 on `RQ`: group counts, share of pairs grouped alike     |       | Caveat on all overlap figures                                             |
| `UNCLEAR` rate per format                                       |       | Reported                                                                  |

### 3.6 Pre-flight facts (from `preflight.md` and the probes)

| Fact                                            | ChatGPT              | Gemini                    | Evidence                                    | Status (established / operator-attested / claimed-not-confirmed / unknown) |
| ----------------------------------------------- | -------------------- | ------------------------- | ------------------------------------------- | -------------------------------------------------------------------------- |
| `--incognito` isolates                          | yes (temporary chat) | no (no-op in the adapter) | `service-limits.md` §2.1 item 10, §3 item 6 | established (code)                                                         |
| Gemini memory and history turned off            | n/a                  |                           | Operator, date                              | operator-attested                                                          |
| Attachments accepted per message                |                      |                           |                                             |                                                                            |
| Largest attachment accepted                     |                      |                           |                                             |                                                                            |
| Zip unpacked (probe: tokens of 13)              |                      |                           |                                             |                                                                            |
| Files read back (probe: tokens of 13)           |                      |                           |                                             |                                                                            |
| ChatGPT temporary chat with Pro and attachments |                      | n/a                       |                                             |                                                                            |
| How `ah ask` delivered `F` and `Z`              |                      |                           |                                             |                                                                            |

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
