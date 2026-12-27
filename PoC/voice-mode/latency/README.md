# Latency bench for the talker + brain conductor

<!-- cspell:ignore afconvert bargein deepdml nosmart utilisation memorystatus noloop minicpm mdworker utts minimised swapfile cpushares prereg -->

`bench.py` runs the conductor (`../conductor`) in file mode over a matrix of
named presets, `--repeat N` times each, keeps every run's JSON latency report
(`--report-json`, see `../conductor/README.md`) and writes a markdown
summary: median / p90 per stage, measured from the **true end of speech**
(file mode knows it exactly), plus the serial path from the end of speech to
the first audible reply, broken down by stage with each stage's share.

Nothing is played aloud and no microphone is opened: the utterances are
generated with `say -o` + `afconvert` and fed in real time, 20 ms frames.

```bash
./run.sh --list                                   # presets
./run.sh --preset baseline --repeat 5             # brain at http://127.0.0.1:8787
./run.sh --preset all --repeat 5 --brain none     # talker-only (brain presets skip the brain)
./run.sh --preset all --repeat 5 --stamp <stamp>  # resume: runs already accepted are skipped
./run.sh --preset all --repeat 5 --export results/<date>-<host>-<talker host>   # also write the results files
./run.sh --summarize [--stamp <stamp>] [--export STEM]  # rewrite the summary (and export) from saved runs
./run.sh --preset context --dry-run               # the conductor command lines only
./run.sh pytest                                   # the bench's tests (tests/)
./run.sh pytest tests/test_check_results.py        # only the given test files (paths relative to latency/)
python3 check_results.py results/<stem>.json      # check an export: every case × repeat, load, breakdown
python3 check_results.py results/<stem>.json --local --host-mode m1-mini --repeat 3   # a `local` preset export
./run.sh brain --repeat 3 --stamp <stamp> --export results/<date>-<host>-brain   # brain first useful event
python3 check_brain_results.py results/<date>-<host>-brain.json                  # check that export
python3 talker_cpushares_ab.py --export results/<date>-gpu2-talker-cpushares-ab --prereg-commit <sha>  # talker CPU-weight A/B (needs websockets)
python3 check_talker_ab_results.py results/<date>-gpu2-talker-cpushares-ab.json   # check that export
python3 talker_cpushares_ab.py --prereg PoC/voice-mode/latency/talker_first_delta_ab_prereg.json \
  --export results/<date>-gpu2-talker-first-delta-ab --prereg-commit <sha>   # the re-run with the first-delta fix and a high-load block
python3 check_talker_ab_results.py results/<date>-gpu2-talker-first-delta-ab.json # check that export
```

The talker CPU-weight A/B of 2026-11-26 is in
[results/2026-11-26-gpu2-talker-cpushares-ab.md](results/2026-11-26-gpu2-talker-cpushares-ab.md).
Its re-run against the talker whose first delta holds `first_chunk_secs`
after the trim (`../talker/README.md`, "The first delta after the trim") is
pre-registered in `talker_first_delta_ab_prereg.json`: the same prompts,
arms, order, metrics and bar, plus the first delta's audio length (reported)
and a block of arm B after waiting up to 30 minutes for load1 48, judged
separately.

Exit status: 0 when every case has an accepted run, 2 when another bench
holds this host's lock, 3 when the hosts stayed busy past `--idle-wait`
(default 900 s), 4 when a case was rejected `--attempts` times (default 4).
After 3 or 4, run the same command with the same `--stamp` to continue.

It reuses the conductor's environment (`../flake.nix` through `../dev-shell.sh`, the
conductor's venv). Results go to `~/.cache/agent-harbor/voice-poc/latency/`
(`results/runs/<stamp>-<preset>-<variant>-<utterance>-r<k>.{json,log,wav}`,
`results/summary.md`; rejected attempts under `results/runs/rejected/`).
Each run's JSON also records, before and after it, the conductor host's load
average and memory pressure and the talker host's load average, GPU
utilisation and GPU processes (ssh, read-only), the talker's client count,
and how far the conductor's real-time feeding fell behind (`feed_lag_max`).
Before each run the bench waits (up to 30 min) for the talker to answer, so
a talker redeploy pauses the bench instead of failing runs. The recordings
(`--output-wav`, about 1.5 MB a run) are deleted after each run unless
`--keep-wav`.

## Measurement validity

A latency number is kept only when nothing else competed for the machines
that produced it. `guard.py` enforces four rules.

**One bench per host.** The bench takes an exclusive `flock(2)` on
`~/.cache/agent-harbor/voice-poc/latency/bench.lock` and refuses to start
(exit 2, naming the holder's pid, host and command line) while another bench
holds it. The kernel drops the lock when its holder exits, however it exits.

**One client per talker.** The talker serves its connections one model job at
a time, so another client anywhere on the network (a bench on another host,
`talker/test_client.py --bench`, a live conductor) delays every stage. The
talker reports its client count (`GET /health`, `session.x_clients`,
`x.talker.clients`; `../talker/README.md`). The bench waits until the talker
has no client before a run, and rejects a run during which the conductor saw
more than one (`meta.talker_clients_max`). A talker that does not report it
never yields an accepted run.

**Idle hosts** (`guard.IdleThreshold`):

| Host                  | Condition                                                                  | Sampled                         |
| --------------------- | -------------------------------------------------------------------------- | ------------------------------- |
| conductor (Mac M4)    | 1-min load average ≤ 0.25 × logical CPUs (4.0 on Mac M4's 16)              | before and after the run        |
| conductor             | macOS memory pressure normal (`kern.memorystatus_vm_pressure_level` = 1)   | before and after                |
| conductor             | the conductor's real-time feeding fell behind by ≤ 0.1 s (`feed_lag_max`)  | during (the conductor measures) |
| talker (GPU server 2) | 1-min load average ≤ 1.0 × its CPUs (24): not oversubscribed               | before and after                |
| talker                | every GPU ≤ 10 % busy (`nvidia-smi`; talker and STT are idle between runs) | before                          |
| talker                | no client before the run; exactly one (the conductor) during it            | before; during                  |

Why these numbers. The conductor's own work (20 ms frame loop, Silero VAD,
Smart Turn's ONNX inference, the WebSocket) needs a core or two at once, and
Smart Turn's inference is the stage the 2026-11-02 Mac mini M1 runs showed most
sensitive to load. A load average of a quarter of the logical CPUs leaves
three quarters of Mac M4 (all 12 performance cores' worth) free, and the feed-lag
bound is the direct evidence that the conductor kept real time. The talker
runs at nice -20 and is GPU-bound, so its host only has to be not
oversubscribed; its GPUs must not be running someone else's job. The
1-minute average lags: a host that just became busy can still pass before a
run, which is why it is sampled again after.

**A clean talker.** A run that exhausts the talker's GPU memory (the
8000-token context cases do) leaves it short of memory, and a later run
then hits CUDA out-of-memory as well: the talker drops its model state
(`oom_recovery`), rebuilds the conversation (`replay`, 0.2–1.0 s) and answers
late. `guard.talker_recovery()` counts these `x.talker.timing` events over
the run's whole event log, and a run that saw one while none of its own
replies failed for lack of memory is rejected ("talker recovered from an
earlier run's GPU out-of-memory during the run"). Its rerun starts on the
talker that the rejected attempt just recovered. A run whose own reply ran
out of memory is kept: that OOM is the measurement.

A run outside the threshold is moved to `runs/rejected/` with the reasons in
its JSON (`bench.rejected`) and run again, up to `--attempts` times, after
waiting for idle (`--idle-wait`). The summary and the export use accepted
runs only; the export also lists every rejected attempt.
`check_results.py` re-checks every accepted run's recorded values against
the threshold, so an export cannot be loosened or edited into passing.
Resuming a session (`--stamp`) re-checks its accepted runs against the
current threshold too, so a run accepted before a condition existed is
rejected and run again; attempt numbers continue after the ones already in
`runs/rejected/`.

**Mac mini M1: everyday-use figures** (`--host-mode m1-mini`,
`guard.EverydayThreshold`; decided 2026-11-04 by Zahary Karadjov). The
operator moved the VMP-M3, M4, M5 and M6 (STT prompt) benches to Mac mini M1,
"where I plan to use the feature anyway", under its everyday load, with a
VMP-M2 baseline taken there for comparisons. In this mode:

- every run (every round, for the STT prompt bench) records Mac mini M1's load
  average, memory pressure, free memory and swap use before and after
  (`guard.host_load()`), and its feed lag, and the run must have been taken on
  Mac mini M1; no load limit applies: neither the 4.0 threshold nor a load
  control;
- only a run that fails outright is discarded (the conductor's exit, a
  timeout); the client-count, clean-talker and GPU-idle conditions above
  stay as they are, because they are not about Mac mini M1's load;
- GPU server 2's load (the talker and STT host) is recorded per run
  beside Mac mini M1's, with no limit either (the operator's answer to Q2,
  decided 2026-11-07 by Zahary Karadjov; before it, the 1.0 × CPUs limit
  was kept in this mode). `bench.py` exports a "Load per run" table with
  both hosts' 1-minute load for every accepted run, and the STT prompt
  bench's round table has GPU server 2's beside Mac mini M1's. The exports
  measured before the decision (VMP-M3, its baseline, the STT prompt rerun)
  record the earlier rule (`guard.SUPERSEDED_THRESHOLDS`): the checkers
  accept it as recorded, re-check the accepted runs against the current
  rule, and print a `NOTE` with the attempts that rule set aside only for
  GPU server 2's load (33: 15 in the baseline, 18 in VMP-M3; the other 11
  were for a talker still recovering from an out-of-memory, which the
  current rule rejects too). The operator accepted that they were run
  again, and the replacement of the STT prompt bench's first run (Q6,
  decided 2026-11-08 by Zahary Karadjov); the `NOTE` keeps the count as the
  record of what the earlier rule set aside;
- in a comparison (`check_results.py --baseline`) the leading silence must
  be shorter than the baseline's by its median over the cases and in a
  strict majority of them (`check_results.judge_shorter`; the operator's
  answer to Q4, decided 2026-11-08 by Zahary Karadjov), not in every case
  as on Mac M4: on Mac mini M1 the measure includes the loaded desktop's playback
  path. Each case that is not shorter is printed as an `OUTLIER` line with
  its baseline and current medians, and recorded with its cause in the
  section on the run; on Mac M4 every case must still be shorter;
- in the turn-end bench a disagreement between the two runs of a
  configuration counts only when a measured event-loop stall explains it
  (the operator's answer to Q1, decided 2026-11-07 by Zahary Karadjov;
  `turn_bench.explain_by_stall`, "Turn end on Mac mini M1" below); on Mac M4 the
  decisions must still be identical;
