<!-- markdownlint-disable MD013 -->
<!-- cspell:ignore chatgpt incognito argv runquota pydoc -->

# Protocol gaps found while writing `run_cell.py`

Second list, after [`PROTOCOL-GAPS.md`](PROTOCOL-GAPS.md). `protocol.md` was not edited. Each item says what
`run_cell.py` assumes so the protocol can be corrected to match, or the tool changed.

**Integration status (2026-11-26).** Items 1, 2, 3 and 16 are settled in one module, [`layout.py`](layout.py),
which `run_cell.py`, `blind.py`, `planted.py` and `build_inputs.py` all import; the decision is stated in each
item below and in [`INTEGRATION.md`](INTEGRATION.md). The protocol text (sections 3.3, 6, 7, 10) and
`scoring-sheet.md` still need the matching edits, listed under items 18 to 26 and in the integration report.

1. **Flag spelling for native upload.** Section 7 uses `--attach-file`. In today's `ah ask` that flag is the
   text-concatenating `-f/--file` alias; the D10 prototype (`feat/ask-real-attachments`) adds `--upload` for
   native upload. **Settled in `layout.UPLOAD_FLAG`: one flag, `--upload`, for every shape** (P, F and Z are all
   native uploads; there is no per-shape flag, and `--attach-file` is the alias the delivery check exists to
   catch). `run_cell.py` takes it from there (config key `attach_flag` overrides it). Still open: section 7, the
   sheet and `test_check_cmd.py` still write `--attach-file`; they follow D10/D14 question 1.
2. **Section 6 answer paths versus the tool's.** Section 6 stores `answers/raw/<cell>.md`, `<cell>.stderr`,
   `<cell>.delivery`, `<cell>.a2.md`. The tool had written `answers/<cell>/r<N>.answer.md` and `.stderr.log`.
   **Settled: the protocol's layout.** Attempt 1 is `answers/raw/<cell>.md`, attempt N at least 2 is
   `answers/raw/<cell>.a<N>.md`; `.stderr`, `.delivery`, and the tool's two sidecars `.meta.json` and
   `.check.json` sit beside each answer with the same stem. `blind.py` already accepted the `.a<N>` suffix
   (`parse_cell`) and now takes `--root` to pick the scored attempt of each cell (the highest one whose saved
   check says `ok`) and its manifest by `layout.py`. The log's `answer_path` column holds the same path.
3. **Where the recorded hashes live.** Sections 3.3, 7 and 10 say `inputs-manifest.md` records "the sha256 of each
   shape" and the prompt hash, in no stated form. **Settled: `sha256sum` lines, one digest and one key per
   line** (`<sha256>  <key>`; a markdown table row with one digest also parses; `layout.parse_recorded_hashes`
   is the one parser). Keys: `<cluster>/packed.md`, `<cluster>/archive.zip`, `<cluster>/files/<name>`,
   `<cluster>/MANIFEST.md` (rungs) and `<cell>/prompt.txt` (one prompt copy per cell, replacing
   `prompts/<P>.md`). `build_inputs.py` writes them (102 lines for the 43 cells) and `--check` verifies them.
   Section 3.3 should say so.
4. **Section 5.2 item 1 versus item 2 order.** Item 1 says the delivery check comes first, but a refused
   attachment never produces delivery lines, so it would always be `rejected:delivery`. The tool tests `refused`
   (exit non-zero plus a refusal text in the `-v` log) before the delivery check, then delivery, then
   `cannot-open`, then `cut`. Say so in the protocol.
5. **`cannot-open` versus `cut` for a run that hit the timeout.** "None of its locations resolves" is trivially
   true of an empty or partial answer from a killed run. The tool skips the location test when the run hit
   `--timeout` (so it is `cut`), keeps explicit `CANNOT_OPEN:` lines first, and treats an empty answer at exit 0 as
   `cannot-open`. A killed run with no delivery record is `rejected:delivery` (a hung upload is a defect, section
   8), not `cut`.
6. **What the `-v` log gives for the typed message.** The prototype logs `typed message <chars> chars, sha256 <hex>`
   of the adapter's text, and `submitting: prompt <chars> chars, sha256` of the prompt string `ah` read. Whether `ah`
   trims a trailing newline from `--prompt-file` is not documented. The tool accepts the file's bytes or the same
   trimmed of trailing whitespace and records which matched in `delivery.notes`. The protocol says "equal sha256";
   decide whether trimming is allowed (D14 question 13 asks whether `-v` should print the text itself).
