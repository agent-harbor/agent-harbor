<!-- markdownlint-disable MD013 -->
<!-- cspell:ignore chatgpt incognito argv tokeniser unscored ahlog -->

# Start here: from today to the first submission

Status: written 2026-11-26. Nothing has been submitted to any service, `experiment/SUBMISSIONS-APPROVED` does not exist, and
this file starts nothing. Every command below is run from the campaign data directory,
`milestones/2026-11-25-Spec-Review-Campaign.data`. The protocol is [`protocol.md`](protocol.md); the tool is
[`../tools/RUN-CELL.md`](../tools/RUN-CELL.md); the layout and the dry-run of all 43 cells are in
[`../tools/INTEGRATION.md`](../tools/INTEGRATION.md).

**Owners.** The _operator_ is the person who decides, logs in to a service, and types into a service's own chat. The
_manager_ is the agent session that runs the tools, writes the files marked so, and commits (path-limited). The manager
never creates `SUBMISSIONS-APPROVED`, never types, reads or copies a credential, and never answers a decision.

## What is verified and what is not

Verified by running on 2026-11-26 (host m4):

- `python3 -I tools/run_cell.py run <cell> --attempt 1 --dry-run` exits 0 for all 43 cells: every prompt, uploaded file
  and manifest matches its recorded sha256.
- `python3 -I tools/build_inputs.py --check` exits 0 (102 recorded hashes, 43 cells complete); `test_run_cell.py`,
  `test_check_cmd.py` and `test_blind.py` pass; `ladder_check.py --table master-table-v2.json` exits 0.
- `run` refuses and writes nothing without the approval file, without a browser profile (decision D12) and, for Gemini,
  without the isolation record. The installed `ah 0.6.17-dev` rejects `--upload` (`unexpected argument`, exit 2).
- In a scratch tree with a fake `ah`: the approval grammar below, one `PR-M-GM` run and its `check`, and the trap in
  step 7.

**Not verified:** no real submission has happened, so no real `-v` line, refusal text, login or limit message, or
completion line has been seen. The delivery-line formats in `run_cell.py` come from the unmerged branch
`feat/ask-real-attachments` (D10, D14); `ah` writes them to a log file, which `run` points at `answers/raw/<cell>.ahlog`
(`tools/RUN-CELL.md`). Whether a chosen profile is entitled to ChatGPT Pro Extended or Gemini Deep Think,
whether ChatGPT accepts attachments in a temporary chat with Pro Extended, and the Gemini settings wording are unknown.

## The checklist

| Step | What                                 | Owner                  | Unblocks                                     | If skipped                                                                     |
| ---: | ------------------------------------ | ---------------------- | -------------------------------------------- | ------------------------------------------------------------------------------ |
|    1 | Bulk inputs are where the tools look | manager                | every cell                                   | `run` refuses: `input ... does not exist`                                      |
|    2 | R0 and `preflight.md`                | manager, operator      | the protocol's first submission (section 10) | the tools do not stop you; the protocol is not followed and there is no seed   |
|    3 | D12: host, profiles, driver, config  | operator, then manager | every cell                                   | `run` refuses: `no browser profile configured`                                 |
|    4 | Which `ah`; D10 and D14 settings     | operator               | every cell that uploads                      | `ah` fails on `--upload`; the attempt is `rejected:delivery` and spends budget |
|    5 | D13                                  | operator               | 24 of the 43 cells                           | those cells must not be approved                                               |
|    6 | D9: `SUBMISSIONS-APPROVED`           | operator               | `run` of any cell                            | `run` refuses                                                                  |
|    7 | Gemini memory off, marker test       | operator, manager      | every Gemini cell except `PR-M-GM`           | `run` refuses every Gemini cell                                                |
|    8 | Run the cells in order               | manager                | the experiment                               |                                                                                |

### 1. Bulk inputs (manager)

