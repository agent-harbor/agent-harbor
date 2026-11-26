<!-- cspell:ignore runquota -->

# Scoring sheet (template)

Fill-in template for [`protocol.md`](protocol.md) §5. **Do not fill in this
file.** Copy the per-cell block (Part 2) into `scoring-results.md` once per cell,
and the aggregate tables (Part 3) into `analysis.md` (M5). Every number cites its
source: a blind answer id, a judge output, or a submission-log line.

Codes: clusters `RQ` runquota-observation-store, `RS` rb-store-and-local-caching,
`BP` bod-partner-finance, `LD2` and `LD3` the ladder rungs; formats `P` packed,
`F` files, `Z` zip; services `CG` ChatGPT Pro Extended, `GM` Gemini Deep Think;
reps `r1`, `r2`.

## Part 1. Cell index

One row per planned submission. `Blind id` is filled by the manager after the
answer is blinded; the scorer never sees the `Cell` column next to a blind id.
`Status` is the final log status (`ok`, `rejected:...`, `blocked:...`,
`failed:...`).

Matrix (36): every `<cluster>-<format>-<service>-<rep>` for cluster in `RQ RS BP`,
format in `P F Z`, service in `CG GM`, rep in `r1 r2`. Ladder (8, in `P` until a
winner is known): `LD2-P-<service>-<rep>` and `LD3-P-<service>-<rep>`. Probes (4):
`PR-F-<service>`, `PR-Z-<service>`.

| Cell        | Step | Log line | Blind id | Status | Scored |
| ----------- | ---- | -------- | -------- | ------ | ------ |
| PR-F-CG     | R1   |          |          |        |        |
| PR-Z-CG     | R1   |          |          |        |        |
| PR-F-GM     | R1   |          |          |        |        |
| PR-Z-GM     | R1   |          |          |        |        |
| RQ-P-CG-r1  | R2   |          |          |        |        |
| RQ-F-CG-r1  | R2   |          |          |        |        |
| RQ-Z-CG-r1  | R2   |          |          |        |        |
| RQ-P-GM-r1  | R2   |          |          |        |        |
| RQ-F-GM-r1  | R2   |          |          |        |        |
| RQ-Z-GM-r1  | R2   |          |          |        |        |
| RQ-P-CG-r2  | R3   |          |          |        |        |
| RQ-F-CG-r2  | R3   |          |          |        |        |
| RQ-Z-CG-r2  | R3   |          |          |        |        |
| RQ-P-GM-r2  | R3   |          |          |        |        |
| RQ-F-GM-r2  | R3   |          |          |        |        |
| RQ-Z-GM-r2  | R3   |          |          |        |        |
| LD2-P-CG-r1 | R5   |          |          |        |        |
| LD2-P-GM-r1 | R5   |          |          |        |        |
| LD3-P-CG-r1 | R5   |          |          |        |        |
| LD3-P-GM-r1 | R5   |          |          |        |        |
| RS-P-CG-r1  | R6   |          |          |        |        |
| RS-F-CG-r1  | R6   |          |          |        |        |
| RS-Z-CG-r1  | R6   |          |          |        |        |
| RS-P-GM-r1  | R6   |          |          |        |        |
| RS-F-GM-r1  | R6   |          |          |        |        |
| RS-Z-GM-r1  | R6   |          |          |        |        |
| RS-P-CG-r2  | R6   |          |          |        |        |
| RS-F-CG-r2  | R6   |          |          |        |        |
| RS-Z-CG-r2  | R6   |          |          |        |        |
| RS-P-GM-r2  | R6   |          |          |        |        |
| RS-F-GM-r2  | R6   |          |          |        |        |
| RS-Z-GM-r2  | R6   |          |          |        |        |
| BP-P-CG-r1  | R7   |          |          |        |        |
| BP-F-CG-r1  | R7   |          |          |        |        |
| BP-Z-CG-r1  | R7   |          |          |        |        |
| BP-P-GM-r1  | R7   |          |          |        |        |
| BP-F-GM-r1  | R7   |          |          |        |        |
| BP-Z-GM-r1  | R7   |          |          |        |        |
| BP-P-CG-r2  | R7   |          |          |        |        |
| BP-F-CG-r2  | R7   |          |          |        |        |
| BP-Z-CG-r2  | R7   |          |          |        |        |
| BP-P-GM-r2  | R7   |          |          |        |        |
| BP-F-GM-r2  | R7   |          |          |        |        |
| BP-Z-GM-r2  | R7   |          |          |        |        |
| LD2-P-CG-r2 | R8   |          |          |        |        |
| LD2-P-GM-r2 | R8   |          |          |        |        |
| LD3-P-CG-r2 | R8   |          |          |        |        |
| LD3-P-GM-r2 | R8   |          |          |        |        |

Retries get their own line in the submission log and a `.a2` suffix on the answer;
the index row names the attempt that is scored. Interim `P0` cells use the same
ids with `-P0-` in place of `-P-` and are scored but never pooled.

## Part 2. Per-cell block (copy once per scored cell)

```text
### <cell id>   blind id: <id>   scored by: E <agent> / D <agent> / V <agent>
```

