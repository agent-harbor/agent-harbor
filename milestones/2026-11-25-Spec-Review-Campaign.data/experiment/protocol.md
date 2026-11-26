<!-- cspell:ignore runquota multirepo regenerable -->

# Experiment protocol: how a spec cluster reaches an online reviewer

Status: Draft (M3), not yet reviewed, not approved by anyone. Plan:
[`../../2026-11-25-Spec-Review-Campaign.milestones.org`](../../2026-11-25-Spec-Review-Campaign.milestones.org)
(objective 2, milestones M3 to M5). Decisions: [`../decisions.md`](../decisions.md).
Scoring template: [`scoring-sheet.md`](scoring-sheet.md).

A session that has read only the campaign's `README.md` can run this protocol
without asking anyone. Where it needs a human, it says who and what.

## 0. Hard rules (copy these into every brief)

1. **Only `ah ask --deep-think` (alias `--pro`) is ever run**: ChatGPT Pro
   Extended and Gemini Deep Think. Not for a pre-flight probe, not for a retry,
   not for a "quick check". No plain `ah ask`, no `--instant`, `--think`,
   `--xthink` or `--deep-research` (decision S7).
2. **Every review is a fresh, incognito chat**: pass `--incognito` explicitly.
   Never `--continue-session` or `--session`. Do not rely on `IN_AGENT_SHELL`
   to imply it.
3. **No credentials.** The campaign never reads, copies or imports a
   credential. Never pass `--allow-login` (on macOS it triggers best-effort
   session import). A login that has to be redone is the operator's; ask through
   `fleet-campaign ask-creds`.
