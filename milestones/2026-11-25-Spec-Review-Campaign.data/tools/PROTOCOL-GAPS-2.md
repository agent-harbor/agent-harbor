<!-- markdownlint-disable MD013 -->
<!-- cspell:ignore chatgpt incognito argv runquota -->

# Protocol gaps found while writing `run_cell.py`

Second list, after [`PROTOCOL-GAPS.md`](PROTOCOL-GAPS.md). `protocol.md` was not edited. Each item says what
`run_cell.py` assumes so the protocol can be corrected to match, or the tool changed.

1. **Flag spelling for native upload.** Section 7 uses `--attach-file`. In today's `ah ask` that flag is the
   text-concatenating `-f/--file` alias; the D10 prototype (`feat/ask-real-attachments`) adds `--upload` for
   native upload. `run_cell.py` defaults to `--upload` (config key `attach_flag`). Section 7 and the sheet should
   say `--upload` once D10 is approved, or the prototype's flag name changes (D14 question 1).
2. **Section 6 answer paths versus the tool's.** Section 6 stores `answers/raw/<cell>.md`, `<cell>.stderr`,
   `<cell>.delivery`, `<cell>.a2.md`. The brief for the tool asked for `answers/<cell>/r<N>.answer.md` and
   `.stderr.log`; `run_cell.py` writes those, plus `.meta.json`, `.check.json`, `.delivery`. `blind.py`'s inputs
   (`answers/raw/`) and the scoring sheet need one of the two layouts chosen.
3. **Where the recorded hashes live.** Sections 3.3, 7 and 10 say `inputs-manifest.md` records "the sha256 of each
   shape" and the prompt hash, in no stated form. The tool reads lines with one digest and one key
   (`RQ/packed.md`, `RQ/archive.zip`, `RQ/files/<name>`, `RQ/files/MANIFEST.md`, `prompts/<P>.md`); a table with
   several digests per row is ignored and the run refuses ("no sha256 for ..."). The generator that writes
   `inputs-manifest.md` must emit that form, or the protocol must state another.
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
17. **`externals-not-last` is a heading heuristic.** A later markdown heading of the same or a higher level than the
    externals heading (any heading when the title is plain or bold) means "not last". `blind.find_externals_end` uses a
    finer rule for blinding; the two can disagree on an answer that ends with prose after the list.
