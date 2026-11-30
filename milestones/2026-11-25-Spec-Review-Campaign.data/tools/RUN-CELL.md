<!-- markdownlint-disable MD013 -->
<!-- cspell:ignore chatgpt incognito argv sha256sum stdin killpg flock ahlog -->

# `run_cell.py`: running one review cell

Runs one cell of the [protocol](../experiment/protocol.md) matrix, ladder or probe set
(43 cells in `cell_index()`), checks the saved answer against the section 5.2 hard checks and
reports progress. Standard library only; run it with `python3 -I` from the campaign data directory
(`milestones/2026-11-25-Spec-Review-Campaign.data`). It only ever builds `ah ask --deep-think` and
contacts a service only when every guard below holds. Tests: `python3 -I tools/test_run_cell.py`
(118 tests; they use a local fake `ah`, nothing goes online).

The operator's step-by-step checklist is [`../experiment/START-HERE.md`](../experiment/START-HERE.md); the
file layout and the dry-run of all 43 cells are in [`INTEGRATION.md`](INTEGRATION.md); open protocol points are in
[`PROTOCOL-GAPS-2.md`](PROTOCOL-GAPS-2.md).

```bash
python3 -I tools/run_cell.py plan  RQ-P-CG-r1                   # the argv, check_cmd-verified; warns about unrecorded hashes
python3 -I tools/run_cell.py plan  RQ-P-CG-r1 --dry-run         # the same, exit 1 unless every hash matches its record
python3 -I tools/run_cell.py run   RQ-P-CG-r1 --attempt 1 --dry-run   # same as plan --dry-run; never reads the approval file
python3 -I tools/run_cell.py run   RQ-P-CG-r1 --attempt 1 --block-order Z,P,F
python3 -I tools/run_cell.py check RQ-P-CG-r1 --attempt 1       # exit 0 only when the verdict is ok
python3 -I tools/run_cell.py status
```

Global options, given before the sub-command: `--root` (default `experiment/` beside `tools/`), `--config`
(default `<root>/run-config.json`), `--inputs-dir` (the bulk inputs directory, below) and `--ah <path>`.
`--ah` replaces only the executable: the argv is `ah ask ...` in the log and in the checks, and the executable
that ran is recorded in `<cell>.meta.json`. Exit codes: 0 done, 1 the cell ran but did not succeed (or a dry run
found a problem), 2 an error (a file is missing or malformed), 3 `run` refused.

## Where everything is (`layout.py` is the one source)

| What                  | Path (relative to `experiment/` unless noted)                                                                            |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------ |
| Prompt of one cell    | `inputs/<cell>/prompt.txt` (43 committed copies; the file the typed message is read from)                                |
| Shape P, F, Z         | `<bulk>/<cluster>/packed.md`, `<bulk>/<cluster>/files/<flat name>`, `<bulk>/<cluster>/archive.zip`                       |
| Manifest              | `<bulk>/<cluster>/files/MANIFEST.md`, else `<bulk>/<cluster>/MANIFEST.md` (ladder rungs)                                 |
| Probe canaries        | `<bulk>/PR-F13/canaries.tsv`, `<bulk>/PR-Z/canaries.tsv` (`name<TAB>token`; read by `check`)                             |
| Answer, attempt 1     | `answers/raw/<cell>.md` with `.stderr`, `.ahlog`, `.delivery`, `.meta.json`, `.check.json`                               |
| Answer, attempt N >=2 | `answers/raw/<cell>.a<N>.md` with `.a<N>.stderr`, `.a<N>.ahlog`, `.a<N>.delivery`, `.a<N>.meta.json`, `.a<N>.check.json` |
| Submission log        | `submission-log.tsv` (21 columns of protocol section 6, header written with the first line)                              |

`<bulk>` (the large inputs, which hold private specifications and are not committed) is the first of:
`--inputs-dir` or the config key `inputs_dir`, the environment variable `SPEC_REVIEW_INPUTS_DIR`, the one line
of `inputs/bulk-root.txt` (written by `build_inputs.py`), else `inputs/`. On 2026-11-26 the pointer names a
scratchpad directory that is temporary; see START-HERE step 1.