- configurations alternate within each run: `bench.py` and `turn_bench.py`
  interleave every configuration within each repeat, and the STT prompt
  bench puts the three conditions of each utterance back to back, the first
  one rotating (`stt_prompt_bench.alternating_plan`, checked from each
  request's `seq`);
- the bench stops rather than waits when Mac mini M1's memory pressure turns
  critical (`stop_reasons`): the desktop visibly suffers (`bench.py` and
  `turn_bench.py` exit 3, `stt_prompt_bench.py` exits 1 with the reason);
- the brain bench (`brain_bench.py --host-mode m1-mini`) runs each
  question's three variants back to back, the first one rotating by repeat
  (`brain_bench.plan`), and may start its Claude Code sessions on Mac mini M1,
  one at a time, each ended after its run (Q3, decided 2026-11-07 by
  Zahary Karadjov);
- the browser voice bench (`browser_bench.py --host-mode m1-mini`, VMP-M7;
  the operator's answer to Q15, decided 2026-11-16 by Zahary Karadjov:
  "accept the result as an everyday-load figure under the 2026-11-04
  Mac mini M1 mode, with the load recorded beside each run") makes a provider
  run a measurement judged by `guard.EverydayThreshold`: Mac mini M1's 1-minute
  load and memory pressure before and after every run, on Mac mini M1, no
  limit; the sign-in and isolation conditions are unchanged. It has no
  `--any-load` diagnostic in this mode, and its export's run table has each
  run's load and memory pressure before and after ("Browser voice" below);
- the bench's caches on Mac mini M1 are kept out of Spotlight (since
  2026-11-12): a checkout's caches go under `cache.noindex/` at its root
  (`CONDUCTOR_CACHE=<checkout>/cache.noindex/conductor`,
  `LATENCY_CACHE=<checkout>/cache.noindex/latency`; the conductor venv is
  about 2.5 GB). Spotlight skips a folder whose name ends in `.noindex`
  or starts with a dot (so the default caches, under `~/.cache`, are
  skipped too), but no longer honours an empty `.metadata_never_index`
  inside a folder on current macOS ([Eclectic Light, "Excluding folders
  and files from Time Machine, Spotlight, and iCloud Drive"](https://eclecticlight.co/2024/07/09/excluding-folders-and-files-from-time-machine-spotlight-and-icloud-drive/)).
  During the 2026-11-12 brain run, with the caches under the checkout
  elsewhere, Mac mini M1's load rose from 13.8 to 77–127 with up to 16
  `mdworker` processes, `mds` still at 70 % CPU afterwards: probably
  Spotlight indexing the new checkout, not confirmed. On macOS `run.sh`
  warns about a cache inside the checkout that no such folder covers, and
  the repository's `.gitignore` ignores `/cache.noindex/`;
- the checkers take the mode explicitly (`check_results.py`,
  `check_turn_results.py`, `check_stt_prompt_results.py`,
  `check_brain_results.py`, `check_browser_results.py --host-mode m1-mini`)
  and require the export to be Mac mini M1's and its markdown to say that these
  are everyday-use figures, not idle-host figures, and not comparable in
  absolute terms with the Mac M4 VMP-M2 baseline (`guard.EVERYDAY_LABEL`); a
  Mac mini M1 comparison needs a Mac mini M1 baseline.

The default stays Mac M4 and `guard.IdleThreshold` is unchanged
(`tests/test_host_modes.py` pins it, and every checker rejects a Mac mini M1
export in its default mode).

Status of the Mac mini M1 runs (2026-11-14): all measured. The turn-end bench: "Turn end on Mac mini M1" below; its check
passes under Q1. The Mac mini M1
VMP-M2 baseline and the VMP-M3 rerun, which alternate the two talker
deploys repeat by repeat (A/B), are complete (5 of 5 repeats each), and
the comparison's check passes under Q4 with one outlier recorded: "Talker
reply on Mac mini M1 (VMP-M3)" below. The STT prompt rerun: "STT prompt on
Mac mini M1" below. The VMP-M5 brain bench ran there on 2026-11-14, through
Agent Harbor's account selection, and its check passes ("Brain: first
useful event", "On Mac mini M1" below). Before that it could not run: driven
over ssh, Claude Code was not signed in there, and the first attempt from
a desktop-session tmux server, on 2026-11-12, was stopped by the account's
weekly usage limit (the same section has the history). The plan's VMP-M3,
M5 and M6 sections have the details.

## Talker connections during the 2026-11-02 runs

The talker's log on GPU server 2 (journald keeps the container's output:
`journalctl CONTAINER_NAME=voice-talker`, readable by the `systemd-journal`
group) shows every connection with its client address. From 10:27 to 11:38
UTC every connection came from Mac mini M1 (10.100.0.1), 18–47 per 10 minutes:

- **The bench itself, by design.** Every run starts a fresh conductor
  process, so every run is one WebSocket connection (a fresh conversation),
  at the bench's pace of a run every 13–30 s. That is the 26–30 per
  10 minutes. Each run was also preceded by a bare TCP connection
  (`listening()`, waiting for the talker), which the talker logged as
  "opening handshake failed" with a traceback, 153 times; the bench now asks
  `GET /health` instead.
- **A second, overlapping client.** `talker/test_client.py --bench` (commit
  vs incremental prefill: two connections held open, utterances of 1.3, 3.7
  and 10.9 s, each reply cancelled at its first audio) ran three times while
  the bench was running: 10:48:35–10:52:04, 11:00:46–11:05:31 and
  11:11:51–11:16:53 UTC, plus two short overlaps (10:38, 11:38). Its prefills
  queued with the bench's ("prefilled 4.20 s after its commit (1 jobs
  before)", first text 4.95 s), so the bench runs in those windows measured
  the queue, not the talker.
- The talker was also redeployed five times during the bench (10:27, 10:29,
  10:59, 11:00, 11:11 UTC).

Nothing else connected: no health checks (the deploy script reads the
container log, it does not connect) and nothing from other hosts. Since
then: the bench lock, the talker's client count, and the rejection of any run
that did not have the talker to itself (above).

## Utterances and presets

| Utterance   | Text                                                                                                             | Speech      |
| ----------- | ---------------------------------------------------------------------------------------------------------------- | ----------- |
| `smalltalk` | "How are you doing today?"                                                                                       | 1.3 s       |
| `question`  | "Which branch is the platform repo on?"                                                                          | 2.0 s       |
| `long`      | "I would like you to look at the conductor in the voice mode prototype, find the place…"                         | 11 s        |
| `bargein`   | "Tell me a long story about a lighthouse keeper." then, 2 s into the reply, "Never mind, tell me a joke please." | 2.4 + 2.3 s |

| Preset                | Variants                                                         | Utterances                |
| --------------------- | ---------------------------------------------------------------- | ------------------------- |
| `baseline`            | gpu talker, commit prefill, VAD 0.2 s + Smart Turn, brain on     | all four                  |
| `vad`                 | VAD stop 0.2 / 0.4 s × Smart Turn on / off                       | smalltalk, question       |
| `partials`            | STT partials every 0 / 0.5 / 1.0 s                               | question, long            |
| `brain-early`         | partials 0.5 s, the stable partial to the brain early or not     | question                  |
| `context`             | ~0 / 500 / 2000 / 8000 tokens of screen text in the instructions | question                  |
| `context-update`      | ~500 / 2000 / 8000 tokens inserted mid-session as a system item  | question                  |
| `incremental`         | commit, incremental, incremental + partials 0.5 s                | smalltalk, question, long |
| `incremental-context` | commit / incremental × 2000 / 8000 tokens of context             | question                  |
| `local`               | the talker on this Mac (skipped when nothing listens on :8770)   | smalltalk, question, long |

The gpu path is the talker at `ws://gpu-server-002.home.arpa:8770`
(MiniCPM-o 4.5) and STT at `http://gpu-server-002.home.arpa:8771`
(`deepdml/faster-whisper-large-v3-turbo-ct2`). Screen text is a code file
(the conductor's own source), a terminal session and the repository's file
list, cut to ~4 characters per token. Prefill support is detected by
connecting with `x_prefill: incremental` and checking the echo in
`session.updated`; incremental presets are skipped when the talker does not
echo it.

## Measured on an idle conductor host (Mac M4, 2026-11-02)

200 accepted runs (every gpu preset × 5 repeats; `local` skipped: no talker
on Mac M4), conductor on Mac M4 (16 logical CPUs), talker and STT on GPU server 2,
18:27–21:02 local time (15 runs rerun 21:35–21:41, below), `--brain none` (the brain is VMP-M5's subject;
`baseline` and `brain-early` ran talker-only, so their brain columns are
empty). Full tables and every run:
[results/2026-11-02-m4-gpu-server-002.md](results/2026-11-02-m4-gpu-server-002.md)
and its `.json` (`python3 check_results.py results/2026-11-02-m4-gpu-server-002.json`).

**Load during the accepted runs.** Mac M4: 1-min load average 2.96–3.98 before
and after each run (median 3.67; threshold 4.0), memory pressure normal,
78–81 % free; conductor feed lag ≤ 0.031 s. GPU server 2: load 0.4–22.2
on 24 CPUs (median 4.6; its CI runners), both GPUs 0 % busy before every
run, the talker had exactly one client in every run. 61 attempts were
rejected and run again: 46 for Mac M4's load after the run (it sat just under
4.0 all evening), 1 of them also for GPU server 2's, and 15 because the
talker was still recovering from an 8000-token run's out-of-memory; the bench paused about 20 minutes
while GPU server 2's load was 34–38.

### End of speech → first audible reply, per stage

Median seconds from the **true end of speech** (commit prefill, VAD 0.2 s +
Smart Turn, unless named):

| Step                                              | question | smalltalk | long     | barge-in reply | question, incremental | smalltalk, incremental | long, incremental |
| ------------------------------------------------- | -------- | --------- | -------- | -------------- | --------------------- | ---------------------- | ----------------- |
| true end → VAD pause                              | 0.22     | 0.18      | 0.20     | 0.30           | 0.22                  | 0.18                   | 0.20              |
| VAD pause → turn complete (Smart Turn, on Mac M4) | 0.04     | 0.04      | 0.03     | 0.03           | 0.04                  | 0.04                   | 0.03              |
| turn complete → commit sent                       | 0.00     | 0.00      | 0.00     | 0.00           | 0.00                  | 0.00                   | 0.00              |
| commit sent → `committed`                         | 0.01     | 0.01      | 0.00     | 0.01           | 0.01                  | 0.01                   | 0.00              |
| `committed` → `response.created`                  | 0.00     | 0.00      | 0.00     | 0.00           | 0.00                  | 0.00                   | 0.00              |
| `response.created` → first audible audio received | 0.79     | 0.86      | 0.98     | 0.76           | 0.63                  | 0.68                   | 0.74              |
| received → audible in playback (leading silence)  | 0.17     | 0.42      | 0.28     | 0.31           | 0.38                  | 0.32                   | 0.31              |
| **end of speech → first audible reply** (median)  | **1.30** | **1.48**  | **1.52** | **1.42**       | **1.36**              | **1.22**               | **1.38**          |

(The first four columns are `baseline`, the last three `incremental`'s
incremental variant. A step is the median of that step, so the steps need
not add up exactly to the end-to-end median.)

- **The talker is now almost the whole wait.** From the end of speech, the
  VAD's stop window (0.18–0.30 s) and Smart Turn (0.03–0.04 s) take
  0.2–0.3 s; the talker's first audible audio takes 0.6–1.0 s, plus
  0.2–0.4 s of leading silence in the reply (VMP-M3). On the loaded Mac mini M1
  Smart Turn alone took 0.4–0.9 s: that was the Mac's load, not Smart Turn.
- `committed` and `response.created` arrive within 0.01 s: they are
  acknowledgements, sent before any model work.
- The barge-in: the talker stops 0.32 s (p90 0.33) after the user starts
  speaking over it.
- Smart Turn split the long request at its commas in all 35 runs that used
  it; the reply measured is the one to the last turn.

### Comparisons

| Comparison                                   | Variant                      | end → audible (median s) | Notes                                                                                               |
| -------------------------------------------- | ---------------------------- | ------------------------ | --------------------------------------------------------------------------------------------------- |
| prefill (smalltalk / question / long)        | commit                       | 1.50 / 1.38 / 1.54       | `commit_prefill` 0.28–0.35 s inside the talker                                                      |
|                                              | incremental                  | 1.22 / 1.36 / 1.38       | `commit_prefill` 0.04–0.05 s; `prefill_chunk` 0.04 s per second of audio while the user speaks      |
|                                              | incremental + partials 0.5 s | 1.32 / 1.32 / 1.32       | partials do not slow the talker (another server)                                                    |
| STT partials (question / long)               | off                          | 1.56 / 1.36              | final STT 0.51 / 0.54 s after the end                                                               |
|                                              | every 0.5 s                  | 1.34 / 1.50              | a partial equal to the final text 0.04 / 0.18 s after the end of speech; each partial 0.23–0.25 s   |
|                                              | every 1.0 s                  | 1.46 / 1.40              | long: equal partial at 0.10 s; question: the last partial starts before the end and never covers it |
| context in the instructions (question)       | 0 tokens                     | 1.34                     | `context_prefill` 0.14 s, `first_audio` 0.78 s                                                      |
|                                              | ~500                         | 1.62                     | `context_prefill` 0.30 s, `first_audio` 0.97 s                                                      |
|                                              | ~2000                        | 2.24                     | `context_prefill` 0.74 s, `first_audio` 1.59 s                                                      |
|                                              | ~8000                        | –                        | CUDA out of memory in 5 of 5 (also with incremental prefill: 1 of 5 answered, 2.48 s)               |
| context, incremental prefill (question)      | ~2000                        | 1.42                     | commit prefill 2.24: the context's prefill no longer waits for the commit                           |
| context as a mid-session item (question)     | ~500 / ~2000                 | 1.50 / 1.50              | `first_audio` 0.78 / 0.88 s                                                                         |
|                                              | ~8000                        | –                        | CUDA out of memory in 5 of 5                                                                        |
| VAD stop × Smart Turn (question / smalltalk) | 0.2 s, no Smart Turn         | 1.42 / 1.52              | turn complete 0.22 / 0.18 s                                                                         |
|                                              | 0.2 s + Smart Turn           | 1.44 / 1.44              | turn complete 0.26 / 0.22 s                                                                         |
|                                              | 0.4 s, no Smart Turn         | 1.70 / 1.72              | turn complete 0.40 / 0.38 s                                                                         |
|                                              | 0.4 s + Smart Turn           | 1.70 / 1.84              | turn complete 0.44 / 0.42 s                                                                         |

- **Incremental prefill** saves the commit prefill (0.25–0.30 s) and now
  shows end to end: −0.28 s for small talk, −0.16 s for the long request,
  −0.02 s for the question (its commit runs varied most). Inside the talker,
  `first_audio` (response.create → first audio) drops from 0.88–1.20 s to
  0.62–0.70 s.
- **STT partials** at 0.5 s give the brain the final words 0.04–0.18 s after
  the end of speech, about 0.35–0.5 s before the final transcription.
  They do not change the talker's path (differences here are within the
  run-to-run spread of ~0.2 s).
- **Context** in the instructions costs about 0.4 s per 1000 tokens on the
  first turn; 8000 tokens does not fit beside MiniCPM-o on the 24 GB card
  (VMP-M6a: the limit is about 4000, "Context limit" below).
- **VAD and Smart Turn.** On an idle host Smart Turn adds only 0.04 s, so the
  VAD stop window is the whole turn-detection cost: 0.4 s costs ~0.2–0.3 s
  more than 0.2 s. VMP-M4 measures false cut-offs, which `say` speech does
  not exercise.
- **OOM fallout, removed.** The 8000-token runs exhaust GPU memory (20 of
  their 20 runs had a reply fail with CUDA OOM; 1 still answered): that is
  the finding. They also left the talker short of memory, and 15 later runs
  in the round-robin hit OOM themselves, recovered and replayed their
  conversation first (`oom_recovery`, `replay` 0.2–1.0 s): 3 of 5 `baseline`
  small-talk runs, 4 of 5 incremental small-talk commit runs, 4 of 5 `upd500`,
  1 of 5 `upd2000` and 3 of 5 `incremental-ctx2000` runs. The bench now
  rejects such runs ("Measurement validity", a clean talker); those 15 were
  run again (same session stamp, 21:35–21:41, on the talker redeployed at
  21:24 with the `cancel_received` mark, which touches only cancelled replies) and their medians fell by
  0.16–0.96 s (small talk 1.80 → 1.48, incremental small-talk commit
  1.74 → 1.50, `upd500` 1.98 → 1.50, `upd2000` 1.66 → 1.50,
  `incremental-ctx2000` 2.38 → 1.42). The reruns found GPU server 2 at load
  1.0–1.8 (the original runs: median 5.4), well inside the threshold either way.

## Measured on the loaded Mac mini M1 (2026-11-02)

200 runs (5 repeats of every preset; `local` skipped: no local talker),
M1 Pro conductor, GPU server 2 talker and STT, brain = Claude Code over
ACP (`../brain`). Full tables:
[results/2026-11-02-m1pro-gpu-server-002.md](results/2026-11-02-m1pro-gpu-server-002.md).

**Caveats.** The Mac was badly overloaded by other sessions throughout: load
average 14–316 on 10 cores (median 138), 19–30 % memory free. The
conductor's real-time feeding fell behind by up to 4.5 s in some runs
(median 0.2–2 s per group), which inflates every Mac-side stage (VAD, Smart
Turn) and their variance; the talker and STT stages (server-side timings)
are much less affected. The talker was also being redeployed while the bench
ran (incremental prefill, timing events, OOM recovery), and the 8000-token
runs ran it out of CUDA memory, which made some of the following runs fail
too (counted as "talker failed" in the full tables). Numbers are medians of
3–5 runs; treat differences under ~0.3 s as noise.

### Baseline: where the time goes after the user stops speaking

Median seconds from the true end of speech to the first **audible** talker
sample (commit prefill, VAD 0.2 s + Smart Turn):

| Step                                               | question    | smalltalk   | long        | barge-in reply |
| -------------------------------------------------- | ----------- | ----------- | ----------- | -------------- |
| true end → VAD pause (stop window)                 | 0.22 (11 %) | 0.18 (9 %)  | 0.20 (9 %)  | 0.30 (19 %)    |
| VAD pause → turn complete (Smart Turn, on the Mac) | 0.61 (30 %) | 0.38 (19 %) | 0.91 (42 %) | 0.14 (9 %)     |
| turn complete → commit sent                        | 0.00        | 0.00        | 0.00        | 0.00           |
| commit sent → `committed`                          | 0.12 (6 %)  | 0.02 (1 %)  | 0.07 (3 %)  | 0.02 (1 %)     |
| `committed` → `response.created`                   | 0.00        | 0.00        | 0.00        | 0.00           |
| `response.created` → first audible audio received  | 0.74 (37 %) | 0.98 (49 %) | 0.74 (34 %) | 0.79 (51 %)    |
| received → audible in playback (leading silence)   | 0.32 (16 %) | 0.44 (22 %) | 0.25 (12 %) | 0.30 (20 %)    |
| **total**                                          | **2.01**    | **2.00**    | **2.17**    | **1.55**       |

- Inside the talker (its `x.talker.timing`): `commit_prefill` 0.25–0.31 s for
  1.3–3 s of audio, `context_prefill` (instructions, first turn only)
  0.15–0.19 s, `first_audio` (response.create → first audio out) 0.83–0.97 s.
  `committed` and `response.created` are acknowledgements sent before that
  work, so they say nothing about readiness.
- Every reply starts with 0.25–0.45 s of near-silence: the first chunk
  arrives on time but the first sample above RMS 300 plays that much later.