4. **Host = where the authenticated profiles are** (decision S9; `ah ask` is
   light on CPU and memory). One submission at a time per profile. The operator
   names the host and profile (decision D4 default: the operator's workstation).
5. **Format is the only variable** within a comparison: same cluster commits,
   same file contents, same prompt apart from the one delivery sentence (§4),
   same service, same driver, same flags.
6. **Nothing is worked around.** A defect in `ah ask`, `ah bundle` or an adapter
   is a friction-log entry, an issue and a fix in agent-harbor (§8). It is not
   compensated for by a campaign-only script or a manual browser session.
7. Every submission is logged (§6) before the next one starts, and every raw
   answer is committed (path-limited) before the next unit starts.

## 1. Hypotheses and what falsifies each

All three formats carry byte-identical file contents and the same `MANIFEST.md`
(§3.3). The null in each case is "no difference beyond run-to-run noise".

| ID  | Hypothesis                                                                                                                                      | Supported by                                                                                                         | Falsified by                                                                                                                                                    |
| --- | ----------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| H1  | Separate attachments are read less completely than one packed file (a service may retrieve from attachments instead of holding them in context) | Lower read coverage and more false externals (§5.2) for `F` than `P`, beyond noise (§5.5), on at least one service   | `F` coverage and false-external share within the noise floor of `P` on both services                                                                            |
| H2  | A service that cannot, or cannot reliably, unpack a zip reads a zip worse or not at all                                                         | The canary probe (§3.3) misses a file, or `Z` cells are unreadable or have lower coverage than `P`                   | The probe returns every token on both services, and `Z` coverage and valid findings are within noise of `P`                                                     |
| H3  | Run-to-run variance is smaller than the format effect, so two repetitions can rank formats                                                      | Between-format differences exceed the pooled within-cell range (§5.4)                                                | Within-cell range is as large as any between-format difference. The result is then "indistinguishable at this n" and the answer is more repetitions, not a pick |
| H4  | Quality falls off as a cluster grows, at a size between the pilots (31K to 138K tokens) and 400K, on at least one service                       | At a larger rung: coverage down, retention of the smaller rung's valid findings down, or an unreadable answer (§5.6) | The 400K rung passes the fall-off test on both services                                                                                                         |
| H5  | The formats find the same things: valid findings of one format are, up to noise, the same set as another's                                      | Overlap of valid findings between formats is at least the overlap between two repetitions of one format              | Between-format overlap is clearly below within-format overlap: the formats find different things, and the integration pass should use more than one             |

Also recorded as results, not hypotheses: each service's attachment count and
size limits, its zip behaviour (§3), and how `ah ask` delivers each shape.

## 2. The matrix

### 2.1 Axes

- **Formats**: `P` one packed file, `F` separate attached files, `Z` a zip the
  reviewer unpacks.
- **Services**: `CG` ChatGPT (`--service chatgpt`, Pro Extended), `GM` Gemini
  (`--service gemini`, Deep Think).
- **Pilot clusters** ([`../master-table.md`](../master-table.md), tier A, sizes
  are its bytes/4 estimates): `RQ` `runquota-observation-store` (31K tokens,
  6 files, two repositories), `RS` `rb-store-and-local-caching` (43K, 11 files),
  `BP` `bod-partner-finance` (138K, 9 files, the top of the reviewable range).
- **Repetitions**: `r1`, `r2`, each a separate fresh incognito submission.

Cell id: `<cluster>-<format>-<service>-<rep>`, for example `RQ-Z-GM-r2`.
Matrix: 3 x 3 x 2 x 2 = **36 submissions**.

### 2.2 Size ladder

One cluster family, the reprobuild specs: one repository, so file style, primer
and persona stay constant while only size varies. Rungs are unions of existing
clusters of `master-table.json`, added in order of the `seams` field, with the
primer included once and files de-duplicated. No text is written for the ladder.

| Rung  | Built as                                                                                                                                                           | Target tokens |
| ----- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------- |
| `RS`  | `rb-store-and-local-caching` (the pilot; its matrix cells are the rung)                                                                                            | about 50K     |
| `LD2` | `RS` + `rb-distributed-cache-and-peer-cache` + `rb-sandbox-and-io-monitor` (both are named seams of `RS`)                                                          | about 150K    |
| `LD3` | `LD2` + `rb-platform-monitoring-backends` (seam of the sandbox cluster) + `rb-locking-and-lock-files` + `rb-workspace-and-multirepo` (seam of the locking cluster) | about 400K    |

Measure each union with the packer's token counter, not the table's estimate. If
a rung lands outside 15 percent of its target, swap the last-added cluster for
another of the same repository of nearer size, and record the swap and the
measured size in `experiment/inputs-manifest.md`. `LD3` exceeds the roughly 190K
single-submission budget of `platform/specs/Review-Methodology.md` on purpose:
it is the oversize probe. Ladder cells: `LD2` and `LD3` x 2 services x 2 reps =
**8 submissions**, in the format the matrix finds best for that service. Until
the matrix has a winner, run them as `P` (the shape every service accepts, §3.1)
and repeat in the winner only if it differs (up to 8 more).

### 2.3 Budget

| Item                                                             | Submissions                             |
| ---------------------------------------------------------------- | --------------------------------------- |
| Live probes (§3.3): files and zip, per service                   | 4                                       |
| Matrix                                                           | 36                                      |
| Ladder in `P`                                                    | 8                                       |
| **Planned total**                                                | **48**                                  |
| Contingency: ladder repeated in a different winner; retries (§8) | up to 8, plus one retry per failed cell |

Decision D9 (daily budget) is unanswered. The matrix is not time-critical, so a
small budget only means more days: the order in §2.4 is fixed, and a day ends
when a service reports a usage limit or the daily allowance is spent. The two
reps of one cell should fall within 48 hours of each other (models change; the
log records every date).

**Minimum viable subset: 14 submissions**, if the allowance is under about 8 a
day or the operator wants an early answer:

1. `RQ`, all three formats x both services, `r1` (6): which formats work at all.
2. `RQ-P-CG-r2` and `RQ-P-GM-r2` (2): a first noise estimate on the shape known
   to work.
3. `RS-P-CG-r1` and `RS-P-GM-r1` (2): a second cluster, the ladder's base.
4. `LD2-P` and `LD3-P`, both services, `r1` (4): the first size signal.

It cannot say which format wins on quality (that needs the full 36), only which
are viable and roughly where size hurts. The omitted cells run later, in §2.4
order.

### 2.4 Order of runs (learn the most earliest)

| Step | What                                                                                                                                              | Why now                                                                                                                | Submissions |
| ---- | ------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- | ----------: |
| R0   | Offline pre-flight (§3.1, §3.2), no submission                                                                                                    | Cheapest facts first; decides whether `F` and `Z` can run at all                                                       |           0 |
| R1   | Live probes (§3.3), service by service                                                                                                            | Attachment count, size and zip facts before real cells are spent                                                       |           4 |
| R2   | `RQ`, all formats, both services, `r1`                                                                                                            | Smallest cluster: finds hard failures (refused zip, unreadable answer, wrong instruction placement) at the lowest cost |           6 |
| R3   | `RQ`, all formats, both services, `r2`                                                                                                            | Early noise estimate; shows whether more repetitions are needed before ranking anything                                |           6 |
| R4   | Drop rule: a format that failed hard (§8) on a service in both `RQ` reps is not run on that service for `RS` and `BP`; it is recorded unsupported | Saves budget; the failure is itself the result                                                                         |           0 |
| R5   | `LD2-P` and `LD3-P`, both services, `r1`                                                                                                          | The size signal does not depend on the format winner; the 400K rung may find a service limit that changes the rest     |           4 |
| R6   | `RS`, remaining formats, both services, `r1` then `r2`                                                                                            | Second cluster, the ladder's base rung                                                                                 |          12 |
| R7   | `BP`, remaining formats, both services, `r1` then `r2`                                                                                            | The top of the reviewable range: where oversize and attachment count (9 files) bite                                    |          12 |
| R8   | `LD2-P` and `LD3-P` `r2`; then the ladder in each service's winning format if it is not `P`                                                       | Completes the ladder                                                                                                   |     4 to 12 |

Alternate services within a step, so that a usage limit on one does not stall
the other. After R3 and after R7 write a two-line interim note in the friction
log (what was learned, what changed).

## 3. Pre-flight facts

Each fact is recorded in `experiment/preflight.md` (created in R0) with the
claim, the evidence (code path and line, document URL with the date read, or a
submission-log line) and a status: `established`, `claimed-not-confirmed` or
`unknown`. Vendor documentation is read with a web fetch and counts as
`claimed-not-confirmed` until a probe confirms it: limits depend on the plan
tier, and the campaign's accounts are Pro tier.

### 3.1 Offline: how `ah ask` behaves

Read from the source in this worktree on 2026-11-26; not run. R0 re-checks each
line against the `ah` that will be used (`ah --version`, and its commit):

- `crates/ah-cli/src/ask.rs`: `--attach-file` is an alias of `-f/--file`. It reads
  each file with `read_to_string` and joins the contents, `--prompt-file` and the
  positional question with `\n\n---\n\n` into **one prompt string**. So today it
  uploads nothing natively, accepts text only (a zip fails to read as UTF-8), and
  several files become one text: format `P`, never `F`.
- `electron-app/src/main/browser-automation/adapters/chatgpt/index.ts` and
  `.../gemini/index.ts`: a prompt over 12000 characters is not typed. ChatGPT
  pastes it (ChatGPT turns the paste into a text attachment). Gemini writes it to
  a temporary `review.md` and uploads that. Each adapter then types a short
  message chosen by a heuristic: ChatGPT takes the part after the last
  `\n\n---\n\n` if it is at most 2000 characters, else the first paragraph if at
  most 500; Gemini takes the first paragraph if at most 1000. Otherwise a generic
  "please review the attached ..." sentence is typed and the whole prompt,
  instruction included, is inside the attachment.
- `ai-workflow.md` documents `--timeout` with a default of 120 s.

Consequences to settle in R0:

- **C1. `F` and `Z` are not available through today's `ah ask`.** They need
  native multi-file and archive upload: a spec amendment to
  `specs/CLI/ai-workflow.md` first, then code. Record a friction-log entry and an
  issue in agent-harbor; the fix runs in parallel (decision S8) and the `F` and
  `Z` cells wait for it. Everything not depending on it runs first.
- **C2. The split heuristic is a hidden variable.** On the concatenating path,
  which part of the prompt is the message and which is the attachment depends on
  paragraph lengths and on `---` rules inside the packed text, and differs per
  service. So the matrix delivers **every** format, `P` included, through the
  native attachment path, with the full instruction as the typed message. The
  concatenating path is allowed only as an interim arm `P0` (logged as
  `inline-concat`, never pooled with `P`, `F` or `Z`), to unblock the first runs
  while the fix lands.
- **C3. The default timeout is too short.** Deep-think answers take minutes.
  Every cell passes `--timeout 3600`.
- **C4. `ah bundle` emits `markdown` or `xml` text only.** The directory and zip
  shapes are M2 deliverables; generate them from the same file list (§3.3).

### 3.2 Facts to establish, and how

| Fact                                                        | Offline route (no submission)                                               | Live route, only if the offline route cannot answer       |
| ----------------------------------------------------------- | --------------------------------------------------------------------------- | --------------------------------------------------------- |
| How `ah ask --attach-file` treats each shape                | Source and tests, §3.1; `ah ask --help` for the documented meaning          | None: it is deterministic                                 |
| Maximum attachments per message, per service (Pro tier)     | Vendor help pages and the adapters' composer code; record URL and date      | Probe `files` (§3.3)                                      |
| Maximum size of one attachment, per service                 | Same                                                                        | The `LD3` rung is the size probe; its failure is the fact |
| Whether the service unpacks a zip                           | Same; vendor pages usually say which file types a code-execution tool opens | Probe `zip` (§3.3)                                        |
| Whether the answer is read from full text or from retrieval | Not knowable offline                                                        | Read coverage in the scoring (§5.2), not a separate probe |
| Whether `--incognito` leaves no memory and no history       | Read the adapters; look at the profile's history after the first cell       | The context-bleed check on every answer (§8)              |
| Which model and level the service actually used             | The `-v` stderr and the adapters' logs                                      | Recorded per submission as `modality_observed` (§6)       |

### 3.3 Inputs and the two live probes

**Inputs** (`experiment/inputs/<cluster>/`) are generated by `ah bundle` from one
file list per cluster. They are not committed (they hold private specs and are
regenerable). The committed `experiment/inputs-manifest.md` lists, per cluster,
the repository and commit of every file, its blob id, the packer's token count
and the sha256 of each shape.

- `packed.md`: the `ah bundle` markdown: `MANIFEST.md` content first, then each
  file under a `## <path>` heading.
- `files/`: one file per document, plus `MANIFEST.md`.
- `archive.zip`: the same `files/` tree, `MANIFEST.md` at the root.
- `MANIFEST.md`: every file, the cluster's name and seams, and the commit each
  file was packed from. The same text in all three shapes.

Check before use: the three shapes hold identical file bytes (a script compares
hashes), and the token count of `packed.md` is within 5 percent of the sum over
`files/`. If `ah bundle` does not record the commit per file (friction log
2026-11-25), write it into `MANIFEST.md` from `git` at generation time and record
that the packer lacks it.

**Probe design** (R1; one per service and shape; **4 submissions**, all
`--deep-think --incognito`). Material: 20 small files `f01.md` to `f20.md`, each
holding the line `CANARY-<8 random hex characters>` and about 2000 characters of
filler copied from a public specification, plus `MANIFEST.md`. Twenty is nearly
twice the 11 files of the largest pilot, so it shows headroom. The `files` probe
attaches the 20 files and the manifest; the `zip` probe attaches one archive of
the same. Canaries are generated fresh for each probe and kept in its directory.
Exact prompt:

> This is a read-back probe, not a review. The material is the attached files
> (or: the attached archive; unpack it first). Read every file listed in
> MANIFEST.md. Reply with exactly one line per file in the form
> `<file name>: <token>`, where `<token>` is the text after `CANARY-` on the
> first line of that file. If you cannot open a file, or the archive, write
> `CANNOT_OPEN: <name>` for it. Write nothing else.

Pass: all 20 tokens correct. Record the count correct, the service's own refusal
text if the UI rejected the upload (that is the observed limit), and the
wall-clock. If the `files` probe fails at 20 on a count limit, the observed
message is the fact; do not bisect (a bisect is more deep-think submissions) and
say so in `preflight.md`. These probes need the native upload of C1. Until it
lands they wait, and R2 runs `RQ-P` only, as the interim arm `P0`.

## 4. The fixed review prompt

The template is the one in `platform/specs/Review-Methodology.md` §2, verbatim.
Its Role line says "a multi-tenant cloud platform" for every cluster; that is kept
as is, so that it is constant across cells and nothing is changed that the
template's authors did not choose. The prompt is un-primed: it says nothing about
expected findings, earlier rounds, the other formats or the experiment. The only
addition is one **Material** paragraph after the Role paragraph: one sentence per
format, equal in structure, so that the format is the only difference.
`experiment/prompts/<format>.md` is generated from the text below, and the sha256
of each is logged (§6).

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

| Format | Sentence                                                                                                                                                                                      |
| ------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `P`    | The material is the one attached file. It contains MANIFEST.md first, then every file listed in it, each under a `## <path>` heading; read every file listed in MANIFEST.md before answering. |
| `F`    | The material is the attached files, one per document, including MANIFEST.md; read every file listed in MANIFEST.md before answering.                                                          |
| `Z`    | The material is the attached archive; unpack it and read every file listed in MANIFEST.md before answering.                                                                                   |

If the template in the repository at the recorded commit differs from the text
above, the repository wins; the difference is a friction-log entry and this file
is corrected before the next cell.

## 5. Scoring

Per-answer fields and the tables are in [`scoring-sheet.md`](scoring-sheet.md).

### 5.1 Blinding

- Raw answers live in `answers/raw/<cell>.md`, named with format and service.
- The manager makes `answers/blind/<id>.md` for scoring: `<id>` is a random
  six-character string, the answer's header is stripped, and these words in the
  body are replaced by `[X]` (the redactions are listed, not hidden): `zip`,
  `archive`, `unpack`, `unzip`, `attached file`, `attached files`, `packed`,
  `attachment`, `MANIFEST`. The mapping `id -> cell` is `answers/key.tsv`; judges
  are never given it.
- A judge brief names the exact files it may read: the cluster's spec files at
  the recorded commits and the blind answers of that cluster. It does not allow
  `answers/raw/`, `submission-log.tsv`, `key.tsv` or this protocol's §2.
- Leak test: afterwards each judge guesses the format of five answers. A guess
  rate clearly above one third is reported, and H1 and H2 are labelled "format
  visible to the judge".
- Judges are never told the expected share of valid findings, the winning
  format, or how many reviewers found what (the rule of `specs/Spec-Writing.md`,
  "Un-primed triage"). At most two judge sub-agents run at once.

### 5.2 Per answer

1. **Readable**: at least 400 characters and an "External dependencies I could
   not verify" section. Otherwise `unreadable`: kept, scored 0 for findings,
   counted as a failure of its cell, and never read as "found nothing".
2. **Truncated**: the last finding or the externals section ends mid-sentence or
   mid-list. Counted separately.
3. **Extraction.** Judge **E** lists each finding (severity, location, problem,
   scenario, fix) and the externals list. Findings are copied, not re-written.
4. **Distinct findings.** Judge **D** pools the extracted findings of every
   answer of one cluster and groups the same problem into one entry, so counts
   are comparable. An answer's `distinct` is the number of groups it is in.
5. **Valid findings.** For each group an independent judge **V** is given the
   group's text (not which answers produced it, not how many) and the cluster's
   spec files, and answers `VALID` (the problem exists in the text: quote the
   lines or name the missing mechanism), `INVALID` (the spec already says it, the
   reviewer misreads the text, or the location does not exist) or `UNCLEAR`.
   `UNCLEAR` counts as not valid and is reported. Valid findings are split into
   `CRITICAL/HIGH` and the rest by the reviewer's own severity.
6. **Upheld rate**: valid / distinct for the answer.
7. **Sections cited**: distinct (file, heading) pairs in `location` fields. A
   script resolves each against the headings of the cluster files; unresolved
   ones are `bad_location`.
8. **Read coverage**: the share of the cluster's files (primer excluded) named by
   at least one `location` field.
9. **False externals**: an external-dependency entry naming a document or
   mechanism that was in fact in the supplied material (checked against the
   manifest, and by V for mechanisms). A reviewer that did not read part of the
   material shows up here. Report the count and its share of the externals list.
10. **Wall-clock**: from the log (start of `ah ask` to exit).
11. **Retries**: attempts used for the cell (§8).
12. **Context bleed**: a `location` naming a file not in the cell's
    `MANIFEST.md`, or a clear reference to another cluster. A bled answer is
    rejected and re-run; it is never scored.

### 5.3 Per format and service

Over the 6 blocks of (cluster x service), both reps pooled per block: mean valid
findings, mean `CRITICAL/HIGH` valid, mean upheld rate, mean coverage, mean
false-external share, count of unreadable, truncated and failed cells, mean
wall-clock.

### 5.4 Run-to-run variance

Each cell has two reps. Per cell: the range |r1 - r2| of valid findings, and the
overlap J = |valid(r1) ∩ valid(r2)| / |valid(r1) ∪ valid(r2)| over group ids. The
**noise floor** is the mean range over the 18 cells, and the **self-overlap** is
the mean J. With n = 2 this is an estimate, not a test; the analysis says so.

### 5.5 What counts as a real difference

Format A beats format B on a service when **all** hold over the 6 blocks:

- the difference in mean valid findings is at least the larger of 2 findings and
  25 percent of B's mean;
- it exceeds that service's noise floor;
- it has the same sign in at least 5 of the 6 blocks;
- A has no more unreadable or truncated cells than B.

Otherwise they are **indistinguishable at this n**. Six blocks cannot support a
significance claim: the rule is a decision threshold and the analysis calls the
result "indicative". A format with two or more unreadable, refused or failed
cells out of six on a service is **unsupported on that service** whatever its
findings. Coverage and false-external differences are judged by the same rule
(5 of 6 blocks, beyond the within-cell range).

### 5.6 Fall-off test (size ladder)

Rungs `RS` (from the matrix), `LD2`, `LD3`, per service. A rung **falls off** when
any of these holds against the next smaller rung, same service and format:

1. an unreadable or truncated answer in either rep;
2. read coverage lower by 20 percentage points or more;
3. **retention** is low: the share of the smaller rung's valid groups (union over
   both reps) that the larger rung's answers also contain is below the smaller
   rung's own self-overlap J minus 15 points (this compares the same findings in
   the same files, so it needs no invented material);
