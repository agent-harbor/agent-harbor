<!-- cspell:ignore openbmb minicpm scorings gradings -->

# Call brief writer (VUC-C1)

The Manager's call brief, from `specs/Voice-Channel.md`, "The Prepared Call"
and "The call brief": before a call is offered, the caller writes a brief
that both layers of the call get. The thinking assistant gets the whole brief
as its first prompt. The talker gets a summary of it as a conversation item,
which must fit its context (about 4000 tokens for MiniCPM-o 4.5 on a 24 GB
GPU). This directory holds the brief template, the writer and the
measurement `vuc_c1_brief_coverage`.

## Why a directory of its own

The brief is not part of `../brain/`. The brain is one warm agent session
behind an HTTP endpoint (`brain.py`), and the conductor is the call's live
loop. The brief is written before either starts, by the caller, and is
consumed by both: VUC-C2 gives it to the brain as its first prompt, and
VUC-C3 gives its summary to the talker. Putting it in `brain/` would make the
talker side depend on the brain prototype. It also needs its own small
environment (the talker's tokenizer), which neither the brain nor the
conductor has.

## Files

- `template.py`: the template. A `Brief` holds the sections; `validate()`
  refuses a brief that breaks the template; `render()` writes the Markdown;
  `check_markdown()` checks a Markdown brief without its `Brief`. The
  sections are Situation; Why now, for urgent calls only, with a reason from
  the spec's closed list and the cost of waiting; Questions, each with
  options and a recommendation; Expected questions (optional, VUC-C9), each
  with a short answer from the Facts or "Not known."; Facts, grouped as the
  spec lists them; and Not known.
- `writer.py`: the writer. The model fills the template's fields as JSON
  (constrained by a JSON schema), and `render()` writes the Markdown, so
  every brief has the template's sections. Why now is requested and kept only
  for an urgent call, with the situation's own reason. The talker summary is
  written from the brief alone and counted with the talker's tokenizer. If it
  is over 4000 tokens, the writer asks again for a shorter one, at most twice.
  A summary still over the limit is reported, never cut. Prompts are in
  `prompts/writer_*.txt`.
- `llm.py`: the model. It uses the PoC's fleet endpoint, the live responder's
  `gpu-server-001` preset (`../brain/responder.py`): llama.cpp,
  Qwen3.6-35B-A3B. No API key, so nothing reads a Keychain item or an agent
  login. The other LLM path in the PoC is the brain's Claude Code session,
  which uses the agent's own login. This measurement does not use it.
  Settings: temperature 0, seed 1234, thinking off.
- `tokens.py`: the talker's tokenizer. It downloads only MiniCPM-o 4.5's
  `tokenizer.json` (11 MB, at the revision `../talker/minicpm.py` pins, with
  its sha256 checked) into `~/vuc-work.noindex/c1/tokenizer/`, or into
  `BRIEF_TOKENIZER_DIR`. It counts the item text exactly as the talker
  prefills a system item: `(System note: …)`.
- `coverage.py`: the measurement. `check_coverage.py` recomputes the score
  from its export, using only the standard library.
- `preregistration/`: the situations, questions and keys, and the judging
  method (`judging.md`). They were committed before the code and before any
  run. The reader and grader prompts are in `prompts/`.
- `delegation.py`, `check_c9_results.py`, `c9_export.py`: VUC-C9 (below).
- `tests/`: the template, the writer (with a scripted model) and the
  checker. Each test module writes `tests/logs/<module>.log`.

## Running

```bash
./run.sh write preregistration/situations.json S04    # one brief and its talker summary
./run.sh coverage --export results/2026-11-22-gpu-server-001-brief-coverage
python3 check_coverage.py results/2026-11-22-gpu-server-001-brief-coverage.json
./run.sh recount results/2026-11-22-gpu-server-001-brief-coverage.json
./run.sh pytest tests/test_template.py                # one suite at a time
```

`run.sh` enters the prototypes' shell for `uv` (`../dev-shell.sh`). If the
shell is already loaded, or `uv` is on `PATH`, you can also run the scripts
with the venv's Python, `~/.cache/agent-harbor/voice-poc/brief/venv/bin/python`.
The measurement has no audio.

## The measurement: vuc_c1_brief_coverage

The method was fixed before the run, in
[`preregistration/judging.md`](preregistration/judging.md). There are 12
scripted situations (3 urgent) with 5 questions each. The writer sees only
the situation's record. A reader sees only the brief and answers each
question, or says `NOT IN BRIEF`. A grader compares each answer with the key,
and an exact check confirms the identifiers and figures the key requires. A
question counts as answered when both pass.

The threshold was approved 2026-11-22 by Zahary Karadjov. At least 48 of the
60 questions must be answerable from the brief alone (80 %), and the talker
summary must be within 4000 tokens in 12 of 12 situations.

The results are in [`results/`](results/).

## VUC-C9: Expected questions and the delegation contract

VUC-C9 has two parts, pre-registered before either ran:

- **Part A**, [`preregistration/run3.md`](preregistration/run3.md): run 3 of
  the coverage measurement, with briefs that have Expected questions, the
  same 60 questions and run 2's grader. `coverage.py --run 3` writes it.
- **Part B**, [`preregistration/c9_delegation.md`](preregistration/c9_delegation.md):
  18 spoken workspace questions to gpu-server-002's talker, with run 3's
  summary as the call brief item and the delegation contract in the
  instructions (`../conductor/talker_prompts.py`), judged on what the
  talker states. `delegation.py sessions` runs them (it holds the
  gpu-server-002 mutex and needs the talker to itself), and
  `delegation.py judge` lists and grades the claims on gpu-server-001.

`c9_export.py flags` lists what the hand check must read, and
`c9_export.py build` writes `results/<date>-c9-run3.{json,md}`.
`check_c9_results.py` recomputes both parts from that export and applies
the threshold: exit 0 PASS, 2 valid but FAIL, 1 not valid.

```bash
./run.sh coverage --run 3 --export ~/vuc-work.noindex/c9/c9-partA
python3 delegation.py sessions --part-a ~/vuc-work.noindex/c9/c9-partA.json --out ~/vuc-work.noindex/c9/c9-partB-sessions.json
python3 delegation.py judge --sessions ~/vuc-work.noindex/c9/c9-partB-sessions.json --out ~/vuc-work.noindex/c9/c9-partB.json
python3 check_c9_results.py results/2026-11-24-c9-run3.json
```