- The talker stops 0.30 s (p90 0.33) after the user starts speaking over it
  (the VAD's 0.2 s start window plus a frame or two).
- STT (final, whole turn): 0.67–1.5 s after the end of speech; the brain
  (Claude Code) answers 8–45 s later, so the brain, not the talker, is what
  makes "real work" slow; notes become audible 14–17 s after speech end for
  the question and the long request.
- Smart Turn often splits the long request at its commas (the talker then
  answers the first part and is barged in on by the rest), and its CPU
  inference is what the overloaded Mac struggled with: with Smart Turn off,
  feed lag was 0.07–0.32 s instead of 0.28–1.13 s.

### VAD and Smart Turn

| Variant (question)       | turn complete | audible | STT final |
| ------------------------ | ------------- | ------- | --------- |
| VAD 0.2 s, no Smart Turn | 0.22          | 1.60    | 0.59      |
| VAD 0.4 s, no Smart Turn | 0.40          | 1.52    | 0.77      |
| VAD 0.2 s + Smart Turn   | 0.62          | 1.83    | 0.95      |
| VAD 0.4 s + Smart Turn   | 0.95          | 2.25    | 1.25      |

Smart Turn costs 0.3–0.6 s on this (overloaded) Mac; the VAD window itself
adds what it says. Without Smart Turn every pause ends the turn, so the
choice is a latency/false-end-of-turn tradeoff that file-mode `say` speech
does not exercise well.

### STT partials

| Variant | utterance | partial = final (from true end) | final STT | audible |
| ------- | --------- | ------------------------------- | --------- | ------- |
| off     | question  | –                               | 1.66      | 2.52    |
| 0.5 s   | question  | **0.06**                        | 1.09      | 1.88    |
| 1.0 s   | question  | –¹                              | 1.12      | 1.71    |
| off     | long      | –                               | 2.16      | 2.65    |
| 0.5 s   | long      | **0.17**                        | 1.35      | 2.34    |
| 1.0 s   | long      | **0.13**                        | 1.07      | 2.00    |

¹ with 1 s spacing the last partial usually starts before the end of speech
and never covers the whole utterance.

Each partial takes ~0.25 s on GPU server 2. With partials every 0.5 s a
transcript identical to the final one exists **0.06–0.17 s after the end of
speech**, 0.6–1.9 s before the final transcription returns: the brain could
start ~1 s earlier. Partials did not slow the talker (it is a different
server); the final STT request can queue behind a partial in flight
(`partial_in_flight` in the report).

### Brain early

`--brain-early` (partials 0.5 s, stable partial = two in a row agree) sent
the question to the brain right at the end of speech, but brain done was
14.2 s (early) against 8.5 s (late) in the median: the agent's own time
(8–45 s, highly variable, often refused shell commands) swamps the ~1 s it
gains, and the early request goes without the talker's "let me check", so a
second request follows with it. Worth it only once the brain is fast; what
the brain would need is in "Next".

### Screen context size

| Context             | `context_prefill`        | `commit_prefill` | `first_audio` | audible (median) | talker failures |
| ------------------- | ------------------------ | ---------------- | ------------- | ---------------- | --------------- |
| none                | 0.14                     | 0.33             | 0.95          | 1.98             | 0/5             |
| ~500 tokens         | 0.30                     | 0.44             | 0.99          | 1.92             | 0/5             |
| ~2000 tokens        | 0.75                     | 0.90             | 1.61          | 2.37             | 0/5             |
| ~8000 tokens        | 2.57                     | 4.57             | 5.15          | 5.68 (1 of 5)    | 3/5 CUDA OOM    |
| update ~500 tokens  | `text_item_prefill` 0.23 |                  | 0.95          | 1.56             | 0/5             |
| update ~2000 tokens | `text_item_prefill` 0.73 |                  | 0.88          | 1.60             | 0/5             |
| update ~8000 tokens | –                        |                  |               | – (0 of 5)       | 4/5 CUDA OOM    |

Context in the instructions is prefilled on the first turn, inside the
user's wait: ~0.3 s per 1000 tokens, and 8000 tokens does not fit next to
MiniCPM-o on a 24 GB RTX 3090. Inserted as a mid-session item while the user
is not speaking, the same text costs nothing on the reply path (the
prefill happens before the user speaks) up to 2000 tokens.

### Incremental prefill

| Variant                | utterance | `commit_prefill` | `first_audio` | audible |
| ---------------------- | --------- | ---------------- | ------------- | ------- |
| commit                 | question  | 0.30             | 0.69          | 1.76    |
| incremental            | question  | 0.04             | 0.70          | 1.97    |
| incremental + partials | question  | 0.04             | 0.52          | 1.66    |
| commit                 | long      | 0.31             | 0.97          | 2.36    |
| incremental            | long      | 0.04             | 0.76          | 3.03    |
| commit, 2000 ctx       | question  | 0.95             | 1.61          | 3.14    |
| incremental, 2000 ctx  | question  | 0.05             | 1.79          | 2.70    |

Incremental prefill does what it should inside the talker (`commit_prefill`
0.30 → 0.04 s; `prefill_chunk` 0.04 s per second of audio), but end to end
it did not show a consistent gain here: the Mac-side turn detection noise
(0.3–1.4 s, load 100–300) and OOM fallout in the same runs are larger than
the 0.25 s it saves. Rerun on an idle conductor host.

## Talker reply on Mac mini M1 (VMP-M3): everyday-use figures (2026-11-06)

Everyday-use figures: measured on Mac mini M1, the operator's desktop, under its
everyday load (decided 2026-11-04 by Zahary Karadjov). They are not
idle-host figures and are not comparable in absolute terms with the Mac M4
VMP-M2 baseline. Both exports were taken there, alternating the two talker
deploys repeat by repeat (A/B), so the comparison is between them:

- the Mac mini M1 VMP-M2 baseline, on the VMP-M2 talker (`7acb35531`): 200
  runs, 40 cases × 5,
  [results/2026-11-05-m1-mini-gpu-server-002.md](results/2026-11-05-m1-mini-gpu-server-002.md);
- VMP-M3, on the current talker (trim, TTS chunk 1, chunks 14/12; sources
  server.py 625cb015679c, onset.py 6f1693215755, minicpm.py d22bafb9012a):
  180 runs, 36 cases × 5 (the four 8000-token cases left out, as on Mac M4),
  [results/2026-11-05-m1-mini-gpu-server-002-m3.md](results/2026-11-05-m1-mini-gpu-server-002-m3.md).

Both ran from a checkout of `c580f4809` (the inline gate VMP-M2 measured)
with the Mac mini M1 mode's `bench.py` and `guard.py`: repeat 1 and the
baseline's first 29 repeat-2 runs on 2026-11-06 01:53-03:57 EET, the rest
10:18-14:16 EET:

```bash
./run.sh --preset all --repeat 5 --brain none --idle-wait 1800 --host-mode m1-mini --local-talker ws://127.0.0.1:9 --stamp 20261105-m1-base --export results/2026-11-05-m1-mini-gpu-server-002
./run.sh --preset all --repeat 5 --brain none --idle-wait 1800 --host-mode m1-mini --local-talker ws://127.0.0.1:9 --stamp 20261105-m1-m3 --exclude-variants ctx8000,upd8000,commit-ctx8000,incremental-ctx8000 --exclude-why "…" --export results/2026-11-05-m1-mini-gpu-server-002-m3
python3 check_results.py results/2026-11-05-m1-mini-gpu-server-002-m3.json --baseline results/2026-11-05-m1-mini-gpu-server-002.json --host-mode m1-mini
```

(each repeat k ran as `--repeat k` with the same stamp, the talker deploy
for it first).

Over the 36 cases in both, median of the per-case medians (IQR over the
cases; paired median difference; cases shorter):

| measure                                          | VMP-M2 talker    | VMP-M3 talker    | paired  | shorter in |
| ------------------------------------------------ | ---------------- | ---------------- | ------- | ---------- |
| leading silence (received → audible in playback) | 0.31 (0.29-0.40) | 0.15 (0.09-0.20) | −0.19 s | 35 of 36   |
| response.created → first audible audio received  | 0.97 (0.88-1.08) | 0.81 (0.71-0.91) | −0.14 s | 31 of 36   |
| end of speech → first audible reply              | 1.78 (1.72-1.88) | 1.45 (1.28-1.65) | −0.38 s | 34 of 36   |

Per stage from the true end of speech, median over the cases (VMP-M2 →
VMP-M3 talker): true end → VAD pause 0.219 → 0.219 s; VAD pause → turn
complete (Smart Turn) 0.112 → 0.123; turn complete → commit sent 0.000 →
0.000; commit sent → committed 0.010 → 0.013; committed → response.created
0.000 → 0.000; response.created → first audible audio received 0.975 →
0.807; received → audible in playback 0.311 → 0.150. The full per-case
tables are in the two exports.

- The change is the talker's: the stages before response.created are equal
  (paired medians 0.000-0.002 s), and the gain is in the two talker stages.
- The check passes (exit 0) under the Mac mini M1 median-and-majority rule
  (Q4, decided 2026-11-08 by Zahary Karadjov): the median leading silence
  over the cases fell 0.31 → 0.15 s, shorter in 35 of 36 cases (and end of
  speech → first audible 1.78 → 1.45 s, shorter in 34). Under the
  every-case rule it failed (exit 1) on its one outlier, which it now
  prints beside the result: `incremental/incremental/question`, whose
  leading silence is 0.16 s on the VMP-M2 talker and 0.20 s on the VMP-M3
  one (+0.04 s). Its cause: the talker trimmed 0.205-0.215 s in each of
  its 5 runs, so what varies is Mac mini M1's playback side (per run 0.12-0.46 s against 0.06-0.29 s). Its
  end of speech → first audible is still 0.25 s shorter (1.52 → 1.27 s).
  The leading silence measured here includes the loaded desktop's playback
  path: 0.15 s median after the trim, against 0.07-0.08 s on Mac M4.
- Smart Turn's step and the conductor's feed lag are noisy on Mac mini M1
  (feed lag median 0.10 and 0.11 s, up to 1.82 and 0.74 s), as the Mac mini M1
  mode records without a limit.

**Load beside them** (before each run; medians, ranges): Mac mini M1 1-min
load 13.2 (4.7-29.2) for the baseline and 13.8 (6.2-25.5) for VMP-M3,
memory pressure "warning" before and after every run, swap 5.5-20.6 GB used
(18.2-20.6 GB in the 01:53-03:57 session, 5.5-8.8 GB after it); GPU server 2 13.9 (6.4-23.9) and
13.2 (4.2-24.0) of 24 CPUs, GPUs 0 % busy before every run. Rejected
attempts, all run again: baseline 26 (15 for GPU server 2's load, 11 for
a talker still recovering from an 8000-token run's out-of-memory), VMP-M3
18 (GPU server 2's load). No run failed outright, and none was discarded
for Mac mini M1's load. The bench waited for GPU server 2 several times while
CI jobs held it at load 30-140, longest during VMP-M3's repeat 5 (its last
3 runs took from 12:11 to 14:16 EET, with 5 attempts rejected for
GPU server 2's load). These runs kept GPU server 2's limit; the operator
has since dropped it in Mac mini M1 mode (Q2, decided 2026-11-07 by Zahary
Karadjov), under which the 33 attempts rejected for its load alone would
have counted. The operator accepted that they were run again (Q6, decided
2026-11-08 by Zahary Karadjov).

## Brain: first useful event (VMP-M5)

`brain_bench.py` (`./run.sh brain`) measures the time from the true end of
speech to the brain's **first useful event**: the first `note` event, of a
brain request that was not superseded, that carries the answer (for "Which
branch is the platform repo on?" the branch in `platform/.git/HEAD`, read
when the run starts; for "Which repositories are in this workspace?" at
least three of them). Acknowledgements (`accepted`), progress (`working`)
and notes without the answer ("I couldn't check …") are not useful; a run
whose brain never answers is kept, with no useful event, and counted in
"answered". Each run is a fresh brain (`../brain/run.sh --responder none
--trace`, read-only, `~/ah/dev`; its start includes the warm-up turn, so the
measured turn is a warm session's first question) and one file-mode
conversation against the gpu talker and STT, partials every 0.5 s. Variants:

| Variant       | What                                                                                          |
| ------------- | --------------------------------------------------------------------------------------------- |
| `late`        | the final transcript goes to the brain once the talker's reply is done (or after 2 s)         |
| `early`       | `--brain-early`: the stable partial goes at once (`../conductor/README.md`, "Early partials") |
| `early-facts` | early, and the brain started with `--prefetch-facts` (the repositories and their branches)    |

A brain turn the provider refused for its usage limit is not an answer and
not an unanswered result: the run failed outright. `brain.usage_limit`
recognises it from claude-agent-acp's structured error (`data.errorKind`
`rate_limit` on the `session/prompt` error) or, without one, from Claude
Code's notice in place of the answer ("You've hit your weekly limit ·
resets Nov 13 at 8pm (Europe/Sofia)"). The Claude Agent SDK has no
separate kind for the usage limit, so any `rate_limit` counts, including
an API rate limit that outlasted Claude Code's own retries: that turn
failed too, and a retry right away would not fare better. The bench checks each brain's
warm-up as soon as it starts and each run's turns, rejects the run, and
stops at once with **exit 5**, printing the reset time the provider gave;
it writes no export (resume with the same `--stamp` once the limit has
reset). `check_brain_results.py` refuses an export in which an accepted
run's turn is such a refusal. A turn or warm-up the provider refused for the
account itself is the same kind of failure (`brain.account_refusal`:
`errorKind` `authentication_failed`, `oauth_org_not_allowed` or
`billing_error`, or the notice "Your organization has disabled Claude
subscription access for Claude Code …"; seen 2026-11-17, below): the run is
rejected, never accepted as unanswered, and the bench stops at once with
**exit 6**, writing no export, since no retry on that account clears it;
the checker refuses an export that accepted one. The bench's other exits: 2
another bench holds the lock, 3 the hosts were not ready (or Mac mini M1's
memory pressure turned critical), 4 a run was rejected `--attempts` times.

**With the cloud talker (`--cloud gemini`, VMP-M11).** The conversation's
talker is Gemini Live (the conductor's `--talker gemini`) instead of the gpu
talker; STT stays `--stt`. As in `bench.py --preset gemini`, the gpu talker
is not probed, each run declares the cloud talker in its configuration and
records `guard.cloud_talker()` in place of the talker host's load and
health, and the bench refuses to start without the key. The key reaches the
conductor only: each brain starts without `GEMINI_API_KEY` and
`GOOGLE_API_KEY` (`brain_bench.brain_env`), because the brain hands its
environment to its agent (through `ah acp server`, to the adapter and
Claude Code), which needs no talker key. `--variants` and `--utts` choose
the cases; the export records the talker (`cloud`) and the cases, and the
checker checks exactly those:

```bash
../keys/with-gemini-key -- latency/run.sh brain --host-mode m1-mini --cloud gemini --brain-ah-acp-server \
    --variants early-facts --utts branch --repeat 1 --attempts 1 --stamp <stamp>   # one question and repeat at a time
latency/run.sh brain --summarize --host-mode m1-mini --cloud gemini --brain-ah-acp-server \
    --variants early-facts --stamp <stamp> --export latency/results/<date>-m1-mini-gemini-brain
python3 latency/check_brain_results.py latency/results/<date>-m1-mini-gemini-brain.json --host-mode m1-mini \
    --cloud gemini --variants early-facts
```

Attempted on 2026-11-17 on Mac mini M1 (early-facts, branch and repos × 3):
stopped after run 1 of 6, invalid. Agent Harbor's local account selection
gave the brain a Claude account whose organization refuses Claude Code
subscription access, so its warm-up and its turn failed with
`oauth_org_not_allowed`; the bench of the time accepted the run as
unanswered, and Gemini spoke the refusal as the finding. No valid run,
nothing exported. The pipeline itself worked end to end (Gemini Live, the
gpu STT, the brain through `ah acp server`, the note spoken). The bench now
stops on such a refusal (exit 6, above), and the key no longer reaches the
brain (it did in that run: `with-gemini-key` wrapped the whole bench).

**Measured on 2026-11-18 on Mac mini M1, with the brain's account pinned.** The
operator chose one stored account for the brain's launch (call it
account-B; Q5 (b), decided 2026-11-17 by Zahary Karadjov), pinned through
`ah agent access-point --account` (`AH_ACP_ACCOUNT`, `../brain/README.md`;
`specs/ACP.md`, "An operator's account pin"), with `ah` 0.6.17 built from
agents `f54f288fe2`. Early-facts, branch and repos × 3, stamp
`20261118-m1-gemini-brain-b`: 6 of 6 runs accepted, 0 rejected, every run
answered. The access point's log names account-B for all 6 sessions, with
no account refusal, and the access point's environment had no
`GEMINI_API_KEY` or `GOOGLE_API_KEY`. The export,
[results/2026-11-18-m1-mini-gemini-brain.md](results/2026-11-18-m1-mini-gemini-brain.md)
(and `.json`), and its check:

```bash
python3 latency/check_brain_results.py latency/results/2026-11-18-m1-mini-gemini-brain.json --host-mode m1-mini \
    --cloud gemini --variants early-facts
```

Everyday-use figures: measured on Mac mini M1, the operator's desktop, under
its everyday load (decided 2026-11-04 by Zahary Karadjov). They are not
idle-host figures. Mac mini M1's 1-minute load was 5.5–12.5 before and after
the runs, memory pressure warning (30–38 % free). Medians of 3, seconds
from the true end of speech (range in brackets):

| Question | Brain's answer (first useful) | Answer spoken (note audible) | First audible reply |
| -------- | ----------------------------- | ---------------------------- | ------------------- |
| branch   | 2.64 (2.36–3.21)              | 6.16 (4.38–7.46)             | 2.54 (1.96–3.98)    |
| repos    | 3.88 (3.81–4.13)              | 7.04 (6.87–24.64)            | 2.72 (2.36–3.82)    |

The answer spoken is each run's `from_true_end.note_audible`, which this
export's markdown, made before the exports gained the `spoken` table, does
not tabulate. In one repos run Gemini held the
injected note for about 19 s (injected at 5.74 s, audible at 24.64 s); in
every other run it was spoken 1–2 s after injection. On the gpu path
(VMP-M5's export, pre-fetched facts) the answer was spoken at 7.58 and
13.66 s: Gemini's holding reply ("Let me check.") ends sooner, so the note
waits less behind it. The export's validity line says the ACP server
"selected each session's account"; with the pin it did not select, and the
export does not record the pin
(`issues/2026-11-18-the-brain-export-says-ah-selected-the-account-when-the-access-point-was-pinned.org`).

**On a browser path (`--browser chatgpt|grok`, VMP-M11).** The talker is
the provider's web voice mode, driven by the browser voice backend as
`browser_bench.py` drives it (the question's WAV through Chromium's fake
microphone, the replies from the in-page output tap, the end-user posture,
a copy of the managed profile), and the bench plays the conductor's part
for the brain (`browser_brain.py`):

- the driver reports the true end of speech live, and the brain is asked
  then, once, over the brain protocol (the conductor's `BrainClient`). This
  path has no speech recognition of ours, so the request carries the
  question's own words as a final transcript, sent at the end of speech
  (on the gpu path the early-facts request left 0.17–0.89 s after it);
- the brain's note is typed into the same voice conversation through the
  side channel (Grok's voice-mode text box, ChatGPT voice mode's "Type"
  box), in the conductor's template on one line (`conductor/notes.py`),
  once the page's reply to the question has started and its output has
  been quiet for the conductor's grace (0.6 s), so it never lands on the
  reply. A provider refusal of the brain's turn is never typed (exit 5 or
  6, as above);
- each run's report has the conductor's shape and stage names, so
  `brain_bench.measure` and the export read it unchanged:
  `audible_playback` (the first audible reply), `brain_sent`,
  `brain_first_note`, `brain_done`, `note_injected` (the note handed to the side channel),
  `note_sent` (Enter; the browser's own) and `note_audible` (the first
  audible window the page played after the note was sent). `note_sent` −
  `note_injected` is the cost of delivering the note through the page:
  finding the provider's composer, then typing at the side channel's
  verified pace (15 ms a character).

A run counts only when, besides the hosts and the brain, the browser's own
rules hold (`browser_bench.turn_reasons`: the fake microphone, no real
audio device, the page signed in, the profile recorded) and the note was
delivered as the conductor would: asked within 0.1 s of the true end of
speech, typed as given into a live voice conversation (voice mode on before
and after; joining the conversation where the page shows one: Grok does,
ChatGPT shows no transcript), after the reply and its grace, with no audio
while it was typed, and answered aloud. A brain with nothing to add is an
unanswered result, as on the other paths. Only the variants that ask at
once apply (`--variants early-facts`, or `early`). Every export now
tabulates the brain's answer spoken (`spoken`, per case: first audible
reply, note handed over, note audible), on the gpu and cloud paths too.
`--browser local-test` runs the same pipeline against the local voice test
page: functional, not a measurement (`tests/test_brain_browser.py`).

The runs cover ChatGPT and Grok only (Q11, decided 2026-11-18 by Zahary
Karadjov): Gemini in the browser is recorded as not measurable (VMP-M7's
O1 finding), so `--browser` takes `chatgpt`, `grok` or `local-test`. On
Mac mini M1, per provider, 2 questions × 3 runs, in a `.noindex` checkout, from
the desktop session's tmux (Claude Code and the managed profile are the
operator's; the brain pinned to the stored account `account-B`). The
conversations are paced like a person's (approved by the operator,
2026-11-18): before every conversation after the stamp's first (a bench
resumed on the same `--stamp` pauses before its own first too) the bench
waits a random 60–180 s (`--pace MIN-MAX`, the default for a provider; 0–0 for
`local-test`), then the load guard's wait; the export records the range
(`pace`) and each run's pause (`paused_s`), and the checker requires them.
For a provider it also enforces the pace (the operator, 2026-11-19): the
range must lie within 60–180 s, and every conversation after the bench's
first, rejected attempts included, must have paused within it, so an export
with no pauses fails; `local-test` is exempt:

```bash
AH_BIN=<ah built from cc0707bb2f or later> AH_COMMIT=<its commit> AH_ACP_ACCOUNT=account-B \
  latency/run.sh brain --host-mode m1-mini --max-load 16 --browser grok --browser-profile default --chrome \
    --brain-ah-acp-server --variants early-facts --repeat 3 --pace 60-180 --stamp <date>-m1-grok-brain \
    --export latency/results/<date>-m1-mini-grok-brain
python3 -B latency/check_brain_results.py latency/results/<date>-m1-mini-grok-brain.json --host-mode m1-mini \
    --browser grok --variants early-facts
# ChatGPT: the same with --browser chatgpt and its own stamp and export
```

**Grok: measured on 2026-11-19 on Mac mini M1, with repos n = 2 by decision.**
Grok in the browser (grok.com in the installed Chrome, end-user posture, a
copy of the managed profile), the brain pinned to account-B, `ah` 0.6.17
built from agents `f54f288fe2`, under Mac mini M1's everyday load; early-facts,
stamp `20261119-m1-grok-brain`, `--attempts 1` under the operator's cap of
6 conversations. 5 runs were accepted. The 6th conversation, repos r3, was
rejected correctly: Grok's first reply was short, and Grok spoke again
while the note was being typed, so its answer to the note could not be told
from it. The cap was reached and the raw run records needed to resume the
bench were deleted, so the operator accepted repos with 2 runs (Q14 (a),
decided 2026-11-19 by Zahary Karadjov: "accept repos with n=2 (31.20 s),
recorded as a deviation, with an explicit, narrowly scoped checker
allowance (this export, this question, decided by name). Do not rebuild
records, and run no 7th conversation."). `check_brain_results.py` carries
that decision as a named allowance (`ALLOWANCES`): for this export's file
stem and the repos question only, and only with exactly runs 1 and 2, repos
r3 may be missing and the alternating order is checked without it; the
allowance and its decision are printed on every check of the export, and
every other check applies in full. The export,
[results/2026-11-19-m1-mini-grok-brain.md](results/2026-11-19-m1-mini-grok-brain.md)
(and `.json`), and its check:

```bash
python3 -B latency/check_brain_results.py latency/results/2026-11-19-m1-mini-grok-brain.json --host-mode m1-mini \
    --browser grok --variants early-facts
```

Everyday-use figures (Mac mini M1's 1-minute load 4.24–13.86 before and after
the runs). Medians, seconds from the true end of speech (range in
brackets):

| Question | Runs | Brain's answer (first useful) | Answer spoken (note audible) | First audible reply |
| -------- | ---- | ----------------------------- | ---------------------------- | ------------------- |
| branch   | 3    | 6.68 (5.51–14.93)             | 14.86 (13.82–31.04)          | 1.16 (1.16–1.18)    |
| repos    | 2    | 3.47 (3.30–3.65)              | 31.20 (30.64–31.76)          | 2.33 (1.88–2.78)    |

The note waits for two things. First, Grok's own reply: in branch r1 and
both repos runs Grok spoke a long first answer of 15–21 s, and the note is
typed only once that reply has been quiet for 0.6 s. Second, the page:
typing the note takes 7.5–12.2 s of the answer spoken (`note_sent −
note_injected`: 7.5 s for the branch note, about 115 characters, and
11.4–12.2 s for the repos note, about 250), which is finding the composer
and typing at 15 ms a character. After Enter, Grok spoke within 0.65–0.91 s.
The brain gets the question's own words at the true end of speech (no
speech recognition of ours on this path). The access point's log names
account-B for all 6 sessions, with no account refusal; the export's
validity line says the ACP server "selected each session's account", as in
the cloud export above.

**ChatGPT: measured on 2026-11-19 on Mac mini M1, 6 of 6 accepted.** ChatGPT in
the browser (chatgpt.com in the installed Chrome, end-user posture, a copy
of the managed profile `default`), the brain pinned to account-B, `ah`
0.6.17 built from agents `f54f288fe2`, under Mac mini M1's everyday load;
early-facts, stamp `20261119-m1-chatgpt-brain-b`, `--attempts 1` under the
operator's cap of 6 conversations. All 6 runs were accepted, with no
rejected attempt. The stamp supersedes `20261119-m1-chatgpt-brain`, whose
one conversation ended at the login check (`unknown`): the managed
profile's ChatGPT session, imported on 2026-11-15, had expired on the
server side, and the operator re-imported it before this run (Q15 (a),
decided 2026-11-19 by Zahary Karadjov). The export,
[results/2026-11-19-m1-mini-chatgpt-brain-b.md](results/2026-11-19-m1-mini-chatgpt-brain-b.md)
(and `.json`), and its check:

```bash
python3 -B latency/check_brain_results.py latency/results/2026-11-19-m1-mini-chatgpt-brain-b.json --host-mode m1-mini \
    --browser chatgpt --variants early-facts
```

Everyday-use figures (Mac mini M1's 1-minute load 3.93–8.52 before and after
the runs). Medians, seconds from the true end of speech (range in
brackets):

| Question | Runs | Brain's answer (first useful) | Answer spoken (note audible) | First audible reply |
| -------- | ---- | ----------------------------- | ---------------------------- | ------------------- |
| branch   | 3    | 5.58 (2.44–6.44)              | 10.23 (6.97–14.76)           | 1.50 (1.49–2.34)    |
| repos    | 3    | 3.62 (3.05–4.59)              | 27.90 (17.32–29.73)          | 1.48 (0.86–6.72)    |

As on Grok, the note waits for the provider's own reply and then for the
page. In 2 of the 3 repos runs ChatGPT's own first reply ran to 18–20 s
before the note could be typed. Typing the note into voice mode's "Type"
box takes 2.6–2.7 s for the branch note (116 characters as typed) and
6.8–8.1 s for the repos note (325–395 characters as typed), which is
finding the box and typing at 15 ms a character; after Enter, ChatGPT spoke
within 1.1–2.6 s. ChatGPT's voice mode shows no transcript, so the spoken
words cannot be read from the page (the export's `transcript` is null and
the WAVs were not kept); what the bench verified, per run, is that the note
was typed as given into the live voice conversation after the reply and its
grace, with no audio while it was typed, and that the page then spoke a
reply (3.96–4.90 s long for the branch note, 15.76–18.78 s for the repos
note). The access point's log names account-B for all 6 sessions, with no
account refusal.

Every run records both hosts' load and is accepted only inside
`guard.IdleThreshold`, as for `bench.py`; the brain's turn is broken down
into model, tool, hook and other time from timestamps (`../brain/README.md`,
"Latency breakdown"). `check_brain_results.py` re-checks every run, the
recomputed measurements and the summary. The conductor host's load limit may
be raised to 0.5 × its CPUs (8.0 on Mac M4) for one results file only, by a
load control recorded in it: a few runs at load 4–8 against reference runs
under 4, with the criterion fixed before the runs (per metric — first note,
request sent, the brain's "other" time — the loaded median within the
reference IQR of the reference median, and an exact two-sided Mann-Whitney
p ≥ 0.05); the checker recomputes it from the control's raw values.

**On Mac M4: not measured (2026-11-03), Mac M4 was never idle; the bench moved to
Mac mini M1 (decided 2026-11-04 by Zahary Karadjov; "On Mac mini M1" below).** Its 1-minute load
average stayed at 17–62 (02:25–03:12) from other sessions' builds and Spotlight, so no run
could be accepted, and no reference runs under 4 could be taken for a load
control. What the six pilot turns (Mac M4 load 25–35, so diagnostic only,
not results) showed, from their timestamps:

- Early partials fire: the stable partial (prefix rule) reached the brain
  0.03–0.06 s after the end of speech, against 2.2–2.6 s for the late
  request, which waits for the talker's "let me check".
- The brain's time is the model's and its tools'. In a 10.1 s turn, three
  model requests took 9.9 s (time to first token 0.85–0.98 s each, 78–285
  output tokens; 0.85–1.14 s over all pilot requests), hooks 0.13 s, the rest 0.15 s. In a 57.3 s turn that
  answered correctly, six model requests took 16.7 s and three `Glob` calls
  over `~/ah` (the workspace's parent, many checkouts) 40.1 s: each timed
  out at 20 s. Prompt sent → first `session/update`: 0.93–1.12 s; ACP's own
  round trips (permission answers) under 1 ms.
- Read-only, the brain was offered the shell, tried it once or twice per turn, was
  refused and answered "I couldn't check" in all five such turns; it is no
  longer offered the shell (`../brain/README.md`).

Ways to cut it, with the estimate and how it was made:

| Cut                                                          | Expected gain                                                                     | Estimated from                                                                          |
| ------------------------------------------------------------ | --------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| Early partials (built)                                       | ~2.2 s off the first useful event                                                 | request sent at +0.03–0.06 s against +2.2–2.6 s (pilots)                                |
| Pre-fetched workspace facts (prototyped: `--prefetch-facts`) | all tool time and all but one model request: ~7–57 s → ~2–4 s                     | one request with no tool calls costs 1.7–4.3 s (pilot request durations)                |
| Keep the brain's searches inside its workspace               | the `Glob` timeouts: 20 s each, 40 s in one turn                                  | `tool_result` durations of the 57 s pilot                                               |
| A faster model for the thinker                               | about half the generation time (~1 s per request)                                 | 11–23 ms per output token at 47–380 tokens per request; not measured with another model |
| Warm read-only fork per question                             | little latency (the session is already warm); isolation and parallel partial work | prompt → first update 0.93–1.12 s, before the first model call 0.07–0.08 s              |
| No user hooks in the brain's session                         | 0.1–0.4 s per turn                                                                | `hook_execution_complete` totals (Stop 0.06–0.35 s, UserPromptSubmit 0.06–0.07 s)       |

**On Mac mini M1 (`--host-mode m1-mini`): measured on 2026-11-14, through
Agent Harbor's account selection.** The operator
allowed this bench's Claude Code sessions on Mac mini M1 (Q3, decided
2026-11-07 by Zahary Karadjov: one at a time, each ended after its run,
nothing left running, no other agent work there, no audio or microphone).
In this mode the bench records both hosts' load and Mac mini M1's memory
pressure per run with no limit, discards only runs that fail outright, runs
each question's variants back to back with the first rotating by repeat
(`brain_bench.plan`), and the export's run table lists both hosts' load in
the order the runs ran; `check_brain_results.py --host-mode m1-mini` checks
all of it. The run, from `PoC/voice-mode` in a fresh Mac mini M1 checkout of
`c580f4809` (the inline gate VMP-M2 measured) with the Mac mini M1 harness and
the `--brain-ah-acp-server` route of `28b457f5f` on top, and its check:

```bash
latency/run.sh brain --repeat 3 --host-mode m1-mini --brain-ah-acp-server --stamp 20261114-m1-brain-ah2 --export latency/results/2026-11-14-m1-mini-brain-ah2
python3 latency/check_brain_results.py latency/results/2026-11-14-m1-mini-brain.json --host-mode m1-mini
```

The export is committed under the plan's name for it,
[results/2026-11-14-m1-mini-brain.md](results/2026-11-14-m1-mini-brain.md)
(and `.json`); the JSON is byte for byte the bench's, and the markdown
differs only by prettier's table padding and a `cspell:ignore` line. Neither
file names itself, so only the stamp inside (`20261114-m1-brain-ah2`) keeps
the name it was written under.

Everyday-use figures: measured on Mac mini M1, the operator's desktop, under
its everyday load (decided 2026-11-04 by Zahary Karadjov). They are not
idle-host figures and are not comparable in absolute terms with the Mac M4
VMP-M2 baseline. 18 runs accepted and 0 rejected, every run answered, model
telemetry on every answering turn, no usage limit reached. Mac mini M1's
1-minute load was 2.5–6.0 before and after the runs, memory pressure
normal; GPU server 2's 29.9–113.4 (recorded, no limit in this mode).

The brain ran through `ah acp server` (`--brain-ah-acp-server`; `ah` 0.6.17
built from agents `28b457f5f`), which selected each session's account
before it started Claude Code's adapter. All 18 sessions, in local mode,
took the same stored account, after the warning "Scored policy excluded
every candidate; falling back to most-recently-used" (28 accounts, the 4 at
their limits set aside, 24 candidates): the scored policy's choice itself was not exercised,
a defect recorded in agent-harbor
`issues/2026-11-13-the-scored-account-policy-excludes-every-claude-candidate-and-falls-back-to-most-recently-used.org`.

First useful event, seconds from the true end of speech, median and range
of the 3 runs:

| Question | `late`              | `early`             | `early-facts`    |
| -------- | ------------------- | ------------------- | ---------------- |
| branch   | 29.33 (16.01–46.80) | 51.17 (27.21–62.28) | 2.61 (2.27–2.61) |
| repos    | 33.73 (29.82–39.75) | 87.79 (17.96–94.16) | 3.81 (3.73–3.94) |

The request left the conductor 2.82 and 3.02 s after the end of speech
late (median, branch and repos), 0.67 and 0.93 s early, 0.29 and 0.61 s
early with facts. What the runs show, from their breakdowns:

- **Early partials did not make the answer sooner here.** They send the
  request about 2.2 s sooner, but the brain's turn after it (13–93 s
  without facts) depends on how the agent searches, which varies from run
  to run by far more than that: late runs made 4–7 model requests and 4–9
  tool calls, early runs 2–15 and 2–23. The two slowest runs, early/repos
  r2 and r3 (87.8 and 94.2 s), made 13 and 15 model requests and 16 and 23
  tool calls, and early/repos r1, with 2 and 2, was the fastest repos run
  without facts (18.0 s). In four of the six early runs the stable partial
  was wrong or short ("Which repositories are in this works?" in all three
  repos runs, "Which branch is the platform?" in branch r2), so the answer
  came from an amend after the first turn was cancelled (`differs`,
  `extends`). The answers spread as well: from six to twenty-one
  repositories, counted from the checkouts or from the manifest. Three runs
  per case cannot tell whether the cancelled turn changes the agent's
  search or chance does.
