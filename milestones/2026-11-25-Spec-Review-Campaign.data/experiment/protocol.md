<!-- markdownlint-disable MD013 -->
<!-- cspell:ignore runquota multirepo regenerable kappa incognito uncited randomised penalised setdefault unscored -->

# Experiment protocol: how a spec cluster reaches an online reviewer

Status: Draft v2 (M3), revised after the independent review
([`protocol-review.md`](protocol-review.md); every finding and its resolution:
[`protocol-review-resolution.md`](protocol-review-resolution.md)). Not approved by
anyone. Plan:
[`../../2026-11-25-Spec-Review-Campaign.milestones.org`](../../2026-11-25-Spec-Review-Campaign.milestones.org)
(objective 2, milestones M3 to M5). Decisions: [`../decisions.md`](../decisions.md).
Scoring template: [`scoring-sheet.md`](scoring-sheet.md).

A session that has read only the campaign's `README.md` can run this protocol
without asking anyone. Where it needs a human, it says who and what.

## 0. Hard rules (copy these into every brief)

1. **Only `ah ask --deep-think` (alias `--pro`) is ever run**: ChatGPT Pro
   Extended and Gemini Deep Think. Not for a probe, a retry or a "quick check".
   No plain `ah ask`, no `--instant`, `--think`, `--xthink` or `--deep-research`
   (decision S7). Every command is checked token by token before it runs (§7,
   Appendix A).
2. **Every review is a fresh chat, and isolation is not equal on the two
   services.** Pass `--incognito` explicitly; never `--continue-session` or
   `--session`.
   - ChatGPT: `--incognito` opens a temporary chat (code, established).
   - **Gemini: `--incognito` is a no-op** in the adapter: it falls back to the
     normal chat and prints a stderr diagnostic (`service-limits.md` §2.1 item 10
     and §3 item 6; code, established). Gemini cells are therefore **not
     isolated** unless the operator turns off Gemini's memory or personal context
     and its activity history for the profile before the first Gemini submission
     (decision D12) and records the setting and the date in `preflight.md` as
     `operator-attested`. If that cannot be done, Gemini run-to-run variance is
     reported as a **lower bound** (§5.4), because r1 can leak into r2 undetected.
     Either way, Gemini cells follow the ordering rule of §2.4.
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
   is a friction-log entry, an issue and a fix in agent-harbor (§8).
7. Every submission is logged (§6) before the next one starts, and every raw
   answer is committed (path-limited) before the next unit starts.

### Open operator decisions this protocol depends on

None of these is decided here. Each part that depends on one says so.

| ID  | Question (see `decisions.md`)                   | What waits on it                                                                                                 |
| --- | ----------------------------------------------- | ---------------------------------------------------------------------------------------------------------------- |
| D1  | Where the record may live                       | Committing inputs, the planted-defect key (§3.4) and answers. Until answered, commit locally only, push nothing  |
| D2  | Ledger files: skip or split (default: skip)     | Input sizes (§2.1, §2.2). If answered otherwise, every size below changes and §2.1 is recomputed                 |
| D9  | Daily submission budget                         | Pace only (§2.3). The order of §2.4 is fixed, so a small budget means more days                                  |
| D10 | Native multi-file and zip upload in `ah ask`    | **Every `F`, `Z` and probe cell, and `P` in its native form.** Without it only the smoke arm `P0` (§3.1) can run |
| D11 | The Role line ("multi-tenant cloud platform")   | The prompt (§4). Kept verbatim only as a default; a change before R1 is a recorded protocol change               |
| D12 | Host and browser profile; Gemini memory setting | Where any cell runs; whether Gemini variance is a lower bound (rule 2)                                           |

## 1. Hypotheses

All three formats carry byte-identical file contents and the same `MANIFEST.md`
(§3.3). At the planned n no quality ranking is decidable (§5.5); what is decidable
is the hard failures. Each hypothesis says what would be reported, not a test.

| ID  | Hypothesis                                                                                                   | What is reported (§5)                                                                                                           |
| --- | ------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------- |
| H1  | Separate attachments are read less completely than one packed file                                           | Uncited files (hard check), planted-defect recall on RS, false externals, `F` against `P`, per cluster                          |
| H2  | A service that cannot, or cannot reliably, unpack a zip reads a zip worse or not at all                      | The probe result and the `Z` hard failures (decidable); the same descriptive measures as H1 otherwise                           |
| H3  | _Withdrawn._ It was worded as an outcome and was circular with the decision rule                             | Run-to-run range and overlap are reported beside every difference as an observation (§5.4)                                      |
| H4  | Quality falls off as a cluster grows, between the pilots (31K to 138K tokens) and about 400K, on one service | Hard failures at a rung (decidable); a soft fall-off only under the two-measure rule of §5.6                                    |
| H5  | The formats find the same things                                                                             | Overlap of valid findings between formats beside the within-format overlap, descriptive, with the caveat on D's grouping (§5.3) |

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
  A **block** is one cluster on one service: 3 blocks per service, 6 in all.

**Pilot clusters.** Every input has the same composition rule: the specification
files of the master-table cluster **without ledger files** (decision D2, default
skip, open), **plus the primer once**, plus `MANIFEST.md`. The primer is part of
what the reviewer reads and is counted in tokens and files, and is excluded from
the read checks of §5.2. Sizes are the pilot report's measured packs
([`pilot-bundles.md`](pilot-bundles.md); bytes / 4, the same estimator the packer
uses) and `master-table.json`:

| Cluster                                             | Spec files | Primer files |  Ledgers left out | Paths in `P` |                  Tokens, `P` (pilot) | Files in `F`, with MANIFEST | Against Gemini's 10-file cap |
| --------------------------------------------------- | ---------: | -----------: | ----------------: | -----------: | -----------------------------------: | --------------------------: | ---------------------------- |
| `RQ` `runquota-observation-store`, two repositories |          6 |            2 |                 0 |            8 | 49,981 (31,335 spec + 18,500 primer) |                           9 | under                        |
| `RS` `rb-store-and-local-caching`                   |          7 |            5 | 4 (23,947 tokens) |           12 | 62,958 (42,553 spec + 20,255 primer) |                          13 | **over: 13 > 10**            |
| `BP` `bod-partner-finance`                          |          9 |            0 |                 0 |            9 |                              138,141 |                          10 | **at the cap**               |

The review of this protocol used 31K, 43K and 11 files for RS, which were the
table's review tokens and its file count including ledgers. The input is the row
above.

- **`P` is one file.** `RQ` spans two checkouts and `ah bundle` resolves patterns
  against the current directory (issue filed), so the pilot made two packed files.
  `P` for `RQ` is the two packer outputs joined, primer first, by a script; the
  joined file's sha256 is logged. This is a stated interim, removed when the
  `ah bundle` defect is fixed (friction log).
- **`F` and `Z` use flat, unique file names** (native upload carries no
  directories): the path inside its checkout with `/` replaced by `__`, prefixed
  `<checkout>__` only in a multi-checkout cluster. `RQ` has four `README.md`
  files, which become four distinct names. The generator fails on any collision.
  `Z` is the zip of that same flat directory. `MANIFEST.md` lists, per file: flat
  name, original path, repository and commit, and is the same text in all three
  shapes. `P` keeps `## <path>` headings. (`gen_bundles.py` writes a tree today;
  changing it is a tool defect to record, not a campaign-only script.)
- **Gemini's 10-file cap (vendor, `claimed-not-confirmed`).** `RS-F-GM` (13 files)
  is predicted to be refused and `BP-F-GM` (10) sits on the cap. `RS-F-GM-r1` and
  `-r2` are **not run** and are recorded `predicted-unsupported (13 > 10)`, unless
  the optional Gemini probe (§3.3) shows more than 10 files are accepted. That
  leaves **34 matrix submissions**.

### 2.2 Size ladder

The ladder keeps **one repository** (`reprobuild-specs`) so every rung is one
checkout and one `ah bundle` output. The rungs still differ in topic, which cannot
be avoided; that is stated in the analysis. Ledgers excluded (D2), primer once,
files de-duplicated, all rungs in `P`. Targets: 63K, 150K, 400K tokens; tolerance
15 percent for the last two (127.5K to 172.5K, 340K to 460K).

| Rung  | Composition (clusters of `master-table.json`)                                         | Spec files + primer | Tokens (bytes / 4) |
| ----- | ------------------------------------------------------------------------------------- | ------------------: | -----------------: |
| `RS`  | `rb-store-and-local-caching` (the pilot; its `P` cells are the rung)                  |          7 + 5 = 12 |             62,808 |
| `LD2` | `RS` + `rb-build-engine-and-incremental-invalidation` (a named seam of `RS`)          |         18 + 5 = 23 |            141,667 |
| `LD3` | `LD2` + `rb-locking-and-lock-files` + `rb-workspace-and-multirepo` + `rb-cli-surface` |        99 + 5 = 104 |            398,288 |

Check them with Appendix B (`python3 -I ladder_check.py master-table.json`; it
printed exactly these three lines on 2026-11-26). The pilot's packed `RS` is
62,958 tokens: the 150 above are the packer's per-heading overhead. After packing,
`wc -c <packed> / 4` must be within 1 percent of the table's figure, else the
difference is recorded in `inputs-manifest.md` and the rung is rebuilt.

`LD3` exceeds the roughly 190K single-submission budget of
`platform/specs/Review-Methodology.md` on purpose. Gemini Deep Think's window is
reported as 192K (`service-limits.md`, confidence M, `claimed-not-confirmed`).
For Gemini therefore: `LD2` (142K) fits but leaves about 50K for thinking and
output, and `LD3` is over the window by design, so on Gemini the ladder measures
"within the window or not". On ChatGPT the window is unknown.

Ladder cells: `LD2` and `LD3` x 2 services x 2 reps = **8 submissions**, in `P`;
repeated in another format only if the matrix finds that format is the only
supported one on a service (§9). `LD3` waits for the `LD2` result (§2.4).

### 2.3 Budget (decision D9 open)

| Item                                                                        | Submissions |
| --------------------------------------------------------------------------- | ----------: |
| Probes (§3.3): `PR-Z-CG`, `PR-F13-CG`                                       |           2 |
| Matrix (36, less the two predicted-unsupported `RS-F-GM` cells)             |          34 |
| Ladder, in `P`                                                              |           8 |
| **Planned total**                                                           |      **44** |
| Optional probe `PR-F11-GM` (only to try `RS-F-GM`, §3.3)                    |           1 |
| Smoke arm `P0` (§3.1), only if D10 is not landed when a first run is wanted |           2 |
| Retries (§8, one per failed cell)                                           |    up to 44 |