## Files it reads (all under `experiment/`)

| File                   | Content                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| ---------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `run-config.json`      | A JSON object; every key optional. `host` (default the machine name), `ah_version` (default `-`), `attach_flag` (default `--upload`; leave it), `driver` (default `electron`), `grace_s` (default 120), `inputs_dir`, `completion_line_regex` and `completion_line_enforced` (leave off until R2 shows the line, protocol 5.2 item 2), and `services.chatgpt` / `services.gemini` = `{"browser_profile": "<name>", "browser": "<chromium or path>"}`  |
| `SUBMISSIONS-APPROVED` | Three lines: `approved-by: <a person's name>`, `budget: <integer >= 1>`, `date: YYYY-MM-DD`. Lines starting with `#` and blank lines are ignored; other lines are ignored; a key given twice is refused. The name must have at least three letters, no `<>[]{}`, and none of the words claude, anthropic, agent, assistant, bot, llm, gpt, codex, manager, operator, auto, script, tbd, todo, none, n/a, unknown, example, placeholder, yes, approved |
| `inputs-manifest.md`   | One line per recorded hash: `<sha256>  <key>` (two spaces; exactly one 64-hex digest and one key per line; a markdown table row with one digest and one key works too). Keys: `<cluster>/packed.md`, `<cluster>/archive.zip`, `<cluster>/files/<name>`, `<cluster>/MANIFEST.md` and `<cell>/prompt.txt`. Written by `build_inputs.py`; `build_inputs.py --check` re-reads it                                                                          |
| `gemini-isolation.txt` | Either `memory-setting: on (operator-waived)` and `date: YYYY-MM-DD` (decision D17, the current record), or `key: value` lines: `memory-setting: off (operator-attested)`, `date: YYYY-MM-DD`, `marker: PLUM-17-<8 hex>`, `marker-test: pass`, `marker-test-answer: answers/raw/PR-M-GM.md` (a path under `experiment/`). The answer file is re-read at every Gemini run and must contain neither `PLUM-17` nor the hex                               |

## `plan`, `plan --dry-run` and `run --dry-run`

`plan` prints JSON: the argv and its one-line `command`, the prompt path and sha256, the files to upload (F: sorted
flat names, `MANIFEST.md` last), the sha256 of the input (for F: the sha256 of the `<name><TAB><sha256>` lines),
the profile and driver, warnings, and one row per hash the cell depends on (the prompt, every uploaded file and
the manifest: path, size, actual and recorded sha256, `status` of `match`, `MISMATCH`, `unrecorded` or `missing`).
Every argv passes `check_cmd.check` first; one that fails is an error and nothing is printed. A prompt whose
sha256 differs from the record is an error; an unrecorded one is only a warning in `plan`.

`--dry-run` (on `plan` or on `run`) adds a `dry_run` object and exits 1 unless every row is `match`. It never
reads the approval file, the log or the Gemini record and contacts nothing, so it is the check to make after a
build or a move of the bulk directory. On 2026-11-26 all 43 cells exit 0 (`INTEGRATION.md` has the table).
Without a configured browser profile it still passes and only warns (`no browser profile configured ... (decision
D12)`); `run` refuses on the same condition.

## What `run` refuses (every reason is listed, nothing is spent)

1. `SUBMISSIONS-APPROVED` missing, with an `approved-by` that is not a person's name, or without a valid
   `budget` or `date`.
2. Submissions already spent are at least `budget`. Spent means log lines plus attempts whose answer file was
   claimed but never logged (an interrupted run still used a prompt). Every attempt that ran, `blocked:*` and
   `failed:*` ones included, is a log line and spends budget. `budget` is a cumulative cap over the whole log, not a daily one.
3. A line of `submission-log.tsv` fails `check_cmd.check_log`.
4. No `services.<service>.browser_profile` in `run-config.json` for the cell's service (decision D12). This
   applies to every cell, `PR-M-GM` included.
5. The cell's prompt, shape files or manifest have no recorded sha256, or differ from it.
6. A Gemini cell (the marker test `PR-M-GM` excepted) without a valid `gemini-isolation.txt`: the four fields
   above, `marker-test: pass`, and an answer file that is readable and free of the marker.