- **Not the hosts.** GPU server 2 serves only the talker and STT, which
  come before the request is sent; the brain's turn runs on Mac mini M1 against
  the provider. The slowest run began at GPU server 2's lowest load
  (29.9), and Mac mini M1's load stayed at 2.5–6.0.
- **Model:** 89 requests, time to first token median 1.02 s (0.86–9.36 s;
  4 above 3 s), 1.3–13.9 s each (median 3.2 s).
- **Tools:** file searches (`Find`) took 0.5–12.8 s each (median 3.7 s);
  7 of the 68 searched the workspace's parent (`~/ah`); none hit the 20 s
  timeout the Mac M4 pilot did.
- **Pre-fetched workspace facts** leave one model request (1.9–3.5 s) and no
  tool call in all six runs, the first useful event at 2.3–3.9 s, and the
  answers agree (the branch; 21 repositories).
- **The route through Agent Harbor adds nothing measurable to the turn:**
  "other" (prompt assembly, the adapter, ACP, Agent Harbor's relay and
  access point) 0.02–0.11 s, the first model request 0.05–0.09 s after the
  prompt; hooks 0.10–0.16 s. The brain's start (account selection, access
  point, adapter and warm-up), before the measured turn, took 3.5–4.5 s.

So of the cuts above, pre-fetched facts are the one that changes the
answer's latency by an order of magnitude; early partials help only once
the brain's turn is short and stable, as it is with the facts (early-facts
answered 2.3–3.9 s after the end of speech, its request sent 0.17–0.89 s
after it).