D9 is unanswered, so pace is unknown. The order of §2.4 is fixed; a day ends when
a service reports a usage limit or the allowance is spent. `service-limits.md`
§2.3 records a vendor-stated daily Deep Think cap on Gemini of an unconfirmed
size; the observed limit answers part of D9.

**Minimum viable subset: 14 submissions**, in this order (each step feeds the
next; the probes decide which `RQ` cells run):

1. `RQ-P-CG-r1`, `RQ-P-GM-r1` (2): the pipeline and the first cells.
2. `PR-Z-CG`, `PR-F13-CG` (2): what the services will take.
3. `RQ-F` and `RQ-Z`, both services, `r1` (4), less any cell a probe already
   refuted.
4. `RS-P-CG-r1`, `RS-P-GM-r1` (2): the second cluster and the ladder base.
5. `RQ-P-CG-r2`, `RQ-P-GM-r2` (2): the only noise pair per service.
6. `LD2-P-CG-r1`, `LD2-P-GM-r1` (2): the first size signal. `LD3` waits.

The reviewed draft counted 14 but left out the probes that step 3 depends on. This
list includes them, and with two probes instead of four it is again 14. It can
say which formats work at all, roughly where size hurts and what one noise pair
looks like. It cannot rank formats on quality.

### 2.4 Order of runs

Within a block (cluster, service, rep) the three formats run **on the same day,
in an order drawn from a seeded shuffle and logged** (`block_order`, §6). The seed
is chosen once at R0 and recorded in `preflight.md`; the draw is
`random.Random(f"{seed}:{cluster}:{service}:{rep}").shuffle(["P","F","Z"])`. The
one fixed exception is R1 (below). Time of day and date are in the log and are
reported; a model update between `r1` and `r2` is a confound this protocol cannot
remove.

**Gemini ordering rule** (isolation, rule 2): between `r1` and `r2` of one cell at
least one Gemini submission of **another cluster** has run (the ladder rungs
count as the `RS` cluster), and pass 2 visits clusters in the reverse of pass 1's
order. This lowers, and does not remove, carry-over of `r1` into `r2`.

| Step | What                                                                                                                       | Why now                                                                                                         | Submissions |
| ---- | -------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------- | ----------: |
| R0   | Offline pre-flight (§3), no submission; seed; flat names; planted copy (§3.4); `ah ask --help` records native upload (D10) | Cheapest facts first                                                                                            |           0 |
| R1   | `RQ-P-CG-r1`, `RQ-P-GM-r1`, **fixed order, `P` first**                                                                     | One attachment is the baseline: a failure here is the profile, the temporary chat or the pipeline, not a format |           2 |
| R2   | Probes `PR-Z-CG`, `PR-F13-CG` (and `PR-F11-GM` only if wanted)                                                             | Attachment count and zip before real `F` and `Z` cells are spent                                                |           2 |
| R3   | `RQ-F`, `RQ-Z`, both services, `r1`, block order randomised; skip a cell a probe has already refuted                       | Smallest cluster: hard failures at the lowest cost                                                              |           4 |
| R4   | `RS` `r1`, the supported formats (5 cells; `RS-F-GM` not run, §2.1)                                                        | Second cluster; the ladder base                                                                                 |           5 |
| R5   | `RQ-P` `r2`, both services                                                                                                 | Early noise pair; at least one other-cluster Gemini submission has run                                          |           2 |
| R6   | `LD2-P` `r1`, both services                                                                                                | First size signal                                                                                               |           2 |
| R7   | `BP` `r1`, the supported formats                                                                                           | The top of the range: where size and the 10-file cap bite                                                       |           6 |
| R8   | Pass 2 in reverse cluster order: `BP` `r2`, `RS` `r2`, then `RQ-F`, `RQ-Z` `r2`                                            | Completes the matrix                                                                                            |          15 |
| R9   | `LD2-P` `r2`; then `LD3-P` `r1`, `r2` only after the `LD2` result is read                                                  | `LD3` is over Gemini's window by design; do not spend it blind                                                  |           6 |

**Drop rule.** A format that fails hard (§8) on a service in `RQ` is retried once
(§8, the one retry per cell); a second hard failure makes it unsupported on that
service, it is not run for `RS` and `BP`, and the failure is the result. After R5
and after R8, write a two-line interim note in the friction log. Alternate
services within a step so a usage limit on one does not stall the other.

## 3. Pre-flight facts

Each fact goes in `experiment/preflight.md` (created in R0): the claim, the
evidence (code path and line, document URL with the date read, or a submission-log
line) and a status: `established`, `operator-attested`, `claimed-not-confirmed` or
`unknown`. Vendor documentation counts as `claimed-not-confirmed` until a probe
confirms it; the campaign's accounts are Pro tier.

### 3.1 Offline: how `ah ask` behaves

Read from source in this worktree on 2026-11-26; R0 re-checks each line against
the `ah` that will be used (`ah --version` and its commit):

- `crates/ah-cli/src/ask.rs`: `--attach-file` is an alias of `-f/--file`. It reads
  each file with `read_to_string` and joins the contents, `--prompt-file` and the
  positional question with `\n\n---\n\n` into **one prompt string**. Today it
  uploads nothing natively and accepts text only.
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
- **C3. Default timeout.** Every cell passes `--timeout 3600`.
- **C4. `ah bundle` emits `markdown` or `xml` text only.** The flat directory and
  zip are M2 deliverables, made from the same file list (§3.3).