7. The attempt exists, is not the next one, an earlier attempt is unchecked (run `check` first), an earlier
   attempt is `ok` (never run twice), or the retry cap is reached: two attempts with a `failed:*` verdict (probes
   and the marker test: one). `rejected:*` and `blocked:*` attempts do not count toward the cap.

Then it claims `answers/raw/<cell>[.a<N>].md`, `.stderr` and `.ahlog` with `O_EXCL`, executes the argv with stdin closed,
`AH_LOG_FILE` set to that `.ahlog` and `NO_COLOR=1`, and a hard wall-clock limit of `--timeout` (3600) plus `grace_s` (default 120), kills the whole process group at the
limit, writes the answer and `.stderr`, writes `.meta.json` (`O_EXCL`), then appends one line to
`submission-log.tsv` in a single locked write. Nothing is overwritten. The log line's `status` is provisional, set
from the process alone, before the answer is read (below); `check` classifies. `run` exits 0 only when `ah`
exited 0 and was not killed.

## What `check` reports

JSON with `verdict`, `failure`, `is_answer` (false for anything that hit `--timeout`), `flags`, `delivery` (with
`pass`, `reasons`, `notes`, `unclassified_lines`), `notes` and, by kind, `canaries` (probes) or `marker_test`
(`PR-M-GM`). It saves `<stem>.check.json` and `<stem>.delivery` with `O_EXCL`; a second `check` must produce
identical bytes, else it fails with "exists and differs". **Consequence: the marker must be in
`gemini-isolation.txt` before the first `check` of `PR-M-GM`**, otherwise the saved result says
`not-checked (no marker recorded ...)` and cannot be redone. It does not test context bleed (protocol 5.2 item 6)
or the observed modality (item 7); those stay manual.

Order of the tests (protocol 5.2, gap 4 in `PROTOCOL-GAPS-2.md`): a non-zero exit whose stderr names a login, limit
or challenge is `blocked:*`; a non-zero exit with refusal text is `failed:refused`; a failed delivery check is
`rejected:delivery`; a non-zero exit that is not a timeout and matches nothing is `rejected:defect`; only then,
for a run that is otherwise ok, `failed:cannot-open` (a `CANNOT_OPEN:` line, or no `location` of the answer
resolves to the manifest; skipped for a run that hit `--timeout`) and `failed:cut` (killed, or wall-clock within
60 s of `--timeout`, or the Gemini "check back later" placeholder, or, only when configured and enforced, no
completion line in the `-v` log).

Delivery passes when: the delivered attachment names equal the expected set (P: `packed.md`; F: the flat files with
`MANIFEST.md`; Z: `archive.zip`), no attachment is `review.md` or `Pasted text` and no line says the prompt was
pasted or sent as a file, there is exactly one typed-message line whose length and sha256 equal the trimmed prompt's, and a `whole prompt typed; nothing pasted` line is
present. Delivery-looking `-v` lines it cannot classify are listed in `delivery.unclassified_lines`, never guessed.

## Failure vocabulary

| Where                | Value                                                                | Meaning and what the operator does                                                                                                                                                            |
| -------------------- | -------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| log `status`         | `ok`                                                                 | `ah` exited 0. Run `check`; the verdict decides                                                                                                                                               |
| log `status`         | `failed:cut`                                                         | The process was killed at the wall-clock limit                                                                                                                                                |
| log `status`         | `blocked:login`, `blocked:limit`, `blocked:challenge`                | Non-zero exit and stderr matched `not_authenticated`, a usage or rate limit, or a captcha or Cloudflare challenge. Stop that service; see START-HERE                                          |
| log `status`         | `failed:exit-<n>`                                                    | Non-zero exit that matched none of the above                                                                                                                                                  |
| `check` verdict      | `ok`                                                                 | Scored (unless `is_answer` is false); flags are reported beside it, never failures                                                                                                            |
| `check` verdict      | `failed:refused`, `failed:cannot-open`, `failed:cut`                 | Delivery failure types of protocol 5.2 item 2: one retry (a new `--attempt`), two make a failed cell                                                                                          |
| `check` verdict      | `rejected:delivery`                                                  | The `-v` log does not show what protocol 5.2 item 1 requires (also: a build that prints no delivery lines). Kept, never scored, not a failure of the format; re-run after the defect is fixed |
| `check` verdict      | `rejected:defect`                                                    | A non-zero exit with no recognised refusal or block: a tool defect (protocol section 8). Friction-log entry, issue, re-run after the fix                                                      |
| `check` verdict      | `blocked:login`, `blocked:limit`, `blocked:challenge`                | As in the log; nothing usable was produced                                                                                                                                                    |
| `check` flags        | `short` (under 400 characters), `no-externals`, `externals-not-last` | Answer-quality flags of protocol 5.2 item 3: never a failure                                                                                                                                  |
| not produced by tool | `rejected:bleed`, `rejected:modality`, `not-run:*`                   | Recorded by hand (protocol sections 2.4, 5.2 and 8)                                                                                                                                           |