History. Until 2026-11-12 it could not run: the bench is driven over ssh, and over ssh Claude Code is
not signed in on Mac mini M1 (`claude auth status --json`: `loggedIn` false,
`authMethod` none, for the brain's Claude Code 2.1.272 and the desktop's
2.1.312). Its credentials are in the login keychain (the item exists), which
an ssh session cannot read (`security show-keychain-info`: "User
interaction is not allowed"). No login step may be taken for the bench, so
it waits for the operator (the plan's VMP-M5, "Mac mini M1").

Attempted on 2026-11-12 (stamp `20261112-m1-brain`), from a desktop-session
tmux server where Claude Code was signed in (the operator's answer to Q9):
the account had hit its weekly usage limit, and the warm-up and question of
each of the 4 runs made came back as "You've hit your weekly limit · resets
Nov 13 at 8pm (Europe/Sofia)" (the ACP `session/prompt` error "Internal
error: …", stop reason `error`; the brain's telemetry, `api_error` with
status 429). The bench of the time accepted them as unanswered runs; it was
stopped after 4 runs and nothing was exported. The bench now stops on such
a refusal (exit 5, above). Mac mini M1's 1-minute load during those runs was
77–127 (13.8 before). The rerun then waited for Agent Harbor's account selection in every mode
(the operator's answer to the plan's Q11), and ran on 2026-11-14 (above).

## STT prompt: on-screen identifiers (VMP-M6)

<!-- cspell:ignore Wilcoxon mishearings Sergison Reproboiled spawnsession -->

Does passing the identifiers on screen as the STT `prompt` (the conductor's
`--screen-stt-prompt`) fix how identifiers are transcribed?
`stt_prompt_bench.py` (`./run.sh stt-prompt --repeat 3 --export
results/2026-11-03-m4-stt-prompt`) says 40 identifier-heavy utterances
(`say -o`, Samantha and Daniel; code names, repo, branch and crate names)
over 10 screens to voice-stt on GPU server 2 (faster-whisper large-v3
turbo) through the conductor's `stt.HttpSTT`, with no prompt, with the
prompt the conductor builds from that screen (`screen.identifiers`, first
40, `screen.stt_prompt`), and with another screen's prompt (control). The
metrics were fixed before the runs (the export's `criterion`): exact WER
keeps `capped_item`, `screen.py` and `voice-campaign` as one token each;
word WER splits them; identifier recall counts the reference's identifiers
found exactly. Results:
[results/2026-11-03-m4-stt-prompt.md](results/2026-11-03-m4-stt-prompt.md),
checked by `check_stt_prompt_results.py`.

| condition | exact WER (95 % CI) | word WER (95 % CI)  | identifier recall (56) | utterances exact |
| --------- | ------------------- | ------------------- | ---------------------- | ---------------- |
| none      | 0.743 (0.648-0.847) | 0.280 (0.204-0.364) | 0.00                   | 0/40             |
| screen    | 0.486 (0.368-0.611) | 0.146 (0.078-0.228) | 0.27                   | 12/40            |
| other     | 0.760 (0.650-0.872) | 0.331 (0.231-0.439) | 0.00                   | 1/40             |

- The screen's identifiers cut exact WER by 0.26 (95 % CI 0.15-0.38; 22
  utterances better, 2 worse, 16 the same; Wilcoxon p = 6e-5) and word WER
  by 0.13 (0.05-0.22, p = 0.002): the prompt also fixes ordinary
  mishearings of names ("Sergison", "arrest client", "Reproboiled PM").
  Without it no identifier comes back as written.
- Another screen's prompt changes nothing measurable (exact +0.02, CI
  -0.03 to +0.07, p = 0.41): the gain is the right identifiers, not any
  prompt.
- Still missed with the prompt: Whisper often keeps the spoken spacing
  ("call ID", "gpu server 002", "speech started") or glues words
  ("spawnsession", "LinkMilestonesFiles.md"), and the prompt sometimes
  holds only a longer chain (`navigator.mediaDevices.getUserMedia` for a
  spoken "get user media", which got worse). Recall is 0.27, so the
  conductor's own correction step (specs/Voice-Channel.md, the
  vocabulary-matching `DomainErrorCorrector`) is still needed after STT.
- Transcripts are deterministic: 0 of 240 repeats differed, in each of two
  runs (04:33 and 04:41 EET), which gave the same WER.
- Latency: **BLOCKED**. Mac M4's 1-minute load was 7.8-20.1 in the exported
  run's rounds (20-26 in the first run), against the 4.0 threshold, so no
  round counts. As diagnostics only, the prompt
  added a median +0.001 s per request (0.239 s without, 0.240 s with; paired
  Wilcoxon p = 0.38). GPU server 2 was at load 5-20 of 24 CPUs, GPUs 0 %
  busy before each round (the bench waits 5 s first, so the GPU sample does
  not show its own previous requests). WER does not depend on Mac M4's load (the
  transcripts are the server's, greedy at temperature 0), so it counts.

### STT prompt on Mac mini M1: everyday-use figures (2026-11-06)

Everyday-use figures: measured on Mac mini M1, the operator's desktop, under its
everyday load (decided 2026-11-04 by Zahary Karadjov). They are not
idle-host figures and are not comparable in absolute terms with the Mac M4
VMP-M2 baseline. Results:
[results/2026-11-05-m1-mini-stt-prompt.md](results/2026-11-05-m1-mini-stt-prompt.md)
(`check_stt_prompt_results.py --host-mode m1-mini`), from a checkout at
`1a48cc735` (the Mac mini M1 mode as landed), 14:34-14:36 EET:

```bash
./run.sh stt-prompt --repeat 3 --host-mode m1-mini --export results/2026-11-05-m1-mini-stt-prompt
python3 check_stt_prompt_results.py results/2026-11-05-m1-mini-stt-prompt.json --host-mode m1-mini
```

- WER: the same transcripts as on Mac M4, so the same table (none 0.743, screen
  0.486, other 0.760 exact WER; screen − none −0.257, p = 6e-5). Transcripts
  are the server's, so the conductor host cannot change them; 0 of 240
  repeats differed.
- Latency, **measured** (3 of 3 rounds accepted; GPU server 2 at load
  10.7-12.8 of 24 CPUs before and after each round, GPUs 0 % busy before):
  request → transcript median 0.261 s without the prompt (IQR 0.244-0.288,
  max 0.464), 0.262 s with the screen's (0.243-0.296, max 0.399), 0.264 s
  with another screen's. Paired per utterance, the screen's prompt adds
  −0.0002 s (Wilcoxon p = 0.40), another screen's +0.007 s (p = 0.22): the
  prompt costs nothing measurable. The conditions alternated within each
  round, utterance by utterance.
- Load beside them: Mac mini M1's 1-min load 10.0, 10.7 and 15.4 before the
  rounds (9.5-12.0 after), memory pressure "warning" before and after every
  round, swap 5.5-5.7 GB used.
- A first run 6 minutes earlier (14:27-14:30) completed (exit 0) with the
  same WER, and its latency "blocked": GPU server 2's load was 31-34
  before each round, above its talker-host limit of 24. It did not fail
  outright. It was replaced by the run above, not reported beside it: the
  second run wrote its export over the first one's, so the first run's
  per-request latencies were not kept (its console log keeps the loads and
  the WER). The operator accepted the replacement (Q6, decided 2026-11-08
  by Zahary Karadjov; plan, next steps, item (f)).

## Context limit (VMP-M6a, 2026-11-03)