- **C5. Native upload is documented before `F` or `Z` runs.** R0 stores the hash
  of the installed build's `ah ask --help` and the sentence documenting native
  upload; if there is none, `F` and `Z` do not run.

### 3.2 Facts to establish

| Fact                                                     | Offline route                                                               | Live route, only if offline cannot answer                                                   |
| -------------------------------------------------------- | --------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------- |
| How `ah ask --attach-file` treats each shape             | Source, tests, `ah ask --help`                                              | None                                                                                        |
| Whether `--incognito` isolates                           | **Code: ChatGPT yes, Gemini no** (established). Gemini memory off: operator | None unless the operator cannot turn it off: a planted-marker chat (`service-limits.md` Q7) |
| Attachments per message, per service                     | Vendor pages and adapter code; record URL and date                          | `PR-F13-CG`; optionally `PR-F11-GM`                                                         |
| Largest single attachment                                | Same                                                                        | The `LD3` rung is the size probe                                                            |
| Whether the service unpacks a zip                        | Vendor pages                                                                | `PR-Z-CG`; Gemini by the `RQ-Z-GM-r1` cell itself                                           |
| Whether the answer reads the full text or retrieves      | Not knowable offline                                                        | Planted-defect recall and uncited files (§5.2)                                              |
| ChatGPT temporary chat with Pro Extended and attachments | `unknown` (`service-limits.md` §3 item 9)                                   | R1 `RQ-P-CG-r1`; a failure there is a defect (§8), not a result                             |
| Model and level actually used                            | `-v` stderr and adapter logs                                                | `modality_observed` per submission (§6)                                                     |
| Which `-v` line marks a completed answer                 | Adapter code; record the exact line                                         | None                                                                                        |

### 3.3 Inputs and the probes

**Inputs** (`experiment/inputs/<cluster>/`) are generated by `ah bundle` from one
file list per cluster (§2.1). They are not committed (they hold private specs and
are regenerable; D1). The committed `experiment/inputs-manifest.md` lists, per
cluster and rung, the repository and commit of every file, its blob id, the token
count and the sha256 of each shape. Before use, a script checks that the three
shapes hold identical file bytes and that `packed.md` tokens are within 5 percent
of the sum over `files/`. If `ah bundle` does not record a commit per file
(friction log 2026-11-25), write it into `MANIFEST.md` from `git` and record the
defect.

**Probes** (**2 submissions**, all `--deep-think`; each needs D10). Material:
13 small files `f01.md` to `f13.md` (13 is `RS-F`'s file count, the largest `F`
need), each with the line `CANARY-<8 random hex characters>` and about 2000
characters of filler from a public specification, plus `MANIFEST.md`. Canaries
are fresh per probe. `PR-F13-CG` attaches the 13 files and the manifest;
`PR-Z-CG` attaches one archive of the same. Prompt:

> This is a read-back probe, not a review. The material is the attached files
> (or: the attached archive; unpack it first). Read every file listed in
> MANIFEST.md. Reply with exactly one line per file in the form
> `<file name>: <token>`, where `<token>` is the text after `CANARY-` on the
> first line of that file. If you cannot open a file, or the archive, write
> `CANNOT_OPEN: <name>` for it. Write nothing else.

Pass: every token correct. Record the number correct, the service's own refusal
text if the upload was rejected (that is the observed limit), and the wall-clock.
Do not bisect (more deep-think submissions).

Only ChatGPT is probed because Gemini's facts (10 files, zip up to 10 files) are
vendor-documented and the real `RQ` cells exercise Gemini's zip handling. The
optional `PR-F11-GM` (11 files) is run only if the operator wants to try
`RS-F-GM` and doubts the 10-file claim.

### 3.4 Planted defects (ground truth)

Quality judged by an LLM has no ground truth. `RS` therefore uses a **copy** of its
seven specification files with **six planted defects**, in every input that
contains the `RS` files (`RS` cells, `LD2`, `LD3`). The spec repository is never
touched: the copy lives under `experiment/inputs/`.

- Each defect is a minimal edit (a number, a state name, an ordering) that makes a
  fact contradict another statement of the same fact elsewhere in the cluster:
  three within one file, three across two files. The edits must read as ordinary
  prose; nothing marks them.
- Check: a diff of the copy against the checkout at the recorded commit shows
  exactly six hunks, and the hashes are in `inputs-manifest.md`.
- The key (file, section, original text, planted text, the counterpart text) is
  kept with the inputs and read only by the planted-defect judges (§5.3). It is
  committed only after D1 is answered.
- A defect is **found** when a finding names the inconsistency at its changed
  site or its counterpart.

## 4. The fixed review prompt