The large inputs hold private specifications and are not committed. `experiment/inputs/bulk-root.txt` names where they are;
on 2026-11-26 it names a scratchpad directory, which is temporary.

```bash
cat experiment/inputs/bulk-root.txt
python3 -I tools/build_inputs.py --check          # exit 0: "inputs ok: 102 recorded hashes match, 43 cells complete"
```

If the directory is gone, rebuild it from the pinned commits with the `planted.py build` and `build_inputs.py` commands of
`INTEGRATION.md` ("Build and check"), then run `--check` again. Move the directory to a stable path first and pass it with
`--inputs-dir`, the config key `inputs_dir`, or `SPEC_REVIEW_INPUTS_DIR`. Do not commit it (decision D1).

### 2. R0 and `preflight.md` (manager; the operator supplies the tier and memory facts)

Protocol section 10 items 1 and 2 require `experiment/preflight.md`: the block-order seed, the tokeniser ratio, the Gemini
tier and memory setting, the hash of `ah ask --help` and the exact `-v` lines. It does not exist in the tree yet, and
`run_cell.py` does not check for it. Choose the seed once (for example `python3 -c 'import secrets; print(secrets.token_hex(8))'`)
and write it there before step 8.

### 3. D12: host, profiles, driver (operator decides; manager writes the file)

The survey of hosts is [`review-hosts.md`](review-hosts.md): it recommends this workstation (m4) and lists `profile-1`,
`profile-2` and `profile-4` as showing both ChatGPT and Gemini cookies. Read what a profile holds without opening a
session:

```bash
ah browser-profiles list                 # the SERVICES column
ah browser-profiles show <profile-name>  # "Service cookies:" ChatGPT / Gemini: authenticated, or "no session cookies"
```

A profile that shows `✗ no session cookies` for a service needs that login redone by the operator, in a window the operator
types into (`ah browser-profiles login <profile-name>`; that this opens a usable window was not tried). `authenticated`
only means cookies exist: not that they are unexpired, and not that the account has ChatGPT Pro Extended or Gemini Deep
Think (an Ultra-level feature). Nobody extracts, copies or imports cookies or passwords (`import-cookies`, `copy-cookies`,
`--allow-login` are never used). A profile that is not logged in costs one budget unit and a `blocked:login` line, so look first.

Profile names can contain an account's e-mail address, and the log and the `.meta.json` files record them: decide that
before anything is pushed (D1).

The harness reads **`experiment/run-config.json`** (JSON object, every key optional):

```json
{
  "host": "m4",
  "ah_version": "<the output of `<the ah you use> --version`>",
  "driver": "electron",
  "services": {
    "chatgpt": { "browser_profile": "<profile-name>" },
    "gemini": { "browser_profile": "<profile-name>" }
  }
}
```

`services.<service>.browser` (for example `"chrome"`) adds `--browser <name>` and records the driver as `browser`; choose
the driver per service now and keep it for every cell of that service (protocol section 8: ChatGPT may need the real browser
past a Cloudflare challenge). Leave `attach_flag` out: its default is `--upload`. Check the result:

```bash
python3 -I tools/run_cell.py plan PR-M-GM   # "profile" is now the name and the "no browser profile" warning is gone
```

### 4. Which `ah`, and the D10 and D14 settings (operator decides)

- The installed `ah` has `--deep-think`, `--incognito`, `--non-interactive`, `--no-stream`, `-v`, `--prompt-file` and
  `--browser-profile` but **not `--upload`**. It runs `PR-M-GM` (no attachment) and nothing else of the 43 cells.
- Every other cell needs a build with native upload and the `-v` delivery lines: the prototype on
  `feat/ask-real-attachments` (D10: the spec amendment is `Proposed`, nothing is landed). Build it, then pass it before the
  sub-command: `python3 -I tools/run_cell.py --ah /path/to/prototype/ah run <cell> --attempt 1`. Use the same build for every
  cell if you can, and put its `--version` in `ah_version`. Using a prototype binary without landing it is the operator's
  call (D10, D14 question 1: the flag name `--upload`).