7. **Classification of non-delivery `ah` failures is heuristic.** The `-v` formats for a login block
   (`not_authenticated`), a usage limit, a challenge and an attachment refusal are not documented, only named in
   section 8. The tool matches `not_authenticated`, `usage limit`/`limit reached`, `captcha|challenge|cloudflare`
   and `too many files|attachment ... refused|exceeds` on stderr when the exit code is non-zero. A non-zero exit that
   matches none is `rejected:defect` (section 8 "generic error"). The real messages must be recorded in
   `preflight.md` and the patterns corrected.
8. **Completion line (section 5.2 item 2) is unknown.** No document names the `-v` line that marks a finished
   answer. The test exists (`completion_line_regex`, `completion_line_enforced`) and is off by default, as the
   protocol requires until R2.
9. **`modality_observed` has no source.** Section 6 wants it from the `-v` log and the UI. No `-v` line naming the
   model or level is documented, so the log column is `-` and `check` does not test it (section 5.2 item 7 stays
   manual).
10. **The log status is provisional.** The log is append-only and written before the answer is read, so its
    `status` comes from the process outcome only (`ok`, `failed:cut` when killed, `blocked:<r>`, `failed:exit-<n>`).
    The classification (`failed:refused`, `rejected:delivery`, ...) lives in `r<N>.check.json`. The sheet's
    "Status is the final log status" needs a script that joins the two, or a second append-only line per check.
11. **`short` answers and retries.** Section 5.2 item 3 makes `short` a flag, not a failure, so a 10-character
    answer is a scored, successful attempt and `run` refuses a second attempt. If the operator wants such answers
    retried, the protocol must call an empty or near-empty answer a failure type.
12. **Retry cap versus defect re-runs.** Section 8 allows one retry per cell for failures, and a re-run after a
    defect fix with no cap. The tool counts only `failed:*` attempts toward the cap, so `rejected:*` and
    `blocked:*` attempts can repeat, each one spending budget. Probes allow no `failed:*` retry. Confirm.
13. **Budget.** Section 2.3 counts submissions, not log lines; a blocked login (nothing submitted) is still one
    log line and one unit of budget in the tool. If blocked attempts should be free, the budget definition and the
    log (a `blocked:*` line) need to say so.
14. **The operator's marker prompt is not logged.** `PR-M-GM` spends one operator-typed Gemini prompt that no tool
    sees (section 2.3). `gemini-isolation.txt` carries it as `marker:`; there is no log line for it.
15. **The 43-cell index excludes the optional cells.** `PR-F11-GM`, `PR-Z11-GM` and the smoke arm `P0` are not in
    `cell_index()`; the smoke arm in particular is inline concatenation, which the delivery check would reject.
    Adding them needs the operator's decision and a per-cell `allow_paste` (the check already supports it).
16. **Where `MANIFEST.md` lives for the ladder.** Rungs have only `packed.md` in the protocol. The tool looks for
    `inputs/<rung>/files/MANIFEST.md`, then `inputs/<rung>/MANIFEST.md`; a rung without one cannot run.
    **Settled:** `<bulk>/LD2/MANIFEST.md` and `LD3/MANIFEST.md` sit beside `packed.md` (recorded like any input,
    and the same text starts the packed file); a rung has no `files/` or `archive.zip`.
17. **`externals-not-last` is a heading heuristic.** A later markdown heading of the same or a higher level than the
    externals heading (any heading when the title is plain or bold) means "not last". `blind.find_externals_end` uses a
    finer rule for blinding; the two can disagree on an answer that ends with prose after the list.

## Found while integrating (items 18 to 27)

18. **Prompts moved.** The protocol and `RUN-CELL.md` name `prompts/<P|F|Z>.md`, `PR-F13.md`, `PR-Z.md` and
    `PR-M-GM.md`. The layout is one copy per cell, `inputs/<cell>/prompt.txt` (43 files), each with its sha256
    in `inputs-manifest.md`, so a log line names the exact file typed. Sections 3.3, 6, 7, 10 and the sheet need
    the path. The probe and marker prompts are not `make_prompts.py` output; `build_inputs.py` writes them from
    the text of section 3.3 and rule 2 (they differ only in the parenthesis, as 3.3 says).