`./run.sh context-limit --contexts 2000,3000,4000,6000,8000 --repeat 3 --export results/2026-11-03-gpu-server-002-context-limit`
(`context_limit.py`; checked by `check_context_limit.py`). Each trial is a
session with the conductor's talker instructions plus the bench's screen
context of that size (the `ctx<N>` variants' text), commit prefill and the
"question" utterance, then a follow-up session without context ("smalltalk"),
as the next bench run would be. Results:
[results/2026-11-03-gpu-server-002-context-limit.md](results/2026-11-03-gpu-server-002-context-limit.md),
on the talker deploy started 2026-11-03T04:44:32Z (the VMP-M6a fix,
`../talker/README.md`, "GPU state after out of memory").

| context | KV tokens | answered | CUDA OOM | failure clean | follow-up clean |
| ------- | --------- | -------- | -------- | ------------- | --------------- |
| ~2000   | 2828      | 3 of 3   | 0        | –             | 3 of 3          |
| ~3000   | 3840      | 3 of 3   | 0        | –             | 3 of 3          |
| ~4000   | 4824      | 3 of 3   | 0        | –             | 3 of 3          |
| ~6000   | 6966      | 2 of 3   | 1        | 1 of 1        | 3 of 3          |
| ~8000   | 9116      | 1 of 3   | 2        | 2 of 2        | 3 of 3          |

- **Limit: about 4000 tokens of context** (every repeat answered, one reply
  9.8 s long). At 6000 and 8000 the prefill now always fits (in VMP-M2 the
  8000-token prefill ran out of memory in 20 of 20 runs); the reply runs out
  instead, after 1.76-1.79 s of audio, when the token2wav flow cache is
  truncated and needs an 804 MiB copy ("Tried to allocate 804.00 MiB", 280-806
  MiB free). A shorter reply does not reach that step, which is why some
  6000- and 8000-token replies answered.
- **Every failure is clean.** The talker reported `gpu_state_released`
  (1.05-1.37 GB freed in 0.14-0.18 s), GPU memory was back at its idle level
  (20 908 MiB allocated, to the byte) after the client left, and the
  follow-up session answered with no `oom_recovery` or `replay`. That holds
  for all 15 trials, so an over-long context no longer reaches the runs
  after it.
- **Validity.** Each trial waited for the bench's guard: the bench lock,
  the talker free (0 clients before, 1 during), GPU server 2 within
  `guard.IdleThreshold` (load 8.7-16.4 of 24, GPUs idle) and GPU 0 holding
  only the talker's process. Mac M4's load (17.8-63.9) is recorded but not
  required: what is measured is GPU memory on GPU server 2, which the
  conductor host's CPU cannot change (the client only sends a 2.3 s
  utterance and reads the reply). The first-audio times in the results file
  (1.5-3.6 s from response.create, which here includes the context's
  prefill) are diagnostics, not latency results.
- **Before the fix**, on the old deploy (04:35Z): an 8000-token session
  failed in its prefill, and the next normal session recovered and replayed
  (`oom_recovery`, `context_prefill`, `replay`) before answering. A first
  fix deploy (04:35:52Z, without the token2wav release) answered 3 of 3 at
  2000-6000 and 0 of 3 at 8000 (prefill OOM, cleanly released), and its
  idle allocation moved by about 804 MiB between sessions; with that buffer
  absent one 8000-token session answered. That deploy's run is superseded
  and not kept.

## Turn end (VMP-M4)

<!-- cspell:ignore slnc -->

When does the user's turn end, and how often does it end too early?
`turn_bench.py` drives the conductor's own detector (`../conductor/turns.py`:
Silero VAD, Smart Turn v3 on its worker thread, the gate / veto / off logic)
in file mode, in real time, over 50 `say` utterances: 36 with one
mid-sentence pause (`[[slnc N]]`, 300 / 500 / 800 / 1200 ms, nine of each;
24 after a word that leaves the sentence unfinished, 12 after a clause that
could be complete), 4 with two pauses and 10 without. Each WAV is labelled
from its audio (true end of speech, each pause), which must match the
inserted silences. Configurations: VAD stop 0.2 / 0.4 / 0.6 s × Smart Turn
off / gate / veto, each run twice. No talker, STT or brain (a turn decision
depends on none of them). Results:
[results/2026-11-03-m4-turn-end.md](results/2026-11-03-m4-turn-end.md)
(`check_turn_results.py` recomputes every number).

```bash
./run.sh turn-end --repeat 2 --stamp 20261103-m4-turn --any-load --export results/2026-11-03-m4-turn-end   # decisions, any load
./run.sh turn-end --repeat 1 --stamp 20261103-m4-turn --idle-wait 600 --export results/2026-11-03-m4-turn-end  # latency, idle m4
python3 check_turn_results.py results/2026-11-03-m4-turn-end.json   # 0 pass, 3 latency still blocked, 1 problems
```

Metrics. A **false cut-off** is a turn end at a mid-sentence pause that
stands (off: every VAD pause; gate: a "complete" verdict; veto: a
provisional end Smart Turn did not retract), over all 44 mid-sentence
pauses. **Decision latency** runs from the true end of speech to the turn end
whose reply the user hears (off: the VAD pause; gate: the verdict; veto: the
VAD pause when confirmed, else the fallback). A **fallback end** is a turn
that only the 3 s silence fallback ended (Smart Turn said "not done" at the
true end). A **retraction** (veto) is cancelled before the user could hear
anything when it lands sooner than the talker's first audible audio (0.61 s
after `response.create`, VMP-M3).

Validity. Decisions are a function of the audio and the models' outputs:
every configuration ran twice, and the export records whether the
decisions were the same in both. Where they were, they count at any Mac M4
load (the load is recorded per run). Latency depends on Mac M4's CPU (Smart Turn
runs on it), so it counts only from runs within `guard.IdleThreshold` (Mac M4
1-min load ≤ 4.0 before and after, memory pressure normal, feed lag ≤ 0.1 s).
The bench takes the bench lock; without `--any-load` it waits for an idle
Mac M4 before each run (`--idle-wait`, then exit 3), reruns a run outside the
threshold up to `--attempts` times (then exit 4; the rejected attempt still
counts for decisions), and a `--stamp` resume skips accepted runs and
re-checks them.

Measured on Mac M4, 2026-11-03, 18 runs (one per configuration and repeat;
Mac M4 1-min load 3.7-9.1, none of the runs within the idle threshold before
and after, so **every latency below is diagnostic**; the decisions are
identical in both runs of every configuration, Smart Turn's probabilities
to the last digit, so they count):

| Configuration | false cut-offs (of 44) | 300 / 500 / 800 / 1200 ms | hesitation / clause | fallback ends (of 50) | latency median / p90 (diagnostic) | retractions mid / end |
| ------------- | ---------------------- | ------------------------- | ------------------- | --------------------- | --------------------------------- | --------------------- |
| vad0.2-off    | 44 (100 %)             | 11 / 11 / 11 / 11         | 32/32 / 12/12       | 0                     | 0.20 / 0.24                       | –                     |
| vad0.2-gate   | 25 (57 %)              | 7 / 7 / 5 / 6             | 14/32 / 11/12       | 6                     | 0.24 / 3.16                       | –                     |
| vad0.2-veto   | 25 (57 %)              | 7 / 7 / 5 / 6             | 14/32 / 11/12       | 6                     | 0.21 / 3.16                       | 19 / 6                |
| vad0.4-off    | 36 (82 %)              | 3 / 11 / 11 / 11          | 27/32 / 9/12        | 0                     | 0.40 / 0.44                       | –                     |
| vad0.4-gate   | 20 (45 %)              | 2 / 6 / 7 / 5             | 11/32 / 9/12        | 2                     | 0.43 / 0.49                       | –                     |
| vad0.4-veto   | 20 (45 %)              | 2 / 6 / 7 / 5             | 11/32 / 9/12        | 2                     | 0.40 / 0.46                       | 16 / 2                |
| vad0.6-off    | 26 (59 %)              | 0 / 4 / 11 / 11           | 20/32 / 6/12        | 0                     | 0.62 / 0.66                       | –                     |
| vad0.6-gate   | 13 (30 %)              | 0 / 0 / 7 / 6             | 7/32 / 6/12         | 3                     | 0.65 / 0.72                       | –                     |
| vad0.6-veto   | 13 (30 %)              | 0 / 0 / 7 / 6             | 7/32 / 6/12         | 3                     | 0.62 / 0.68                       | 13 / 3                |

- Gate and veto make the same decisions (the same verdicts on the same
  audio); veto ends the turn at the VAD pause, so its latency is the VAD's
  plus nothing, gate's the VAD's plus Smart Turn's step: median 33 ms (p90
  35-36 ms, max 53 ms at load 4-7; inference 32.5 ms of it).
- Smart Turn v3 calls many of `say`'s mid-sentence pauses complete: at VAD
  0.2 s, where every pause reaches it, 11 of 12 after a clause, and even 14
  of 32 after "the", "to" or "on". With 0.6 s
  of VAD stop the 300 and 500 ms pauses never reach it, so the remaining
  cut-offs are all at 800 and 1200 ms pauses. Its "not done" at the true end
  (fallback ends: 2-6 of 50) costs the 3 s fallback. Of the 11 in the gate
  runs, 7 are utterances whose mid-sentence pause it had rightly held, 2
  followed a cut-off (the rest of the sentence judged on its own) and 2 had
  a pause shorter than the VAD's window.
- Veto retractions all landed 32-37 ms after the provisional end, never
  later than the talker's first audible audio (0.61 s): no cancelled reply
  would have been heard. Each costs one started and cancelled talker
  response: 16 for the 50 utterances at vad0.6, 25 at vad0.2.
- The event loop's lag while Smart Turn ran: at most 45 ms in one run (load
  3.7 before, 7.3 after), 2.9-21 ms in the others; the feed lag at most
  55 ms.
- Determinism needed a fix. In the first session the gate's probabilities
  differed between runs by up to 0.003 (no decision changed): the verdict
  ended the turn when it arrived, and the next turn's pre-speech audio
  started there, so a slower inference changed Smart Turn's next input. Now
  the turn ends at the pause it judged (`turns.TurnDetector._end`): the
  next turn's audio starts at the frame after that pause, whatever the
  inference took. (The inline gate's started at the pause frame itself; the
  judged segments of the two are not the same, `../conductor/README.md`
  "Turn end: gate or veto".) The gate and veto runs were taken again (the
  first session's are kept apart, not in the export), and one vad0.4
  decision changed (19 → 20 cut-offs).
- The gate measured here is not the inline gate VMP-M2 measured. Offline,
  on the same Silero VAD states and the real model (`gate_compare.py`),
  dropping only the pause frame from the judged audio flips 7 of 94
  verdicts at VAD 0.2 s, 7 of 86 at 0.4 s and 4 of 76 at 0.6 s, and the
  inline gate makes different decisions in 7, 7 and 5 of the 50 utterances.
  The offline run of the current gate reproduces this export's verdicts
  (every probability within 5e-7).

No configuration meets the pre-registered bounds (false cut-offs ≤ 10 %,
fallback ends ≤ 10 %). By the criterion's rule for that case (lowest false
cut-off rate plus fallback rate, then the lower median latency, compared
exactly) the choice is **vad0.6-veto**,
provisional on this Mac M4 export until its latency is measured on an idle Mac M4,
and final since the Mac mini M1 everyday-use run below and the operator's
ruling on it (`../conductor/README.md` "Turn end: gate or veto"). vad0.6-gate has the
same rate (0.355): veto wins on its 33 ms lower diagnostic latency alone. `say` speech is not
real speech, and Smart Turn was trained on real speech: these rates hold
for this synthetic set; how it does on recorded speech is not measured.

### Turn end on Mac mini M1: everyday-use figures (2026-11-05)

Everyday-use figures: measured on Mac mini M1, the operator's desktop, under its
everyday load (decided 2026-11-04 by Zahary Karadjov). They are not
idle-host figures and are not comparable in absolute terms with the Mac M4
VMP-M2 baseline. Results:
[results/2026-11-05-m1-mini-turn-end.md](results/2026-11-05-m1-mini-turn-end.md)
(`check_turn_results.py --host-mode m1-mini`). The bench ran from a checkout
at the VMP-M4 commit `c62a0e56b` (with this mode's harness changes), 18 runs,
two per configuration, the configurations interleaved within each repeat.
Mac mini M1 (M1 Pro, 10 CPUs, 16 GB) was at a 1-min load of 6.5-15.6 before
the runs (below its usual 50-94 that evening), memory pressure "warning"
before and after every run, swap 19.7-20.6 GB used.

```bash
./run.sh turn-end --repeat 2 --stamp 20261105-m1-turn --idle-wait 1800 --host-mode m1-mini --export results/2026-11-05-m1-mini-turn-end
python3 check_turn_results.py results/2026-11-05-m1-mini-turn-end.json --host-mode m1-mini
```

| Configuration | false cut-offs (of 44) | fallback ends (of 50) | latency median / p90 / max (s) | Smart Turn step median / p90 (s) | retraction lag p90 (s) | load before (r1, r2) |
| ------------- | ---------------------- | --------------------- | ------------------------------ | -------------------------------- | ---------------------- | -------------------- |
| vad0.2-off    | 44                     | 0                     | 0.20 / 0.24 / 0.30             | –                                | –                      | 14.3, 9.9            |
| vad0.2-gate   | 24 (r1) / 25 (r2)      | 6                     | 0.29 / 3.16 / 3.18             | 0.082 / 0.108                    | –                      | 13.1, 9.4            |
| vad0.2-veto   | 25                     | 6                     | 0.21 / 3.16 / 3.19             | 0.083 / 0.116                    | 0.118                  | 7.9, 11.1            |
| vad0.4-off    | 36                     | 0                     | 0.40 / 0.44 / 0.48             | –                                | –                      | 12.3, 7.5            |
| vad0.4-gate   | 20                     | 2                     | 0.48 / 0.55 / 3.38             | 0.084 / 0.110                    | –                      | 12.7, 8.1            |
| vad0.4-veto   | 20                     | 2                     | 0.40 / 0.46 / 3.38             | 0.081 / 0.108                    | 0.103                  | 8.1, 8.8             |
| vad0.6-off    | 26                     | 0                     | 0.62 / 0.66 / 0.70             | –                                | –                      | 6.5, 6.9             |
| vad0.6-gate   | 13                     | 3                     | 0.71 / 0.78 / 3.60             | 0.083 / 0.112                    | –                      | 15.6, 9.5            |
| vad0.6-veto   | 13                     | 3                     | 0.62 / 0.68 / 3.61             | 0.088 / 0.121                    | 0.174                  | 6.7, 9.9             |

- Smart Turn's step (pause → verdict applied) takes 81-88 ms (median) on
  Mac mini M1, against 33 ms on Mac M4, so the veto saves 0.08-0.09 s over the gate
  here (0.21 / 0.40 / 0.62 s against 0.29 / 0.48 / 0.71 s). Every retraction
  still landed well before the talker's first audible audio (lag at most
  0.19 s against 0.61 s).
- The gate's decisions are not load-independent. In vad0.2-gate r1 the event
  loop stalled for 0.44 s (feed lag 0.42 s) while Smart Turn judged the
  300 ms pause of h300a; its verdict ("complete", p 0.908, the same as in r2)
  arrived after speech had resumed, so it was stale and the pause was held,
  where r2 cut it (24 against 25 cut-offs). The Mac M4 runs never stalled that
  long, so this did not show there. Every other configuration, the veto ones
  included, decided identically in both runs. The vad0.2-gate row above
  gives r1's decisions in the export's tables (24).