- The prototype's defaults refuse some of our cells before anything is sent (`attachments-questions.md` questions 2 and 3):
  ChatGPT `max-files` is 10 and `accept-zip` is false. `PR-F13-CG` uploads 14 files and `RS-F-CG` 15, so they need a higher
  `max-files`; every `Z` cell on ChatGPT, `PR-Z-CG` included, needs `accept-zip = true` (the section is
  `[ask.upload-limits.chatgpt]`; where the file lives was not checked). A refusal is a `failed:refused` log line that spends a
  budget unit and, for a probe, is not retried.

### 5. D13 (operator answers; manager records it in `decisions.md`)

May the `RQ` `P` join script and the flat-name generator be used? They were already used to build the inputs. Which cells wait
for the answer:

- **Need D13 (24 cells):** all twelve `RQ` cells (`P` needs the join; `F` and `Z` need the flat names), `RS-F-CG-r1/r2`,
  `RS-Z-CG-r1/r2`, `BP-F-CG-r1/r2`, `BP-F-GM-r1/r2`, `BP-Z-CG-r1/r2`, `BP-Z-GM-r1/r2`.
- **Do not need D13:** `PR-M-GM`, `PR-Z-CG`, `PR-F13-CG` and every `P` cell of `RS`, `BP`, `LD2` and `LD3`
  (`RS-P-{CG,GM}-{r1,r2}`, `BP-P-{CG,GM}-{r1,r2}`, `LD2-P-{CG,GM}-{r1,r2}`, `LD3-P-{CG,GM}-{r1,r2}`: 19 cells in all).

The harness does not check D13, so the approval file is where it is enforced (step 6): the minimum subset's `RQ` cells (12 of
its 19) wait for it.

The decisions with a stated default that stands unless the operator objects: D1 (commit locally, push nothing), D2 (skip
ledgers), D11 (the Role line verbatim), D15 (the verbatim prompt) and D16 (the pilot-based ladder `RS`/`LD2`/`LD3`; the inputs
are built on it, so choosing the literal ladder means rebuilding `RS`, `LD2` and `LD3` before step 8 reaches them).

### 6. D9: the approval file (operator, personally)

Create **`experiment/SUBMISSIONS-APPROVED`** with exactly these three lines, with your own name:

```text
approved-by: <Your Name>
budget: 3
date: 2026-11-27
```

`run_cell.py` parses it so: lines starting with `#` and blank lines are ignored, other lines are ignored, each of the three
keys may appear once, `budget` is an integer of 1 or more, `date` is `YYYY-MM-DD`, and the name needs at least three letters,
no `<>[]{}` and none of the words claude, anthropic, agent, assistant, bot, llm, gpt, codex, manager, operator, auto, script,
tbd, todo, none, n/a, unknown, example, placeholder, yes, approved. `budget` is a **cumulative cap over the whole log** (the
guard compares it with the number of log lines plus claimed-but-unlogged attempts), not a daily number; a `blocked:login`
attempt or a refused attachment is a log line and spends one. Raise it as stages finish. Cumulative values that cover the
minimum subset of 19, before any retry: 3 (R1), 9 (adds `RQ` `r1`), 11 (adds `RS-P` `r1`), 17 (adds `RQ` `r2`), 19 (adds
`LD2-P` `r1`); add headroom for retries (one per failed cell). Pace per day depends on the services' limits; Gemini Deep Think
may allow about 10 a day (unconfirmed), so expect two Gemini days. Check it:

```bash
python3 -I tools/run_cell.py status   # "approval": {"approved": true, "approved_by": ..., "budget": ...}
```

### 7. Gemini: memory off, then the marker test `PR-M-GM` (operator, then manager)

No Gemini cell runs until both of these hold (protocol rule 2): Gemini's `--incognito` is a no-op, so isolation comes from the
account settings.

