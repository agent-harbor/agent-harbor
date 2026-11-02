# Latency bench for the talker + brain conductor

<!-- cspell:ignore afconvert bargein deepdml nosmart -->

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
./run.sh --preset all --repeat 5 --stamp <stamp>  # resume: runs that succeeded are skipped
./run.sh --summarize [--summary-max-load 40]      # rewrite the summary from the saved runs
./run.sh --preset context --dry-run               # the conductor command lines only
```

It reuses the conductor's environment (`../flake.nix` through `../dev-shell.sh`, the
conductor's venv). Results go to `~/.cache/agent-harbor/voice-poc/latency/`
(`results/runs/<stamp>-<preset>-<variant>-<utterance>-r<k>.{json,log,wav}`,
`results/summary.md`). Each run's JSON also records the Mac's load average
and memory pressure before and after it, and how far the conductor's
real-time feeding fell behind (`feed_lag_max`). Before each run the bench
waits (up to 30 min) for the talker to listen, so a talker redeploy pauses the
bench instead of failing runs.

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
| `local`               | the talker on this Mac (skipped when nothing listens on :8770)   | smalltalk, question       |

The gpu path is the talker at `ws://gpu-server-002.home.arpa:8770`
(MiniCPM-o 4.5) and STT at `http://gpu-server-002.home.arpa:8771`
(`deepdml/faster-whisper-large-v3-turbo-ct2`). Screen text is a code file
(the conductor's own source), a terminal session and the repository's file
list, cut to ~4 characters per token. Prefill support is detected by
connecting with `x_prefill: incremental` and checking the echo in
`session.updated`; incremental presets are skipped when the talker does not
echo it.

## Measured (2026-11-02)

200 runs (5 repeats of every preset; `local` skipped: no local talker),
M1 Pro conductor, gpu-server-002 talker and STT, brain = Claude Code over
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

Each partial takes ~0.25 s on gpu-server-002. With partials every 0.5 s a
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

## Next

1. Rerun the matrix with the conductor on an idle host (the Mac's load made
   Smart Turn and feeding lag the largest and noisiest stage), and keep
   contexts ≤ 2000 tokens until the talker survives 8000 (`oom_recovery`).
2. Trim the reply's leading silence in the talker (0.25–0.45 s of every
   reply) or start playback at the first audible sample.
3. Move Smart Turn off the conductor's event loop (thread/process) or run it
   at the VAD pause on a faster host; consider ending the turn on the VAD
   alone and letting Smart Turn only veto.
4. Feed the brain from partials by default (a usable transcript exists ~1 s
   before the final), and give the brain what early mode needs: a
   cancellable `/v1/brain/events` (a correction or "confirmed" event that
   cancels or amends the in-flight prompt instead of queueing behind it), and
   a fast first stage (a quick LLM that decides "work or nothing" in < 1 s
   before the agent runs).
5. Put screen context in mid-session items while the user is silent, not in
   the instructions.