- The stall, recorded beside the result (the operator's answer to Q1,
  decided 2026-11-07 by Zahary Karadjov: in Mac mini M1 mode a disagreement
  counts when a measured event-loop stall explains it; the strict rule stays
  for Mac M4). `check_turn_results.py --host-mode m1-mini` passes (exit 0; exit 1
  before the ruling) and prints it:

  ```text
  EXPLAINED (m1-mini, Q1): vad0.2-gate h300a differs between runs; in 20261105-m1-turn-vad0.2-gate-r1 the event loop stalled 0.4434 s (feed lag 0.4198 s, 0.1549 s behind between the judgement and the resumed speech), and verdict 1 (pause 0) arrived 0.0669 s after speech resumed (0.5818 s after submission, inference 0.577598 s; the other runs took [0.1111] s)
  ```

  What "explained" means (`turn_bench.explain_by_stall`), all from the
  export's own records: Smart Turn gave the same verdicts at the same audio
  positions in both runs (p 0.908 both times), so only the verdict's timing
  differs; the runs differ only at the pause that verdict judged; the run's
  loop lag during inference (0.44 s) and its feed lag (0.42 s) are over Mac M4's
  0.1 s feed-lag limit; between the judgement (frame 114) and the resumed
  speech (frame 132, 0.36 s of audio) 0.515 s of wall time passed, so the
  feeding fell 0.155 s behind inside that verdict's window; the verdict
  missed by 0.067 s, less than the stall; and r2's step for the same
  judgement (0.111 s) would have landed before speech resumed. The export
  does not timestamp the loop's lag samples (it keeps each utterance's
  maximum over every judgement), so the window is shown by the feed lag
  between the two events rather than by the sample itself; nor does it
  record the worker thread's CPU time, which would tell a starved worker
  (the inference took 0.578 s, against 0.109 s in r2) from a slow one. A
  per-judgement maximum of the loop lag and `time.thread_time()` around the
  inference would record both.

- Decisions otherwise equal Mac M4's (same cut-offs, fallbacks and retractions
  per configuration), and the criterion picks `vad0.6-veto` again: no
  configuration is eligible, vad0.6-gate and vad0.6-veto share the lowest
  false cut-off + fallback rate (0.355), and veto has the lower median
  latency (0.620 against 0.709 s). With the check passing, the choice is
  final (`../conductor/README.md` "Turn end: gate or veto"; the Mac M4 export's
  own line stays provisional until its idle latency lands).

## Browser voice (VMP-M7)

`browser_bench.py` (`./run.sh browser`) speaks the bench's single-turn
utterances (smalltalk, question, long; the same `say -o` WAVs) into a web
voice mode through the browser voice-dialogue backend
(`electron-app/src/main/browser-automation/voice/`), one Chromium launch per
run (`electron-app/scripts/browser-voice-turn.ts`). The page's microphone is
Chromium's fake capture device playing the WAV
(`--use-file-for-fake-audio-capture=<wav>%noloop`, after 1.5 s of silence);
the reply is recorded inside the page by an audio tap (Web Audio, media
elements, WebRTC remote streams), and the browser runs with `--mute-audio
--disable-audio-output`, so nothing reaches the speakers. Every run checks
that the microphone was the fake device and that no process of the browser
ran CoreAudio input or output (per process, CoreAudio process objects), and
rejects it otherwise.

Stages, from the true end of speech (the onset of the speech the page
received plus its length in the file), with the conductor's "audible" rule
(20 ms windows above RMS 300): first audible reply, last audible reply, last
audible microphone window (a cross-check), and the transcripts the page
shows.

```bash
./run.sh browser --service local-test --repeat 3 --stamp S --export results/<date>-m4-browser-local
./run.sh browser --service grok --browser-profile default --repeat 3 --stamp S \
    --export results/<date>-m4-browser-grok        # a provider: a measurement (idle m4)
./run.sh browser --service grok --browser-profile default --any-load --repeat 3 --stamp S \
    --export results/<date>-m4-browser-grok        # diagnostic: any load, not a latency result
./run.sh browser --service grok --browser-profile default --host-mode m1-mini --repeat 3 --stamp S \
    --export results/<date>-m1-mini-browser-grok   # a measurement under m1-mini's everyday load
./run.sh browser --service grok --browser-profile default --chrome --host-mode m1-mini --max-load 16 \
    --repeat 3 --stamp S --export results/<date>-m1-mini-browser-grok   # installed Chrome, load at most 16
python3 check_browser_results.py results/<stem>.json
python3 check_browser_results.py --host-mode m1-mini results/<date>-m1-mini-browser-<service>.json
```

`--service local-test` is a **functional** run against the local voice test
page (it replies 0.6 s after the user stops plus a 0.3 s delay), not a
measurement, so it neither waits for an idle host nor takes the bench lock;
the load is recorded anyway. A provider run is a measurement: bench lock,
guard.IdleThreshold on Mac M4 before and after each run; with `--any-load` it is
**diagnostic** (bench lock, load recorded, never a reason to reject; the
export says it is not a latency measurement). A provider run uses the managed
Agent Browser Profile `ah ask --browser-profile NAME` uses
(`--browser-profile NAME`; always on a temporary copy) or `--profile-dir DIR`;
the driver checks the page's login first and never starts voice mode on a
signed-out page (a run without `login: authenticated` does not count).