## `status`

JSON: the approval state (it works without the file), the budget used, and per service and per cell the attempts
and their verdicts (`unchecked` until `check` has run). It writes nothing.

## The `-v` lines it understands

Written for the D10 prototype on `feat/ask-real-attachments` (spec amendment `Proposed`, decisions D10 and D14).
`ah ask` writes these lines to a **log file**, not to stderr, even with `-v`: by default
`$HOME/.local/share/agent-harbor/agent-harbor.log`, shared and appended by every `ah` run, or the file named by `AH_LOG_FILE`
(`ah --log-file`). `run` therefore gives every attempt its own `AH_LOG_FILE` (`<stem>.ahlog`, never the shared default) and
`NO_COLOR=1` (otherwise the file holds ANSI colour escapes). `check` looks for the lines on stderr first, then in the
`.ahlog` (a build may write them to both), after stripping ANSI escapes and the prefix
`<UTC timestamp> INFO ah_cli::cloud_coding:` (a debug build adds `crates/ah-cli/src/cloud_coding.rs:<line>:`). The source
that supplied them is in `delivery.source` (`stderr`, `log` or `none`) and at the end of the `.delivery` line. When both
hold lines and they differ, or a source holds more than one `submitting: prompt` line (lines of an earlier run), the
delivery check fails; it does not guess. The prompt digest and the `typed message` length in the log are those of the
**trimmed** prompt text (`str.strip()`), counted in code points, so `check` compares them with the trimmed text of
`prompt.txt` (`prompt_sha256_trimmed`, `prompt_chars_trimmed` in `.meta.json`); `prompt_sha256`, the hash of the file's
bytes, stays the one in `inputs-manifest.md`. The formats, with `<s>` the service name:

- `ask [<s>] submitting: prompt <n> chars, sha256 <hex>`
- `ask [<s>] submitting: upload <name> (<n> bytes, sha256 <hex>)`
- `ask [<s>] delivered: attachment <name> (<n> bytes, sha256 <hex>)`
- `ask [<s>] delivered: typed message <n> chars, sha256 <hex>`
- `ask [<s>] delivered: whole prompt typed; nothing pasted`
- the failure forms `delivered: PASTED prompt text as a "Pasted text" attachment, ...`, `delivered: prompt text SENT AS review.md, ...` and `delivered: nothing reported before the failure`
- `Attached [<s>]: <name> (<n> bytes, sha256 <hex>)` and `Conversation id [<s>]: <id>`

**None of these formats has been seen from a real run** (they were verified by running the branch against a stand-in host). A build without them fails every cell as
`rejected:delivery`, which is the intended behaviour (protocol C6). The installed `ah 0.6.17-dev` has no
`--upload` and prints no such lines.

## What is verified and what is not

Verified by running on 2026-11-26: the 118 tests; `run --dry-run` of all 43 cells exits 0; `run` without the
approval file, the profile or the Gemini record refuses and writes nothing; with a fake `ah` in a scratch tree, a
`PR-M-GM` run writes the answer, `.stderr`, `.meta.json` and a log line, a second `check` after the marker changed
is refused, and a build that prints no delivery lines gets `rejected:delivery`. Not verified: any run against a
real `ah`, the `-v` formats above, the `blocked:*` and refusal patterns against real messages (gap 7), and the
completion line (gap 8).