| Field                                                 | Value    | Source |
| ----------------------------------------------------- | -------- | ------ |
| Cluster commit(s), input sha256                       |          |        |
| Attempt scored (1 or 2), retries used                 |          |        |
| Readable (at least 400 characters, externals section) | yes / no |        |
| Truncated (ends mid-sentence or mid-list)             | yes / no |        |
| Context bleed (location outside manifest)             | yes / no |        |
| Modality observed                                     |          |        |
| Wall-clock (seconds)                                  |          |        |
| Answer bytes                                          |          |        |
| Findings extracted (E)                                |          |        |
| Distinct findings (D, groups it is in)                |          |        |
| Valid (V)                                             |          |        |
| Valid, `CRITICAL/HIGH` by the reviewer's severity     |          |        |
| Invalid                                               |          |        |
| Unclear (counted as not valid)                        |          |        |
| Upheld rate (valid / distinct)                        |          |        |
| Sections cited (distinct file + heading)              |          |        |
| Bad locations (unresolved by the script)              |          |        |
| Read coverage (files named / cluster files)           |          |        |
| Externals listed                                      |          |        |
| False externals (supplied, yet listed)                |          |        |
| False-external share                                  |          |        |
| Valid group ids (for overlap and retention)           |          |        |
| Format-guess by judge (leak test, optional)           |          |        |
| Notes (judge's own caveats, redactions applied)       |          |        |

Per-finding table, for traceability of V (one row per group the answer is in):

| Group id | Severity (reviewer) | Location | V verdict | Quoted text or missing mechanism |
| -------- | ------------------- | -------- | --------- | -------------------------------- |
|          |                     |          |           |                                  |

Probe cells (`PR-*`) use only: files or archive attached, correct tokens out of
20, the exact `CANNOT_OPEN` lines, the service's refusal text if any, wall-clock,
log line.

## Part 3. Aggregates (to `analysis.md`)

### 3.1 Format x service, over the 6 blocks of cluster x service

Cells give the mean of the two reps, averaged over the three clusters.

| Service | Format | Valid | Valid C/H | Upheld | Coverage | False-external share | Unreadable / truncated / failed | Wall-clock |
| ------- | ------ | ----- | --------- | ------ | -------- | -------------------- | ------------------------------- | ---------- |
| CG      | P      |       |           |        |          |                      |                                 |            |
| CG      | F      |       |           |        |          |                      |                                 |            |
| CG      | Z      |       |           |        |          |                      |                                 |            |
| GM      | P      |       |           |        |          |                      |                                 |            |
| GM      | F      |       |           |        |          |                      |                                 |            |
| GM      | Z      |       |           |        |          |                      |                                 |            |

### 3.2 Run-to-run variance (protocol §5.4)

| Service | Format | Cluster | Valid r1 | Valid r2 | Range | Overlap J |
| ------- | ------ | ------- | -------- | -------- | ----- | --------- |
|         |        |         |          |          |       |           |

Noise floor per service (mean range over its 9 cells), self-overlap per service
(mean J): **\_\_** / **\_\_**. Comparisons below use the noise floor of the service
concerned.

### 3.3 Is format A better than B? (protocol §5.5, one row per pair per service)

| Service | A vs B | Mean difference | At least max(2, 25% of B) | Above noise floor | Same sign in blocks (of 6) | Unreadable / truncated cells (A, B) | Verdict (A beats B / indistinguishable / unsupported) |
| ------- | ------ | --------------- | ------------------------- | ----------------- | -------------------------- | ----------------------------------- | ----------------------------------------------------- |
|         |        |                 |                           |                   |                            |                                     |                                                       |

Between-format overlap of valid findings (H5), per service and pair: **\_\_**.

### 3.4 Size ladder (protocol §5.6), per service and format used

| Service | Format | Rung | Measured tokens | Files | Valid | Coverage | False externals | Retention of smaller rung's valid groups | Smaller rung's self-overlap J | Unreadable / truncated | Falls off? (which test) |
| ------- | ------ | ---- | --------------- | ----- | ----- | -------- | --------------- | ---------------------------------------- | ----------------------------- | ---------------------- | ----------------------- |
|         |        | RS   |                 |       |       |          |                 | n/a                                      | n/a                           |                        |                         |
|         |        | LD2  |                 |       |       |          |                 |                                          |                               |                        |                         |
|         |        | LD3  |                 |       |       |          |                 |                                          |                               |                        |                         |

### 3.5 Pre-flight facts (from `preflight.md` and the probes)

| Fact                                  | ChatGPT | Gemini | Evidence | Status (established / claimed-not-confirmed / unknown) |
| ------------------------------------- | ------- | ------ | -------- | ------------------------------------------------------ |
| Attachments accepted per message      |         |        |          |                                                        |
| Largest attachment accepted           |         |        |          |                                                        |
| Zip unpacked (probe: tokens of 20)    |         |        |          |                                                        |
| Files read back (probe: tokens of 20) |         |        |          |                                                        |
| How `ah ask` delivered `F` and `Z`    |         |        |          |                                                        |

### 3.6 Hypotheses

| ID  | Verdict (supported / falsified / not decidable at this n) | Evidence (cells, log lines, tables) |
| --- | --------------------------------------------------------- | ----------------------------------- |
| H1  |                                                           |                                     |
| H2  |                                                           |                                     |
| H3  |                                                           |                                     |
| H4  |                                                           |                                     |
| H5  |                                                           |                                     |

### 3.7 Recommendation (protocol §9)

| Service | Supported shapes | Winning shape (or "tie: P") | Size cap bracket (tokens, files) | Reviewer instruction sentence |
| ------- | ---------------- | --------------------------- | -------------------------------- | ----------------------------- |
| CG      |                  |                             |                                  |                               |
| GM      |                  |                             |                                  |                               |

Tool defects found (friction-log entries and issue files): **\_\_**.
Proposed spec amendments (file, section, new text, reason): **\_\_**.