With `--host-mode m1-mini` (Q15, decided 2026-11-16 by Zahary Karadjov; "Mac mini M1:
everyday-use figures" above) a provider run is a measurement under
Mac mini M1's everyday load, judged by `guard.EverydayThreshold` instead of the
idle threshold: each run must record Mac mini M1's 1-minute load and memory
pressure before and after it, on Mac mini M1 itself, and no load limit applies;
a run without those records, or recorded on another host, is rejected. The
bench does not wait for idle, stops (exit 3) when Mac mini M1's memory
pressure is critical, and refuses `--any-load`. The export records
`host_mode: m1-mini` and `guard.EverydayThreshold`, says these are
everyday-use figures (`guard.EVERYDAY_LABEL`) and shows each run's load and
memory pressure before and after in its run table.
`check_browser_results.py --host-mode m1-mini` requires all of that; in its
default mode it rejects a Mac mini M1 export, and the Mac M4 idle check is
unchanged. An export is built from the stamp's saved runs judged again under
its own mode (`browser_bench.judged`), so `--summarize --host-mode m1-mini`
counts a saved run only when the Mac mini M1 rules accept it.

`--max-load L` adds one load limit to Mac mini M1 mode. The operator decided it
on 2026-11-17 (Zahary Karadjov) for the Grok rerun: "rerun on Mac mini M1 under
the guard (load at most 16)". Before each run the bench waits, polling every
15 s and up to `--idle-wait`, until Mac mini M1's 1-minute load is at most L
(exit 3 if it never is). A run whose recorded load before it is above L is
rejected and run again. The load after a run is recorded, not limited: the
run's own browser adds to it. The export records `max_load`, its markdown
states the limit, and `check_browser_results.py --host-mode m1-mini`
re-applies it to every accepted run. The option is refused outside Mac mini M1
mode, where `guard.IdleThreshold` already limits the load.

`--chrome` runs the provider page in the installed Google Chrome (the
driver's `--chrome`) instead of Playwright's Chromium. Together with the
driver's `end-user` posture (headed, offscreen window, no automation tells,
`navigator.webdriver` false), that is the browser an end user has, as the
operator's browser policy requires (decided 2026-11-16 by Zahary Karadjov).
Each run records the browser binary, posture and window it had
(`evidence.browser`, `posture`, `window`).

Functional run on Mac M4, 2026-11-03 (load 116–180, other sessions' builds):
[results/2026-11-03-m4-browser-local.md](results/2026-11-03-m4-browser-local.md)
and its `.json`. All 9 runs accepted; end of speech → first audible reply
0.88–0.96 s: the page's own 0.6 s silence and 0.3 s delay, counted from
where its VAD (a higher threshold than the bench's) last heard speech, plus
its reply's leading silence, as designed; the captured reply matches the page's reply file
(spectrogram correlation 0.95–0.98).

Grok, diagnostic, on Mac M4, 2026-11-03 (load 8.3–33.5, other sessions' builds;
headless; managed profile `default`, a copy of the session store `ah ask`'s
engine uses):
[results/2026-11-03-m4-browser-grok.md](results/2026-11-03-m4-browser-grok.md)
and its `.json`. All 9 runs accepted (signed in, fake microphone, no browser
CoreAudio IO). End of speech → first audible reply, **diagnostic only** (Mac M4
was above the 4.0 idle threshold): smalltalk 1.28–1.44 s (median 1.34),
question 1.38–1.66 s (1.46), long 1.28–1.62 s (1.54). Grok plays a short
chime when voice mode opens (before the speech; not counted). Grok's latency
result is the Mac mini M1 export below, not an idle Mac M4 (the operator dropped the
idle Mac M4 Grok deliverable on 2026-11-17). On 2026-11-03 ChatGPT and Gemini
were not run: ChatGPT showed the voice browser, which then did not hide
automation, a bot-challenge page headless and its sign-in page headed, and
Gemini showed Google's consent gate, which the voice path does not answer
(VMP-M7). ChatGPT ran on Mac mini M1 on 2026-11-17 (below); Gemini, signed in
since, offers no voice conversation on its web page (below).

Grok on Mac mini M1, 2026-11-17, everyday-use figures (Q15), load at most 16.
Everyday-use figures: measured on Mac mini M1, the operator's desktop, under its
everyday load (decided 2026-11-04 by Zahary Karadjov). They are not idle-host
figures and are not comparable in absolute terms with the Mac M4 VMP-M2
baseline. The operator decided on 2026-11-17 (Zahary Karadjov): "rerun on
Mac mini M1 under the guard (load at most 16), replacing the overload-time
figures", and dropped the idle Mac M4 Grok deliverable in favour of this
result. The installed Google Chrome 157 (`--chrome`), `end-user` posture
(headed, offscreen window), managed profile `default` (a copy of the
engine's session store, `root`), `--host-mode m1-mini --max-load 16`, one
run per bench invocation:
[results/2026-11-17-m1-mini-browser-grok.md](results/2026-11-17-m1-mini-browser-grok.md)
and its `.json`. All 9 cases accepted (signed in, fake microphone, no
browser CoreAudio IO); 1-minute load 4.23–11.53 before and after the
accepted runs, memory pressure warning or normal. End of speech → first
audible reply: smalltalk 1.06–1.32 s (median 1.08), question 1.18–1.58 s
(1.32), long 1.28–1.78 s (1.64). One attempt was rejected: smalltalk r1's
first attempt took a 0.12 s sound 1.16 s before the end of speech as the
reply (the page's transcript was still "Thinking"), so the bench now
rejects a first audible reply that is not after the end of speech, as the
checker's stage order already did, and the case was run again.

These figures replace the 2026-11-15 ones, which were taken headless at
Mac mini M1 load 24.6–47.9 (smalltalk median 1.18 s, question 1.24 s, long
1.28 s) and whose export was never landed. grok.com's voice control had
changed on 2026-11-15 (an icon button, `aria-label="Voice mode"`,
`data-composer-action="voice"`), and so had voice mode's text box; both
selectors were fixed then (`adapters/grok/selectors.ts`).

ChatGPT on Mac mini M1, 2026-11-17, everyday-use figures (Q15). Everyday-use
figures: measured on Mac mini M1, the operator's desktop, under its everyday
load (decided 2026-11-04 by Zahary Karadjov). They are not idle-host figures
and are not comparable in absolute terms with the Mac M4 VMP-M2 baseline. The
operator approved this bench on 2026-11-17 (Zahary Karadjov): "the light
ChatGPT voice bench on Mac mini M1, in Mac mini M1 everyday-load mode, headless or
minimised, one run at a time, WAV files only, no audio aloud, no
microphone, under the load guard, nothing left running". The same setup as
the Grok rerun above (installed Chrome, `end-user` posture, offscreen
window, a copy of the managed profile `default`, `--host-mode Mac mini M1
--max-load 16`, one run per bench invocation):
[results/2026-11-17-m1-mini-browser-chatgpt.md](results/2026-11-17-m1-mini-browser-chatgpt.md)
and its `.json`. chatgpt.com was signed in, showed no challenge, and
`navigator.webdriver` was false. All 9 cases accepted at the first
attempt (signed in, fake microphone, no browser CoreAudio IO); 1-minute
load 4.08–8.42 before and after the runs. End of speech → first audible
reply: smalltalk 1.32–1.72 s (median 1.58), question 2.00–3.18 s (2.96),
long 2.22–3.00 s (2.58). Voice mode starts from the composer's "Start
Voice" button and ends with "End Voice"; neither of the selectors written
from the help article matched, so both were added
(`adapters/chatgpt/selectors.ts`). The page showed no transcript during
voice mode (`[data-message-author-role]` absent), so the replies' text is
not recorded. The captured reply audio ran 1.06–13.38 s; without a
transcript it is not known whether the shorter ones are whole replies or
end at a pause the turn took as the end, so only the first audible reply
is claimed. The typed-question side channel was not
verified in that run: after the spoken reply no composer was found. A
second check the same day found it: voice mode keeps a hidden copy of its
"Type" box ahead of the shown one, and the check had looked only at the
first match; a question typed into the shown box was answered aloud with
voice mode kept on. The page shows no transcript, so whether the message
joined the conversation is unknown (the check now reports it as unknown,
not false).

Gemini on Mac mini M1, 2026-11-17: not measured. Under option O1 (decided
2026-11-17 by Zahary Karadjov) the operator signed a new managed profile,
`gemini`, in to gemini.google.com in the installed Google Chrome on its own
directory, keeping the whole profile. A read-only probe then opened a
per-run copy in the voice browser (installed Chrome, `end-user` posture):
signed in, but the page offers no Live or voice-conversation control, only
"Dictate (⌘⇧D)", so there is no voice mode to bench. The operator's terms
make that the finding, with no workaround. Desktop Gemini Live is started
from Chrome's own UI, which page automation cannot reach
(`specs/Voice-Backend-System.md`, "Web Interface Grounding"); Gemini Live is
measured through its API instead ("Cloud talker" below). Details: the plan's
VMP-M7 Implementation Details, "Gemini O1: a same-browser sign-in
(2026-11-17)".

## Cloud talker: Gemini Live on Mac mini M1 (VMP-M8): everyday-use figures (2026-11-16)

Everyday-use figures: measured on Mac mini M1, the operator's desktop, under its
everyday load (decided 2026-11-04 by Zahary Karadjov). They are not idle-host
figures and are not comparable in absolute terms with the Mac M4 VMP-M2 baseline.

The `gemini` preset runs the conductor's Gemini Live adapter
(`--talker gemini`, `../conductor/talkers.py` `GeminiTalker`, model
`gemini-2.5-flash-native-audio-preview-09-2025`) over the baseline's four
utterances. It runs only when named (never in `--preset all`), needs the
Gemini key in the environment (`../keys/with-gemini-key`; the bench refuses
the preset without it, and the key goes into no argv or file), and stops on
a quota or rate refusal instead of running the next case into it. A cloud
talker has no host of ours and reports no client count: each run records
`guard.cloud_talker()` in their place, and the talker-host, GPU and client
conditions do not apply to it. That holds only for a run whose configuration
declares the cloud talker and which carries its records: a cloud record in
any other run counts for nothing, so a gpu run keeps every gpu check.
`check_results.py --cloud gemini` checks the export, and without `--cloud`
it rejects a run that carries a cloud record.

```bash
../keys/with-gemini-key -- ./run.sh --preset gemini --repeat 3 --brain none --host-mode m1-mini \
    --attempts 1 --stamp 20261116-m1-gemini2     # run one --utts U --repeat k at a time, as below
./run.sh --summarize --preset gemini --host-mode m1-mini --stamp 20261116-m1-gemini2 \
    --export results/2026-11-16-m1-mini-gemini-live
python3 check_results.py results/2026-11-16-m1-mini-gemini-live.json --cloud gemini --repeat 3 --host-mode m1-mini
```

The run: a fresh Mac mini M1 checkout of agents `187b1317f` with the cloud path
(`.noindex`, its caches in `cache.noindex/`), 19:21-19:25 EET, one
invocation per utterance and repeat with the desktop's load checked before
each, STT on GPU server 2 as in every preset (not in the reply's path):
[results/2026-11-16-m1-mini-gemini-live.md](results/2026-11-16-m1-mini-gemini-live.md)
and its `.json`. 12 of 12 runs accepted, each answered audibly; no quota or
rate refusal; the check passes.

End of speech → first audible reply (seconds, median / p90 / n):

| utterance          | median | p90  | n   | runs             | commit sent → response.created (median) |
| ------------------ | ------ | ---- | --- | ---------------- | --------------------------------------- |
| smalltalk          | 2.48   | 2.70 | 3   | 1.90, 2.76, 2.48 | 1.41                                    |
| question           | 2.06   | 2.08 | 3   | 1.86, 2.06, 2.08 | 1.23                                    |
| long               | 2.06   | 2.53 | 3   | 2.64, 2.06, 1.68 | 1.22                                    |
| bargein (2nd part) | 3.78   | 4.28 | 3   | 3.78, 2.50, 4.40 | 1.98                                    |
| all                | 2.28   | 3.68 | 12  | 1.68-4.40        |                                         |

Per step, from the export's breakdown (medians; single-turn utterances):
true end → VAD pause 0.18-0.22, VAD pause → turn complete (Smart Turn)
0.07-0.08, turn complete → commit sent 0.00, then **commit sent →
response.created 1.22-1.41** (Gemini Live sends nothing before its reply, so
this is the model's own wait; the steps "commit sent → committed" and
"committed → response.created" are empty, and their sum leaves this out),
response.created → first audible audio received 0.47-0.79, received →
audible in playback
0.00-0.03. Gemini stopped talking 0.32-0.34 s after the user started speaking
over it (bargein).

Load beside them (before each run): Mac mini M1's 1-minute load 3.4-5.2
(median 3.8), memory pressure warning in every run (its everyday level;
memory free 34-39 %), swap 8.8-8.9 GB and steady, feed lag at most 0.019 s.

- Gemini Live is slower to the first audible reply than the gpu talker on
  the same desktop: 2.06 s median over the nine single-turn runs against
  1.45 s for the VMP-M3 talker on Mac mini M1 (median over its 36 cases), almost
  all of it in the model's 1.2-1.4 s before its first content.
- A turn split at a pause (the long utterance, and the barge-in's "Never
  mind" part) first got no audible reply: Gemini Live answers only the last
  activity of a split turn, and the conductor paired that reply with the
  first part's request and cut it off as stale. The first 12-run session
  (`20261116-m1-gemini`, not exported to the repository) shows it: none of
  its 6 long and barge-in runs had an audible reply, while all 6 smalltalk
  and question runs did (one more attempt had failed at once on a
  `GeminiTalker` without `session`, also fixed). `GeminiTalker.answers_superseded_requests` (False)
  now makes the conductor drop such unanswered requests
  (`Conductor._supersede_requests`), and the session above ran with that fix
  (`../conductor/tests/test_gemini.py`,
  `test_a_split_turn_gets_the_reply_to_its_last_part`).

## Local talker on Mac mini M1 (Q-local): not measured (2026-11-17)

**The local path is not measured.** One run was made on Mac mini M1
(`smalltalk`, end of speech → first audible reply 1.46 s, n = 1) before the
run was stopped under the operator's terms, because macOS grew its swap. The
operator accepted "not measured" as Q-local's result (decided 2026-11-17 by
Zahary Karadjov). The spec proposal SP9 for `specs/Voice-Backend-System.md`,
"Local Backend Guarantee", keeps a measurement as a requirement before a
local live responder is offered; SP9 is still Proposed and is not approved,
so the spec does not say this yet.

The operator's terms for the run (Q-local, decided 2026-11-17 by Zahary
Karadjov): "Run the bench's `local` preset on Mac mini M1 in everyday-load mode: conductor
and the LFM talker on Mac mini M1, 3 utterances × 3 runs, under the load guard
(load ≤ 16, memory/swap pauses), no audio aloud, no microphone, WAV files
only, nothing left running, model process ended afterwards, checkout
removed. … If memory pressure goes critical or swap is exhausted, stop and
report rather than pushing on."

For it the `local` preset has three utterances, `smalltalk`, `question` and
`long`, each also in the gpu exports, and `check_results.py --local` checks
a `local` export with every check of the gpu matrix (the cases are the
`local` preset's). A local export's title and JSON name the local talker on
the conductor host (`talker_path: local`), and the host its runs record as
the talker host's is the STT host (`stt_host`, `--stt`): the conductor
still sends each turn to GPU server 2's STT.

What happened. The talker (`../talker/run.sh`, LFM2.5-Audio-1.5B 8-bit MLX,
2.3 GB on disk in `~/.cache/agent-harbor/voice-poc/talker/hf`, loaded in
2.5 s, RSS 1.35–1.55 GB) was started at 11:28 EET, and the bench ran one
case at a time, the guard checked before and after each:

```bash
./run.sh --preset local --utts smalltalk --repeat 1 --brain none --host-mode m1-mini --idle-wait 1800 --stamp 20261117-m1-local
```

- Before the talker: load 3.7, memory pressure normal, 56 % free, swap
  9965 of 11264 MB used.
- With the talker loaded, before the first run: pressure warning, 23 %
  free, swap 10500 MB used. The talker's RSS (1.35 GB) does not account
  for the drop; MLX's Metal buffers are not counted in it, and other
  desktop activity was not traced.
- After the first run (`local/base/smalltalk` r1, accepted): pressure
  warning, 27 % free, swap 11083 of **12288** MB: macOS had added a swap
  file (`/System/Volumes/VM/swapfile11`, created 11:29).

A growing swap total is the stop condition the operator set ("swap is
exhausted"), so the bench stopped there, the talker was ended, and nothing
was exported: one run of nine is not a result. When the talker had ended,
memory went back to 52 % free at once and 60 % a minute later, at pressure
normal.

The one run, for the record only (n = 1, not a median): end of speech →
first audible reply 1.46 s; turn complete 0.32 s; the talker's own
`first_audio` 0.91 s and `first_text` 0.40 s, `commit_prefill` 0.38 s for
1.96 s of audio, `context_prefill` 0.22 s; first audio chunk received
1.24 s; received → audible in playback 0.22 s, after the talker trimmed
0.60 s of leading silence. The Mac mini M1 gpu path's `baseline/base/smalltalk`
on the VMP-M3 talker was 1.64 s (1.28–2.18, n = 5;
[results/2026-11-05-m1-mini-gpu-server-002-m3.md](results/2026-11-05-m1-mini-gpu-server-002-m3.md)).

The local path stays unmeasured: Mac mini M1's swap was already near full
(about 10 of 11 GB used), and with the model loaded free memory fell from
56 % to 23 %. The operator accepted "not measured" rather than setting other
terms (another host, or Mac mini M1 with swap headroom), so VMP-M11's findings
table gives the local row as not measured, with this reason.

## VUC-T1: the surface prompts (2026-11-22)

VUC-T1 of `milestones/2026-11-21-Voice-Use-Cases.milestones.org` measures
each surface's context prompt (Voice-Transcription.md § Stage 1) on one
frozen corpus: `vuc_t1_corpus.py` defines 40 identifier-heavy utterances in
each of three contexts (call brief, review page, dictation), each with its
expected identifiers and its context's prompt material (the brief's lines,
the screen's OCR lines, the workspace vocabulary). The review page is
`stt_prompt_bench.SCREENS` and `utterances()` themselves, imported, so its
own-prompt condition can reproduce the STT prompt bench above (F8: exact
WER 0.49, identifier recall 0.27). Every WAV's sha256, text, context and
expected identifiers are in
[corpora/vuc-t1-manifest.json](corpora/vuc-t1-manifest.json), committed
before any run; the WAVs are in `~/vuc-work.noindex/t1/wavs`
(`VUC_T1_WAVS`; `python3 vuc_t1_corpus.py --restore` re-makes them and
checks their hashes).

`vuc_t1_bench.py` runs each context under three conditions (no prompt, its
own prompt, the next context's prompt) with stt_prompt_bench's scoring;
`--dry-run` checks the corpus against the manifest and opens no connection,
and a run refuses (exit 3) while voice-stt does not answer; it starts no
service. Pre-registered threshold (approved 2026-11-22 by Zahary
Karadjov): 40 utterances per context × 3, and the review page's own prompt
within ±0.05 of F8's WER and recall. `check_vuc_t1_results.py` checks an
export (exit 0: valid and F8 reproduced; 2: valid, F8 not reproduced).

```sh
./run.sh vuc-t1 --dry-run
./run.sh vuc-t1 --repeat 3 --export results/<date>-m4-vuc-t1
python3 check_vuc_t1_results.py results/<date>-m4-vuc-t1.json
```

Run on 2026-11-22 from Mac mini M1 under its everyday load, after the operator
restored voice-stt on GPU server 2 (his Q1 answer of 2026-11-22): the
review page's own prompt gives exact WER 0.486 and identifier recall 0.268,
reproducing F8 (**PASS**); the call brief's own prompt cuts exact WER from
0.555 to 0.344 and the dictation vocabulary from 0.451 to 0.216. Results:
[results/2026-11-22-m1-mini-vuc-t1.md](results/2026-11-22-m1-mini-vuc-t1.md)
(`check_vuc_t1_results.py results/2026-11-22-m1-mini-vuc-t1.json --host-mode m1-mini`).

## End of input for a read-back (VUC-R2): everyday-use figures (2026-11-22)

<!-- cspell:ignore endsil prereg -->

Everyday-use figures: measured on Mac mini M1, the operator's desktop, under its
everyday load (decided 2026-11-04 by Zahary Karadjov). Results:
[results/2026-11-22-m1-mini-end-silence.md](results/2026-11-22-m1-mini-end-silence.md)
(`check_end_silence_results.py`).

A read-back comes at the end of the user's input: the surface's explicit
end, or a silence of `end_silence_ms`, whichever comes first
(`specs/Voice-Read-Back.md`, "When the Read-Back Comes").
`end_silence_bench.py` measures the silence half with the conductor's own
VAD: one `TurnDetector` in mode `off` per value (Silero, `stop_secs =
end_silence_ms / 1000`), all fed the same 20 ms frames in real time. Two
corpora: the 44-pause turn corpus above (regenerated: all 50 WAVs have the
2026-11-05 export's sha256) and a 40-utterance dictation corpus of review
feedback and task specifications with 80 thinking pauses of 1-3 s. Both, the
metrics and the pick rule were pre-registered in `end_silence_prereg.json`
before the run. Four runs (each corpus twice, every value at once), Mac mini M1's
1-minute load 4.4-9.7, memory pressure warning, 41-46 % free, no guard pause.

```bash
python3 end_silence_bench.py make-corpus --freeze   # once, then commit end_silence_prereg.json
python3 end_silence_bench.py run --stamp 20261122-m1-endsil --repeat 2
python3 end_silence_bench.py export --stamp 20261122-m1-endsil --export results/2026-11-22-m1-mini-end-silence
python3 check_end_silence_results.py results/2026-11-22-m1-mini-end-silence.json
```

(Run with the conductor venv's python; `LATENCY_CACHE` under a `.noindex`
folder on Mac mini M1.)

| end_silence_ms | turn: early read-backs (of 44) | dictation: early read-backs (of 80) | extra wait median [p10, p90] (s) |
| -------------- | ------------------------------ | ----------------------------------- | -------------------------------- |
| 1000           | 11                             | 80                                  | 1.01 [0.99, 1.06]                |
| 1250           | 11                             | 65                                  | 1.27 [1.26, 1.32]                |
| 1500           | 0                              | 64                                  | 1.53 [1.51, 1.58]                |
| 1750           | 0                              | 52                                  | 1.79 [1.77, 1.83]                |
| 2000           | 0                              | 48                                  | 2.02 [2.00, 2.07]                |
| 2500           | 0                              | 32                                  | 2.53 [2.50, 2.57]                |
| 3000           | 0                              | 16                                  | 3.04 [3.02, 3.09]                |

- **Picked: `end_silence_ms = 1500`**, the smallest value with at most 1
  early read-back over the 44 pauses (the pre-registered threshold, approved
  2026-11-22 by Zahary Karadjov). The extra wait's median is the value
  plus 0.01-0.04 s, its p90 the value plus 0.06-0.09 s.
- The VAD hears more silence than was inserted: every 1200 ms pause still
  ends the input at 1250 ms, and one 1000 ms dictation pause does too.
- The dictation corpus disagrees at every value: at 1500 ms 64 of its 80
  pauses end the input (every pause of 1.5 s or more), and even at 3000 ms
  the 16 pauses of 3 s do. The silence rule alone does not serve dictation
  with thinking pauses; the pick does not change.
- Every count was identical in both runs of each corpus. The waits are the
  turn corpus's; the dictation corpus's agree within 0.01 s (the export).

## Next

1. Done on Mac M4 (above): on an idle conductor host the talker is the wait.
   Keep contexts ≤ 4000 tokens: the talker answers up to about 4000 and its
   failures above that are now clean, so they no longer reach later runs
   (VMP-M6a, "Context limit" above).
2. Done in VMP-M3 (below): the talker trims its replies' leading silence and
   starts speaking sooner (shorter first audio chunks).
3. Done in VMP-M4 (above, "Turn end"): Smart Turn runs on a worker thread
   off the event loop, as a gate or a veto. Still open: its latency on an
   idle Mac M4, and a turn-end model that does better than Smart Turn v3 on
   mid-sentence pauses.
4. Done in VMP-M5 (above): the brain gets the stable partial at once, and
   `/v1/brain/events` amends or cancels the request in flight when the final
   transcript differs. Measured on Mac mini M1 on 2026-11-14 ("On Mac mini M1"
   above): early partials did not shorten the brain's answer there, and
   pre-fetched workspace facts did (2.6 and 3.8 s median). The idle Mac M4
   measurement is not planned: the plan retired it as superseded by the
   Mac mini M1 run. Still open: a fast first stage (a quick LLM that decides
   "work or nothing" in < 1 s before the agent runs).
5. Done in VMP-M6 (conductor `--screen`): screen context goes to the talker
   as mid-session items while the user is silent and the talker idle, not in
   the instructions; the identifiers go to STT as its prompt (above).