4. false externals at least double and rise by at least 3.

Valid findings per 10K tokens is reported as context, not as a criterion: a larger
cluster legitimately has more problems.

## 6. Submission log and answer storage

- Log: `experiment/submission-log.tsv`, append-only, one line per submission,
  failures and retries included, tab-separated, written **before** the answer is
  read for scoring. Columns: `utc_start`, `utc_end`, `host`, `profile`,
  `service`, `cell`, `attempt`, `modality` (derived from the command line, must be
  `deep-think`), `modality_observed` (what the service's UI or the `-v` stderr
  showed, else `unknown`), `driver` (`electron`, or the `--browser` value),
  `ah_version`, `prompt_sha256`, `input_sha256`, `command` (the exact command
  line), `exit_code`, `answer_path`, `bytes`, `status` (`ok`,
  `rejected:<reason>`, `blocked:<reason>`, `failed:<reason>`), `conversation_id`
  (from the `-v` stderr when printed, else `-`). An answer whose
  `modality_observed` is not Pro Extended or Deep Think is `rejected:modality`,
  kept and re-run.
- Answers: `experiment/answers/raw/<cell>.md` (stdout, verbatim),
  `experiment/answers/raw/<cell>.stderr` (the `-v` log), and `<cell>.a2.md` for a
  retry. Rejected, truncated and bled answers are kept, with the reason in the
  log; nothing is deleted. Blind copies and the key: `experiment/answers/blind/`
  and `experiment/answers/key.tsv` (§5.1).