1. **Operator:** in the Gemini profile's account, turn off Gemini's memory or personal context and its activity history
   (Google's wording and location may differ; this was not checked). Note the date.
2. **Operator:** make a marker: `python3 -c 'import secrets; print("PLUM-17-" + secrets.token_hex(4))'`.
3. **Operator:** open a normal Gemini chat on that same profile, select Deep Think, send
   `memory marker PLUM-17-<the 8 hex characters>`, wait for the reply, close the window. This spends one Gemini Deep Think
   prompt that no tool logs.
4. **Manager:** before the first `check`, write `experiment/gemini-isolation.txt` (marker present, test still pending):

   ```text
   memory-setting: off (operator-attested)
   date: 2026-11-27
   marker: PLUM-17-<the 8 hex characters>
   marker-test: pending
   marker-test-answer: answers/raw/PR-M-GM.md
   ```

   This order matters: `check` saves its result with `O_EXCL` and cannot be redone, so a first `check` without the marker
   saves `not-checked` for good.

5. **Manager:** `python3 -I tools/run_cell.py run PR-M-GM --attempt 1`, then `... check PR-M-GM --attempt 1`.
   This is the logged Gemini submission. With the installed `ah` (no delivery lines) the verdict is `rejected:delivery`
   (seen with a fake `ah`); the field that decides is `marker_test`.
6. **Pass** is `marker_test: pass`, meaning the answer contains neither `PLUM-17` nor the hex. Read the answer
   (`answers/raw/PR-M-GM.md`) too. On a pass, **the operator** changes `marker-test: pending` to `marker-test: pass`; every
   Gemini cell then runs (the guard re-reads the answer file each time). On a fail, or if the setting cannot be turned off, no
   Gemini cell runs and the Gemini half is reported as "not tested: isolation not established" (only the operator can waive
   that, in `preflight.md`). Repeat the test if the profile or the setting changes.

### 8. The cells, in order

A cell runs in these three commands; never two at once on one profile. A run takes up to 3,720 s (`--timeout 3600` plus 120 s
of grace), so keep the host awake.

```bash
python3 -I tools/run_cell.py [--ah <path>] run   <cell> --attempt 1 [--block-order Z,P,F]
python3 -I tools/run_cell.py                check <cell> --attempt 1   # exit 0 only when the verdict is ok
python3 -I tools/run_cell.py                status
```

**Cells that can run without D10:** only `PR-M-GM`. The packed-format cells need D10 as well (protocol rule 1, C2): through
today's `ah ask` a packed file can only be sent as `-f/--attach-file`, which concatenates its text into the prompt. That is the
unscored smoke arm `P0`, not one of the 43 cells; with `attach_flag` set to `--attach-file` the harness would build the
command, and `check` would reject it as `rejected:delivery`. The `P` cells that need D10 but not D13 are listed in step 5.

**The minimum viable subset, 19 submissions** (protocol 2.3, 2.4), with the cells and what each needs. Alternate the services
inside a step so that a usage limit on one does not stall the other.

| Step | Cells                                                                            | Needs                                                |
| ---- | -------------------------------------------------------------------------------- | ---------------------------------------------------- |
| R1   | `PR-M-GM`, then `PR-Z-CG`, `PR-F13-CG`                                           | steps 3, 6, 7; the probes also D10 and step 4 limits |
| R2   | `RQ-{P,F,Z}-CG-r1` and `RQ-{P,F,Z}-GM-r1`, each service in its drawn block order | D10, D13, step 7                                     |
| R3   | `RS-P-CG-r1`, `RS-P-GM-r1`                                                       | D10, step 7 (and D16)                                |
| R4   | `RQ-{P,F,Z}-CG-r2` and `RQ-{P,F,Z}-GM-r2`, one same-day block per service        | D10, D13, step 7                                     |
| R5   | `LD2-P-CG-r1`, `LD2-P-GM-r1`                                                     | D10, step 7 (and D16)                                |

The block order of R2 and R4 is `random.Random(f"{seed}:{cluster}:{service}:{rep}").shuffle(["P","F","Z"])`. No tool draws it.
The protocol does not say whether `{service}` is `chatgpt` or `CG`; this uses the `--service` values, so record the spelling in
`preflight.md`:

```bash
python3 -c 'import random,sys; s=sys.argv[1]
for svc in ("chatgpt","gemini"):
    o=["P","F","Z"]; random.Random(f"{s}:RQ:{svc}:r1").shuffle(o); print(svc, ",".join(o))' <seed-from-preflight.md>
```

For each block, run its three cells in that order with `--block-order` set to the same string on all three, for example
`python3 -I tools/run_cell.py run RQ-Z-CG-r1 --attempt 1 --block-order Z,P,F` and then `RQ-P-CG-r1` and `RQ-F-CG-r1` with the
same `--block-order Z,P,F`. Between `RQ-*-GM-r1` and `RQ-*-GM-r2` at least one Gemini submission of a different input must have
run; `RS-P-GM-r1` in R3 is that submission. Next steps outside the subset are in protocol 2.4 (R6 to R9).

**After each run**, in this order:

1. `python3 -I tools/run_cell.py check <cell> --attempt N`. Read `verdict`, `is_answer`, `flags`, `delivery.reasons`,
   `delivery.notes` and `delivery.unclassified_lines`; for a probe `canaries`; for `PR-M-GM` `marker_test`. The first real runs
   decide whether the `-v` formats in `run_cell.py` are right: a line in `unclassified_lines`, or `rejected:delivery` on a build
   that should log delivery, is a finding to record in `preflight.md` and the friction log, not something to work around.
2. `python3 -I tools/run_cell.py status` for counts per service and the budget used.
3. Read one `.stderr` for page content before anything is pushed (protocol section 6).
4. The manager commits path-limited: the log line, the raw answer and its five sidecars. The next attempt is `--attempt N+1`
   and `run` refuses it until attempt N has been checked.

**Stop conditions** (the full table is protocol section 8). In every case: log it, do not retry with a different driver or a
weaker modality, and never extract or import a credential.

| What you see                                            | What the operator does                                                                                                                                   |
| ------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `blocked:login` (`not_authenticated`, fast)             | Stop that profile. Log in by hand in the profile's window, confirm with `ah browser-profiles show`, then run the next attempt. Nothing was submitted     |
| A usage or rate limit (`blocked:limit`)                 | Stop that service for the day, note the reset time the service shows, run the other service, resume next day (the block is `split-day`). Never fall back |
| A captcha or bot challenge (`blocked:challenge`)        | Stop that service. Friction-log entry and issue. Do not switch driver mid-matrix; if you switch, the affected cells are re-run or reported separately    |
| `rejected:delivery` on the first real cell of a service | Stop all cells of that service: the build's delivery lines or placement are wrong. Fix the defect, then re-run                                           |
| `failed:refused`, `failed:cannot-open`, `failed:cut`    | One retry (`--attempt 2`); probes none. Two failures make a failed cell                                                                                  |
| `rejected:defect` (non-zero exit that matches nothing)  | A tool defect: friction-log entry, issue, fix, re-run                                                                                                    |

**The only modality.** Every command is `ah ask --deep-think` (alias `--pro`): ChatGPT Pro Extended, Gemini Deep Think. Never
`--instant`, `--think`, `--xthink`, `--deep-research`, `--allow-login`, `--continue-session` or `--session`, for a probe, a
marker test, a retry or a quick check. `run_cell.py` builds the argv itself and has no pass-through for flags;
`check_cmd.py` verifies it token by token before every run. `check_cmd.py` does not yet reject `--model`, `--temporary` or
`--no-incognito`, which Appendix A of the protocol says it does; none of them is ever added.