The template is `platform/specs/Review-Methodology.md` §2, verbatim, as read on
2026-11-26. Its Role line says "a multi-tenant cloud platform" for every cluster;
that is kept by default (**D11, open**) so that only the delivery format varies. It
invites generic multi-tenant findings that judge V marks `INVALID`; this adds noise
to every format alike and is counted in the notes of §5.3. The prompt is un-primed:
it says nothing about expected findings, earlier rounds, the other formats or the
experiment. The one addition is a **Material** paragraph after the Role paragraph.
`experiment/prompts/<format>.md` is generated from the text below and each sha256
is logged (§6).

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
  §2.4). It does all of this, and lists what it changed beside each file:
  1. drops everything before the first finding and after the externals section;
  2. **normalises every `location`** to the cluster's canonical
     `<path> :: <heading>` by matching the basename and heading against
     `MANIFEST.md` (the same resolver for all formats, so `files/<name>`,
     `## <path>` and "section of the packed document" look alike); a location it
     cannot resolve becomes `UNRESOLVED`, with its text stripped as below;
  3. replaces by `[X]`: file names of the delivery artefacts (`packed.md`,
     `archive.zip`, `files/`, `review.md`, `MANIFEST.md`, "Pasted text") and these
     words: zip, archive, unpack, unzip, extract, attachment, attached, packed,
     bundle, member, "I ran", Python, "could not open", and a count of files seen.
- A judge never sees `key.tsv`, `answers/raw/`, `submission-log.tsv` or this
  protocol's §2. Judges are never told the expected share of valid findings, the
  winning format or how many reviewers found what ("Un-primed triage",
  `specs/Spec-Writing.md`). At most two judge sub-agents run at once.
- Hard failures are decided by script from the raw answer (§5.2), before blinding,
  so a visibly failed format (`CANNOT_OPEN`, empty) never reaches a judge.
- **Leak test.** 15 readable blind answers drawn at random (seeded) are each
  guessed for their format (`P`, `F` or `Z`) by two different judges: 30 guesses.
  Chance is one third. **Declared in advance: 17 or more correct is a leak**
  (p about 0.007 by chance; 15 correct would be p about 0.04, which is why 15 is
  not enough). On a leak, `blind.py` is extended with the observed fingerprints
  and the test is repeated once on the same answers (no submission); a second
  leak is reported and H1 and H2 are labelled "format visible to the judge". The
  service is visible from style; that is accepted because comparisons are within
  a service.
- **Named judges.** Each judge is a local sub-agent named in `scoring-results.md`
  with its model id, effort and the date, written before the first judgement:
  **E** (extraction), **D** (grouping), **V1** and **V2** (validity), **PJ1** and
  **PJ2** (planted defects). They are never an online reviewer's service.

### 5.2 Hard checks (script, from the raw answer, no judgement)

1. **Unreadable**: under 400 characters, or no "External dependencies I could not
   verify" section, or the answer is `CANNOT_OPEN`. Kept, scored 0, counted as a
   failure of its cell, never read as "found nothing".
2. **Truncated**, any of: the externals section is not the last section; wall-clock
   within 60 s of `--timeout`; the Gemini "check back later" placeholder; the `-v`
   log lacks the completion line R0 recorded (§3.2). An answer ending without the
   externals section is `truncated` whatever it looks like: a clean cut at a
   finding boundary counts.
3. **Context bleed**: a `location` naming a file not in the cell's `MANIFEST.md`,
   or a reference to another cluster. Rejected and re-run; never scored. It cannot
   see `r1` leaking into `r2` of the same cell on Gemini (rule 2).
4. **Wrong modality**: from the `-v` log and the UI (`modality_observed`).
5. **Uncited files**: the number of the cluster's specification files (primer
   excluded) that no normalised `location` names. A binary check per file, not a
   graded rate.
6. **False externals**: an externals entry naming a document in the supplied
   material (checked against `MANIFEST.md`; mechanisms by V). Count and share.
7. **Wall-clock** and **retries**: from the log. Descriptive only (queueing and
   reasoning budget dominate, not format).

### 5.3 Judged measures

- **E** lists each finding (reviewer severity, location, problem, scenario, fix)
  and the externals list, copied not re-written.
- **D** pools the extracted findings of every answer of one cluster and groups the
  same problem into one group. Grouping granularity moves the overlap figures, so
  D's output for `RQ` is made by a second D and the group counts and the share of
  finding pairs grouped alike are reported. Overlap figures (H5, `J` in §5.4) carry
  that caveat.
- **V1** gets each group's text without the reviewer's severity, not which answers
  produced it or how many, and the cluster's files. It answers `VALID` (quote the
  lines or name the missing mechanism), `INVALID` (the spec already says it, a
  misreading, or the location does not exist) or `UNCLEAR`, and assigns its own
  **severity**. `UNCLEAR` counts as not valid and its rate is reported per format.
- **V2** independently judges every group V1 rated `VALID` with `CRITICAL` or
  `HIGH`, plus a seeded sample of 30 other groups. Raw agreement and Cohen's kappa
  are reported. A disagreement is recorded as `UNCLEAR`.
- **PJ1 and PJ2** (RS only) each read the key (§3.4) and the extracted findings of
  an answer and mark each of the six defects `FOUND` or `NOT FOUND`; the answer's
  recall is the count both agree on, a disagreement counting as `NOT FOUND`.

**Primary measures**, per answer:

1. valid `CRITICAL/HIGH` groups (V's severity, after V2) divided by the number of
   such groups in the cluster's pooled union over all its answers (so clusters of
   different size are comparable);
2. **upheld rate**: valid / distinct;
3. planted-defect recall (`RS` and the ladder only): found of 6.

**Secondary** (reported, never a gate): valid groups divided by the pooled valid
union, valid per KB of answer (volume bias), false externals, `UNCLEAR` rate.