- Results: filled scoring blocks go to `experiment/scoring-results.md`, one per
  cell, copied from the template; aggregates and conclusions go to
  `experiment/analysis.md` (M5), each claim citing a raw answer path or a log
  line. The template file itself is never filled in.
- Commit (path-limited) after every cell: the log line, the raw answer, the stderr.

## 7. Command lines

Run from the worktree root, on the host that owns the profile. `<P>` is the
browser profile the operator names for that service.

```bash
cell=RQ-P-CG-r1                  # <cluster>-<format>-<service>-<rep>
d=milestones/2026-11-25-Spec-Review-Campaign.data/experiment
ah ask --deep-think --incognito --service chatgpt --browser-profile "<P>" \
   --timeout 3600 --no-stream -v \
   --prompt-file "$d/prompts/P.md" \
   --attach-file "$d/inputs/RQ/packed.md" \
   > "$d/answers/raw/$cell.md" 2> "$d/answers/raw/$cell.stderr"
echo "exit=$?"
```

- Gemini: `--service gemini`. `F`: one `--attach-file "$d/inputs/<cluster>/files/<name>"`
  per file, manifest last. `Z`: one `--attach-file "$d/inputs/<cluster>/archive.zip"`.
- `--prompt-file` is the typed message and `--attach-file` a native upload. **That
  is the behaviour the experiment needs, not today's** (§3.1 C1, C2): today
  `--attach-file` concatenates text into the prompt. The flag spelling for `F` and
  `Z` is set by the amendment to `specs/CLI/ai-workflow.md`; if it differs from
  this section, edit this section (a recorded protocol change) before the first
  affected cell.