19. **Ladder prompts.** `make_prompts.py` has no ladder prompt. Every rung cell types the `RS` prompt of its
    format (persona constant, only size varies). Its neighbour line names `rb-hcr-and-codetracer-integration`
    and `rb-build-engine-and-incremental-invalidation`, which are INSIDE `LD2` and `LD3`; the sentence tells the
    reviewer to name owning specs of what is not in the material. Owner of `make_prompts.py`: a rung variant
    whose neighbour line leaves out the clusters the rung contains, or the operator accepts the sentence.
20. **The six-hunk diff in `inputs-manifest.md` (section 10 item 3) against D1 and section 3.4.** The diff and
    the key are the answers. `inputs-manifest.md` records only the commit, per-file source and copy hashes and
    git blob ids, the hunk count and the sha256 of `planted.diff` and `ground-truth.json`
    (`inputs/planted-manifest.json`); the diff and the key stay in the scratchpad until D1 is answered.
    Section 10 item 3 should say "the hunk count and the diff's sha256".
21. **Token recount (section 2.2: within 1 percent, else record and rebuild).** With `MANIFEST.md` first and the
    provenance block, `packed.md` is 1.0153 (RQ), 1.0147 (RS), 1.0101 (BP), 1.0121 (LD2) and 1.0085 (LD3) of the
    table's figure (bytes / 4). The excess is the manifest (about 2 to 8 KB), the provenance comment and the
    headings, which the table never counted; `build_inputs.py` records the ratios and the warning in
    `inputs-manifest.md`. Section 2.1 says the recount replaces the table: `ladder_check.py` and the sizes need
    the recounted figures (or a statement that overhead is excluded).
22. **Provenance header of a planted file.** `gen_bundles.provenance_header` says the contents "are the git
    blobs at the commit below". For the nine planted files the header names the planted copy's blob id (so the
    id is what `git hash-object` gives for the text the reviewer reads), which is not a blob of that commit.
    The wording is `gen_bundles.py`'s; it is not edited here.
23. **D13 gates running, not building.** `build_inputs.py` uses the two interim scripts of rule 6 (the `RQ`
    `P` join and the flat names) to prepare the inputs. D13 is not answered; `run` does not check D13, so the
    operator must not approve `RQ`, `F` or `Z` cells unless D13 allows them. `inputs-manifest.md` says which
    inputs were copied from `gen_bundles` output and which were built from the snapshot.
24. **`RUN-CELL.md` is stale** (it still lists `prompts/*.md`, `answers/<cell>/r<N>...` and the old key
    grammar). `INTEGRATION.md` holds the current layout and the 43-cell dry-run.
25. **`plan --dry-run` is the check before approval.** It exits 1 unless the prompt, every uploaded file and
    `MANIFEST.md` have a recorded sha256 that matches; `plan` without the flag still only warns. Neither reads
    the approval file; `run` without it still refuses.
26. **Probe material source.** Section 3.3 asks for "filler from a public specification" and random canaries.
    The filler is text of the Python Language Reference (`pydoc_data.topics`, public) and the canaries are
    `sha256("<seed>:<probe>:<n>")[:8]` with the seed recorded by `--probe-seed`, so the same seed rebuilds the
    same files (no timestamps), and `PR-F13` and `PR-Z` differ. If "random" must mean unpredictable, pass a seed
    drawn at R0 and record it in `preflight.md`.
27. **Bulk inputs location.** The inputs are not committed (section 3.3, D1). `inputs/bulk-root.txt` (one line,
    written by the builder) tells every tool where they are; `SPEC_REVIEW_INPUTS_DIR` or `--inputs-dir`
    overrides it. On another host, rebuild with `build_inputs.py` from the same pinned commits (the table pins
    them) and compare `--check` against the committed `inputs-manifest.md`.

## Added 2026-11-26 after tightening check_cmd.py

28. `check_cmd.py` rejects a value on a boolean flag (`--deep-think=x`, `--non-interactive=x`), stricter than Appendix A's code, which lets `--non-interactive=false` pass and could switch the flag off. Proposal: state the rule in section 7 and keep the stricter code.
29. A `--pro` or `--instant` sitting in a value position (for example a browser profile named `--pro`) is treated as a flag and fails closed. Appendix A and the code agree, but only because every `--` token counts as a flag; the protocol text should say so.
30. The installed `ah ask --help` documents `--pro` as an alias of `--deep-think` and `--temporary` as equivalent to `--incognito`. Appendix A forbids `--temporary` and requires an explicit `--incognito`, which is stricter than needed and harmless.