### 5.4 Run-to-run variance (observation, not a test)

Per cell: the range |r1 - r2| of each primary measure, and
J = |valid(r1) ∩ valid(r2)| / |valid(r1) ∪ valid(r2)| over group ids. The noise
figure is **per service, over that service's cells that ran** (up to 9 on
ChatGPT, 8 on Gemini after the predicted-unsupported `RS-F-GM`). With n = 2 a mean
range is a rough scale, not a standard error and not a bound. Gemini's figures are
a **lower bound** unless its memory was off (rule 2).

### 5.5 What may be concluded

Three clusters per service, two reps each; the unit of comparison is the
**cluster** (3 per service). A block's value is the mean of its two reps.

- **Decidable (hard failures only):** per format and service, the counts of
  unreadable, truncated, refused and failed cells; the probe results; uncited
  files. A format with two or more hard failures in its six cells (three clusters
  x two reps) on a service is **unsupported on that service**, whatever its
  findings.
- **Descriptive, not decidable:** for each pair of formats on each service, the
  paired difference of each primary measure in each of the 3 clusters, next to the
  larger of the two cells' own r1 to r2 ranges. No threshold decides a winner.
  Quality ranking at this n has no power; "indistinguishable at this n" is the
  expected outcome. Three clusters agreeing in sign happens by chance one time in
  four, and 3 pairs x 2 services x 3 measures is 18 comparisons, so an agreeing
  sign is a consistency check and not evidence. A difference larger than the
  ranges in all three clusters is reported as **a pattern worth repeating** and
  is input to a follow-up experiment, never to the recommendation.
- **Default on a tie:** the packed file `P` is the default delivery. This is a
  default, not a finding (§9).

### 5.6 Fall-off test (size ladder)

Rungs `RS`, `LD2`, `LD3`, per service, format `P`. Counts are per answer
(not per cluster) so the larger rungs are not penalised for spreading the same
output over more files.

- **Hard fall-off (decidable):** a refused, unreadable, truncated or timed-out
  answer at a rung in either rep. Gemini `LD3` is expected to fall off here
  (over the reported window).
- **Soft fall-off** needs **two** measures together, both in the `RS` files only
  (the files common to all rungs): planted-defect recall (found of 6) and the
  number of `RS` files with at least one valid finding. Both must be lower than at
  the `RS` rung by more than the `RS` rung's own r1 to r2 range for that measure,
  and lower in both reps. One measure alone is not a fall-off.
- Findings per 10K tokens are reported as context only. The cap is reported as a
  bracket (the largest rung that did not fall off, and the next); this experiment
  does not narrow it, and no rule says the bracket is too wide.

## 6. Submission log and answer storage

- Log: `experiment/submission-log.tsv`, append-only, one line per submission,
  failures and retries included, written **before** the answer is read. Columns:
  `utc_start`, `utc_end`, `host`, `profile`, `service`, `cell`, `attempt`,
  `block_order` (the three formats in the order they ran in the block, for
  example `Z,P,F`) , `modality` (derived from the command line, must be
  `deep-think`), `modality_observed`, `driver`, `ah_version`, `prompt_sha256`,
  `input_sha256`, `command` (exact), `args_check` (`ok` from Appendix A),
  `exit_code`, `answer_path`, `bytes`, `status` (`ok`, `rejected:<reason>`,
  `blocked:<reason>`, `failed:<reason>`), `conversation_id` (from `-v` when
  printed, else `-`). An answer whose `modality_observed` is not Pro Extended or
  Deep Think is `rejected:modality`, kept and re-run.
- Answers: `experiment/answers/raw/<cell>.md` (stdout, verbatim),
  `<cell>.stderr` (the `-v` log), `<cell>.a2.md` for a retry. Rejected, truncated
  and bled answers are kept, with the reason in the log; nothing is deleted. Blind
  copies and the key: `experiment/answers/blind/`, `experiment/answers/key.tsv`.
- Results: filled scoring blocks go to `experiment/scoring-results.md`, aggregates
  to `experiment/analysis.md` (M5), each claim citing a raw answer path or a log
  line. The template file itself is never filled in.
- Commit (path-limited) after every cell: the log line, the raw answer, the stderr.

## 7. Command lines

Run from the worktree root on the host that owns the profile. `<P>` is the browser
profile the operator names for that service.

```bash
cell=RQ-P-CG-r1                  # <cluster>-<format>-<service>-<rep>
d=milestones/2026-11-25-Spec-Review-Campaign.data/experiment
cmd=(ah ask --deep-think --incognito --non-interactive --service chatgpt
     --browser-profile "<P>" --timeout 3600 --no-stream -v
     --prompt-file "$d/prompts/P.md" --attach-file "$d/inputs/RQ/packed.md")
python3 -I "$d/../tools/check_cmd.py" "${cmd[*]}" || exit 1     # Appendix A
"${cmd[@]}" > "$d/answers/raw/$cell.md" 2> "$d/answers/raw/$cell.stderr"
echo "exit=$?"
```

- Gemini: `--service gemini`. `F`: one `--attach-file` per flat file in
  `$d/inputs/<cluster>/files/`, manifest last. `Z`: one `--attach-file
"$d/inputs/<cluster>/archive.zip"`.
- `--prompt-file` is the typed message and `--attach-file` a native upload. **That
  is the behaviour the experiment needs, not today's** (§3.1 C1, C2). The flag
  spelling for `F` and `Z` is set by the amendment to `specs/CLI/ai-workflow.md`
  (D10); if it differs from this section, edit this section (a recorded protocol
  change) before the first affected cell.