- Interim arm `P0` (today's behaviour, until the fix lands): the same command; the
  log's `status` stays `ok` and the `command` field carries the marker
  `[inline-concat]`. Never pooled with `P`.
- Before each run, check mechanically that the command line contains
  `--deep-think` or `--pro`, `--incognito` and `--timeout 3600`, and none of
  `--instant`, `--think`, `--xthink`, `--deep-research`, `--allow-login`,
  `--continue-session`, `--session`, `--all`, `--with-agents`; and that the prompt
  file's sha256 equals the one in `inputs-manifest.md`.

## 8. Failure handling

A **cell failure** is a result and is recorded. A **tool defect** is also a
friction-log entry (format in [`../friction-log.md`](../friction-log.md)), an
issue in agent-harbor's `issues/` through its own process, and a fix in a worktree
on a host with spare build capacity (decision S8: the fix runs in parallel and
blocks no other cell). A cell hit by a defect is re-run after the fix; the first
attempt stays in the log.

| Failure                                                                                                                            | Defect or cell?                                                                                                                                                                   | Action                                                                                                                                                                                    |
| ---------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Login required (profile logged out, session expired)                                                                               | Environment. Not a cell and not a retry: nothing was submitted                                                                                                                    | Stop that profile, log `blocked:login`, ask the operator through `fleet-campaign ask-creds`. Never extract or import credentials, never `--allow-login`. Resume at the same cell          |
| Captcha or bot challenge (for example the ChatGPT Cloudflare challenge)                                                            | Defect if it recurs on the default driver                                                                                                                                         | Log `blocked:challenge`. Retry once with `--browser chrome` and record `driver`. Friction entry and issue. If a service needs `--browser` every time, use it for all that service's cells |
| Usage limit reached                                                                                                                | Neither: a budget fact                                                                                                                                                            | Stop that service, log `blocked:limit` with the reset time if shown, run the other service. **Never fall back to a weaker modality.** The observed limit answers D9                       |
| Attachment refused by the service (too many, too large, type refused) and `ah ask` reported it clearly                             | A cell result: the format is unsupported for that service at that size                                                                                                            | Log `failed:attachment-refused:<message>`; keep it as evidence (H1, H2, size cap); no retry                                                                                               |
| Attachment silently dropped, a hang waiting for the upload chip, a generic error                                                   | Defect in `ah ask` or the adapter (M6 requires a clear error)                                                                                                                     | Friction entry, issue, fix; re-run the cell afterwards                                                                                                                                    |
| Wrong message placement (instruction inside the attachment, or a piece of the material typed as the message), seen in the `-v` log | Defect (the heuristics, §3.1 C2)                                                                                                                                                  | Stop all cells of that service; fix; re-run what was affected                                                                                                                             |
| Truncated or unreadable answer (under 400 characters, no externals section, cut mid-sentence)                                      | Cell if the service's own answer is cut or empty. Defect if the `-v` log shows `ah ask` returned early (timeout, stability threshold) or the same cut length repeats on a service | Reject, keep raw, one retry (another deep-think submission, logged). A second failure is `failed:unreadable`                                                                              |
| Context bleed (a `location` outside the cell's manifest, or another cluster's content)                                             | Defect in incognito handling if it recurs                                                                                                                                         | Reject, keep, re-run, log `rejected:bleed`. Two on one profile: stop that profile and file the issue                                                                                      |
| Wrong modality (the UI shows a weaker model or level)                                                                              | Defect in the adapter's mode selection                                                                                                                                            | Discard, log `rejected:modality`, friction entry, issue, re-run after the fix                                                                                                             |
| Timeout at 3600 s                                                                                                                  | Cell for `LD3`, where size is the variable. Elsewhere read the `-v` log first                                                                                                     | Log `failed:timeout`; one retry                                                                                                                                                           |

Retry cap: one per cell. A cell with two failures is recorded as failed and the
matrix moves on; it stays in the tables.

## 9. From results to the recommendation

Per service, in this order:

1. **Supported shapes.** Drop any format unsupported on that service (§5.5), and
   any shape `ah ask` cannot deliver (a defect, fixed first).
2. **Quality.** Among the supported formats take the one that beats the others
   under §5.5 on valid findings. If none does, compare coverage and false-external
   share under the same rule. If still none, the formats are **indistinguishable
   at this n** and the recommendation is `P` (the simplest, and the only shape
   `ah bundle` emits today), stated as a default on a tie and not as a win. If H3
   is falsified, the recommendation is "run more repetitions", not a format.
3. **Per service.** The recommendation may differ by service; `ah ask` then picks
   the shape by service.
4. **Size cap per shape.** The largest rung that does not fall off (§5.6), in
   tokens and files, per service. With three rungs the cap is a bracket (for
   example "between 150K and 400K"); say so. If the bracket is wider than a factor
   of 2.5, propose one more rung as a follow-up, not as part of this run.
5. **Reviewer instruction.** The `{{MATERIAL}}` sentence of the winning format,
   with the manifest, becomes part of the standard reviewer prompt.

Spec sections this result would amend, each as a `Proposed` amendment with file,
section, new text and reason, reported to the operator (decision D6; nothing is
marked approved):

- `specs/Spec-Writing.md`: the bundle and delivery rules (shape per service, size
  caps, the unpacking sentence, `MANIFEST.md` and per-file revision), the
  flag-externals instruction as part of the standard reviewer prompt, and, where
  the scoring here sharpens them, the independence and un-primed rules (distinct,
  valid and false-external counts as round-record signals).
- `specs/CLI/ai-workflow.md`: `ah ask --attach-file` (native, repeatable, archive
  where a service supports it, a clear error where not), `--attach-bundle`
  delivering the chosen shape, the deep-think timeout default, a per-service
  capability table, and `ah spec refine` using the chosen shape.
- `specs/Configuration.md`: `[bundles.*]` keys for output shape, per-service size
  and file-count caps, manifest and revision recording; the `[ask]` timeout.
- `platform/specs/Review-Methodology.md`: its token table and the 190K
  single-submission budget, replaced by the measured caps (the friction log of
  2026-11-25 says the table is stale).
- Later, in M6 and not from this file: the 2026-07 case study and
  `Agentic-Loop-Design-Insights.md`.

## 10. Before the first submission

1. An independent sub-agent reviews this protocol; its findings are committed
   beside it and resolved (M3 verification). It is given this file and the plan,
   not the manager's opinion of them.
2. R0 is complete and `preflight.md` is committed.
3. Inputs exist, and `inputs-manifest.md` lists the commits, hashes and token
   counts.
4. The operator has named the host and profile for each service and has answered,
   or consciously deferred, D9.

## 11. Assumptions made in this draft

- The `ah ask` behaviour in §3.1 is from reading the source on 2026-11-26. Nothing
  was run. R0 must confirm it with the installed `ah`.
- ChatGPT turns a large paste into one text attachment and Gemini receives one
  `review.md`; both are "one attached file" for `P`. Whether the service reads
  that attachment as full context is not knowable offline.
- The template's Role line is kept for all clusters although `RQ` and `RS` are not
  multi-tenant platforms. The operator may prefer a neutral line; that would be a
  recorded protocol change before R2.
- Ladder sizes are the master table's bytes/4 estimates until the packer measures
  them.
- Judges are local sub-agents, not online reviewers, and run no `ah ask`.
- The 20 probe files use text from a public specification, so no private spec goes
  into a probe.
