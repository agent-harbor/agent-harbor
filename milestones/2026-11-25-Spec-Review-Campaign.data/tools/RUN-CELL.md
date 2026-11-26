<!-- markdownlint-disable MD013 -->
<!-- cspell:ignore chatgpt incognito argv -->

# `run_cell.py`: running one review cell

Runs one cell of the [protocol](../experiment/protocol.md) matrix, ladder or probe set
(43 cells in `cell_index()`), checks the saved answer against the section 5.2 hard checks and
reports progress. Standard library only; run it with `python3 -I`. It never runs anything
but `ah ask --deep-think`, and it contacts a service only when every guard below holds.
Tests: `python3 -I tools/test_run_cell.py` (they use a local fake `ah`; nothing goes online).

```bash
python3 -I tools/run_cell.py plan  RQ-P-CG-r1                 # the exact argv, check_cmd-verified
python3 -I tools/run_cell.py run   RQ-P-CG-r1 --attempt 1 --dry-run   # same, never reads the approval file
python3 -I tools/run_cell.py run   RQ-P-CG-r1 --attempt 1 --block-order Z,P,F
python3 -I tools/run_cell.py check RQ-P-CG-r1 --attempt 1     # exit 0 only when the verdict is ok
python3 -I tools/run_cell.py status
```

Global options: `--root` (default `experiment/`), `--config` (default `<root>/run-config.json`),
`--ah <path>` (the executable; the logged command always starts `ah ask`, so the log passes
`check_cmd.py --log`).

## Files it reads (all under `experiment/`)

| File                                                       | Content                                                                                                                                                                                                                                                                                                                                  |
| ---------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `run-config.json`                                          | `host`, `ah_version`, `attach_flag` (default `--upload`, the D10 prototype's flag; section 7 still says `--attach-file`), `driver`, `grace_s` (default 120), `services.{chatgpt,gemini}.{browser_profile,browser}`, `completion_line_regex` and `completion_line_enforced` (leave off until R2 shows the line, protocol 5.2 item 2)      |
| `SUBMISSIONS-APPROVED`                                     | `approved-by: <a person's name>`, `budget: <integer>`, `date: YYYY-MM-DD`; `#` comments allowed. A placeholder, an agent or a role (`Claude`, `manager agent`, `TBD`, `<name>`) is refused                                                                                                                                               |
| `inputs-manifest.md`                                       | One line per recorded hash holding one 64-hex digest and one key: `<sha256>  <cluster>/packed.md`, `<cluster>/archive.zip`, `<cluster>/files/<name>`, `<cluster>/files/MANIFEST.md` (or `<cluster>/MANIFEST.md`), `prompts/<name>.md`. Table rows with backticks work too. The protocol does not fix this format; this is the tool's one |
| `gemini-isolation.txt`                                     | `memory-setting: off (operator-attested)`, `date:`, `marker: PLUM-17-<8 hex>`, `marker-test: pass`, `marker-test-answer: <path under experiment/>`. The answer is re-read at every Gemini run and must contain neither `PLUM-17` nor the hex                                                                                             |
| `prompts/<P,F,Z>.md`, `PR-F13.md`, `PR-Z.md`, `PR-M-GM.md` | The typed message                                                                                                                                                                                                                                                                                                                        |
| `inputs/<cluster>/packed.md`, `archive.zip`, `files/`      | The shapes. `inputs/PR-F13/` and `inputs/PR-Z/` hold the probes; an optional `canaries.tsv` (`name<TAB>token`) lets `check` score a probe                                                                                                                                                                                                |

## What `run` refuses (all reasons are listed, nothing is spent)

1. `SUBMISSIONS-APPROVED` missing, without a person's name, `budget` or `date`, or with a key twice.
2. Submissions already spent are at least `budget`. Spent means log lines plus attempts whose answer
   file was claimed but never logged (an interrupted run still used a prompt).
3. A line of `submission-log.tsv` fails `check_cmd.check_log`.
4. No browser profile configured for the service (D12).
5. The cell's prompt, shape files or `MANIFEST.md` have no recorded sha256 in `inputs-manifest.md`, or
   differ from it.
6. A Gemini cell (the marker test `PR-M-GM` excepted) without a valid `gemini-isolation.txt`.
7. The attempt exists, is not the next one, an earlier attempt is unchecked (run `check` first), an
   earlier attempt is `ok` (idempotent), or the retry cap is reached (two `failed:*` attempts; probes
   and the marker test none). `rejected:*` and `blocked:*` attempts do not use the cap.

Then it claims `answers/<cell>/r<N>.answer.md` and `.stderr.log` with `O_EXCL`, executes the argv
with stdin closed and a hard wall-clock limit of `--timeout` (3600) plus `grace_s`, kills the whole
process group at the limit, writes `r<N>.meta.json` (`O_EXCL`), then appends one 21-column line to
`submission-log.tsv` in a single locked `write`. The log status is provisional (`ok`,
`failed:cut` when killed, `blocked:<login|limit|challenge>`, `failed:exit-<n>`); the verdict of
`check` is the classification.

## What `check` reports

JSON with `verdict` (`ok`, `failed:refused|cannot-open|cut`, `rejected:delivery|defect`,
`blocked:<reason>`), `is_answer` (false for anything that hit `--timeout`), `flags` (`short`
under 400 characters, `no-externals`, `externals-not-last`), the delivery check and its notes.
It saves `r<N>.check.json` and `r<N>.delivery` (`O_EXCL`; a re-check must give identical bytes).
Delivery pass requires: the delivered attachment names equal the expected set, no pasted text or
`review.md`, one typed-message line whose length and sha256 equal the prompt's, and a
`whole prompt typed; nothing pasted` line. Delivery-looking `-v` lines it cannot classify are
listed in `delivery.unclassified_lines`.

## Branch it expects

The `-v` line formats are those of `feat/ask-real-attachments` (spec amendment `Proposed`, D10, D14).
A build without them fails every cell as `rejected:delivery`, which is the intended behaviour
(protocol C6). See `PROTOCOL-GAPS-2.md` for open points.