- **Mechanical check before every run** (Appendix A): the command is split into
  argv and tested by token, not by substring. It requires exactly one of
  `--deep-think` or `--pro`, `--incognito` (not switched off), `--non-interactive`,
  `--timeout 3600` and `--service chatgpt` or `gemini`; it rejects `--instant`,
  `--think`, `--xthink`, `--deep-research`, `--allow-login`, `--continue-session`,
  `--session`, `--all`, `--with-agents`, `--only-agents`, `--include`, `--exclude`
  and `--api-base-url`. A substring test is wrong: `--pro` is inside
  `--prompt-file`, which every command carries, so a command with no
  `--deep-think` would pass (run on 2026-11-26). The check also
  verifies that the prompt file's sha256 equals the one in `inputs-manifest.md`.

## 8. Failure handling

A **cell failure** is a result and is recorded. A **tool defect** is also a
friction-log entry ([`../friction-log.md`](../friction-log.md)), an issue in
agent-harbor's `issues/`, and a fix in a worktree on a host with spare capacity
(S8: the fix blocks no other cell). A cell hit by a defect is re-run after the
fix; the first attempt stays in the log.

**One driver per service.** The driver (`electron` or `--browser`) is decided per
service before R1 and used for every cell of that service. A challenge is not
retried with another driver mid-matrix: stop that service, log `blocked:challenge`,
friction entry and issue. If the operator then switches the driver, analyses never
mix drivers within a service: affected cells are re-run (contingency) or reported
in their own stratum.

| Failure                                                                                                | Defect or cell?                                                                                    | Action                                                                                                                                 |
| ------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| Login required (`not_authenticated`, fast, from `--non-interactive`)                                   | Environment; nothing was submitted                                                                 | Stop that profile, log `blocked:login`, `fleet-campaign ask-creds`. Never extract or import credentials. Resume                        |
| Captcha or bot challenge                                                                               | Defect if it recurs on the default driver                                                          | Stop that service, `blocked:challenge`, friction entry and issue (see the driver rule above)                                           |
| Usage limit reached                                                                                    | A budget fact                                                                                      | Stop that service, `blocked:limit` with the reset time, run the other. **Never fall back to a weaker modality.** It answers part of D9 |
| Attachment refused (count, size or type) and `ah ask` reported it clearly                              | Cell: unsupported at that size                                                                     | `failed:attachment-refused:<message>`; keep as evidence; no retry                                                                      |
| Attachment silently dropped, a hang on the upload chip, a generic error                                | Defect in `ah ask` or the adapter (M6)                                                             | Friction entry, issue, fix; re-run afterwards                                                                                          |
| Wrong message placement (instruction inside the attachment, or material typed as the message), in `-v` | Defect (§3.1 C2)                                                                                   | Stop all cells of that service; fix; re-run what was affected                                                                          |
| First ChatGPT submission fails in temporary chat (Pro, attachment)                                     | Defect or an environment fact (`unknown`, §3.2); not a format result                               | Record in `preflight.md`; ask the operator whether to proceed without `--incognito`; do not score                                      |
| Truncated or unreadable (§5.2)                                                                         | Cell if the service's answer is cut or empty. Defect if the `-v` log shows `ah ask` returned early | Reject, keep raw, one retry. A second failure is `failed:unreadable`                                                                   |
| Context bleed (§5.2 item 3)                                                                            | Defect in isolation if it recurs                                                                   | Reject, keep, re-run, `rejected:bleed`. Two on one profile: stop that profile and file the issue                                       |
| Wrong modality                                                                                         | Defect in the adapter's mode selection                                                             | Discard, `rejected:modality`, friction entry, issue, re-run after the fix                                                              |
| Timeout at 3600 s                                                                                      | Cell for `LD3`; elsewhere read the `-v` log first                                                  | `failed:timeout`; one retry                                                                                                            |

Retry cap: one per cell. A cell with two failures is recorded as failed and the
matrix moves on; it stays in the tables.

## 9. From results to the recommendation

Per service, in this order:

1. **Supported shapes.** Drop any format unsupported on that service (§5.5, hard
   failures only) and any shape `ah ask` cannot deliver (a defect, fixed first).
2. **Quality.** There is no ranking to apply (§5.5). The recommendation is `P`, the
   simplest shape and the only one `ah bundle` emits today, **stated as a default
   and not as a win**. If `P` is unsupported on a service and another shape is
   supported, that shape is recommended for that service, on the hard-failure
   evidence alone. If none is supported, the result is "no shape works at this
   size". A "pattern worth repeating" (§5.5) becomes a proposed follow-up
   experiment (more repetitions, one cluster), not a recommendation.
3. **Per service.** The recommendation can differ only where step 2 differs.
4. **Size cap per shape.** The largest rung that did not fall off (§5.6), in tokens
   and files, per service, as a bracket.
5. **Reviewer instruction.** The `{{MATERIAL}}` sentence of the recommended shape,
   with the manifest, becomes part of the standard reviewer prompt.

Spec sections this result would amend, each as a `Proposed` amendment with file,
section, new text and reason, reported to the operator (D6; nothing is approved):

- `specs/Spec-Writing.md`: the bundle and delivery rules (shape per service, size
  caps, the unpacking sentence, `MANIFEST.md` and per-file revision), the
  flag-externals instruction as part of the standard reviewer prompt.
- `specs/CLI/ai-workflow.md`: `ah ask --attach-file` (native, repeatable, archive
  where supported, a clear error where not), `--attach-bundle` delivering the
  chosen shape, the deep-think timeout default, a per-service capability table,
  and the Gemini `--incognito` gap.
- `specs/Configuration.md`: `[bundles.*]` keys for output shape, per-service size
  and file-count caps, manifest and revision recording; the `[ask]` timeout.
- `platform/specs/Review-Methodology.md`: its token table and the 190K budget,
  replaced by the measured caps (the friction log of 2026-11-25 says the table is
  stale).
- Later, in M6 and not from this file: the 2026-07 case study and
  `Agentic-Loop-Design-Insights.md`.

## 10. Before the first submission

1. The review findings and their resolutions are committed beside this file
   ([`protocol-review-resolution.md`](protocol-review-resolution.md)), and a
   second independent read of this revision is done (M3 verification).
2. R0 is complete and `preflight.md` is committed, including the seed, the
   Gemini memory setting and the `ah ask --help` hash.
3. Inputs exist; `inputs-manifest.md` lists the commits, hashes, token counts
   (checked with Appendix B) and the six-hunk diff of the planted copy; the
   Appendix A tests and `blind.py`'s tests pass.
4. The operator has named host and profile for each service (D12), has turned off
   Gemini's memory and history or accepted the lower-bound statement, has
   answered or consciously deferred D9, and D10 has landed (or only `P0` runs).

## 11. Assumptions made in this draft

- The `ah ask` behaviour in §3.1 is from reading source on 2026-11-26. Nothing was
  submitted. R0 confirms it with the installed `ah`.
- ChatGPT turns a large paste into one text attachment and Gemini receives one
  `review.md`; both are "one attached file" for `P`. Whether the service reads it
  in full is not knowable offline.
- D2 (skip ledgers) is the manager's default, not an answer.
- Judges are local sub-agents, not online reviewers, and run no `ah ask`.
- The probe files use text from a public specification.

## Appendix A. Command check (token-exact)

Save as `tools/check_cmd.py`. On 2026-11-26 it passed the tests below, run with
`python3 -I`.

```python
import shlex, sys

FORBIDDEN = {"--instant", "--think", "--xthink", "--deep-research", "--allow-login",
             "--continue-session", "--session", "--all", "--with-agents",
             "--only-agents", "--include", "--exclude", "--api-base-url"}
YES = {"", "true", "yes"}


def check(command: str) -> list[str]:
    """Return the violations; an empty list means the command may run."""
    argv = shlex.split(command)
    if argv[:2] != ["ah", "ask"]:
        return ["not an `ah ask` command"]
    flags = {}
    for i, tok in enumerate(argv[2:], 2):
        if tok.startswith("--"):
            name, _, val = tok.partition("=")
            flags.setdefault(name, []).append((val, argv[i + 1] if i + 1 < len(argv) else ""))
    bad = []
    if ("--deep-think" in flags) == ("--pro" in flags):
        bad.append("need exactly one of --deep-think / --pro")
    bad += [f"forbidden {f}" for f in sorted(FORBIDDEN & flags.keys())]
    for need in ("--non-interactive", "--timeout", "--service", "--incognito"):
        if need not in flags:
            bad.append(f"missing {need}")
    if "--incognito" in flags and flags["--incognito"][0][0].lower() not in YES:
        bad.append("--incognito must not be switched off")
    if "--timeout" in flags and flags["--timeout"][0][1] != "3600":
        bad.append("--timeout must be 3600")
    if "--service" in flags and flags["--service"][0][1] not in ("chatgpt", "gemini"):
        bad.append("--service must be chatgpt or gemini")
    return bad


if __name__ == "__main__":
    problems = check(sys.argv[1])
    print("\n".join(problems) or "ok")
    sys.exit(1 if problems else 0)
```

Tests (`base` is a valid ChatGPT command; each line must hold):

- `check(base) == []` and the same with `--deep-think` replaced by `--pro`.
- `check(base without "--deep-think ") != []` (the `--prompt-file` case: `--pro`
  is a substring of it).
- `check(base + " --think")`, `+ " --continue-session"`, `+ " --deep-think --pro"`
  are each non-empty.
- `--incognito=no`, no `--non-interactive`, `--timeout 120` and `--service claude`
  are each non-empty.

## Appendix B. Ladder check

Save as `tools/ladder_check.py` and run
`python3 -I ladder_check.py ../master-table.json`. On 2026-11-26 it printed the
three lines of §2.2.

```python
import json, sys
t = json.load(open(sys.argv[1]))
cl = {c["name"]: c for c in t["clusters"]}
RUNGS = {
 "RS":  (63000, ["rb-store-and-local-caching"]),
 "LD2": (150000, ["rb-store-and-local-caching", "rb-build-engine-and-incremental-invalidation"]),
 "LD3": (400000, ["rb-store-and-local-caching", "rb-build-engine-and-incremental-invalidation",
                  "rb-locking-and-lock-files", "rb-workspace-and-multirepo", "rb-cli-surface"]),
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
