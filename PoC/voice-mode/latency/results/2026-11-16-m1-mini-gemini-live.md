# Latency bench: m1-mini conductor, generativelanguage.googleapis.com talker

<!-- cspell:ignore bargein nosmart minicpm -->

Bench session `20261116-m1-gemini2`, exported 2026-11-16T19:30:04+0200. Every run, accepted or rejected, with the load of both hosts: [2026-11-16-m1-mini-gemini-live.json](2026-11-16-m1-mini-gemini-live.json) (validated by `check_results.py` --host-mode m1-mini).

**Everyday-use figures: measured on m1-mini, the operator's desktop, under its everyday load (decided 2026-11-04 by Zahary Karadjov). They are not idle-host figures and are not comparable in absolute terms with the m4 VMP-M2 baseline.**

## Measurement validity

A run counts only when (`guard.IdleThreshold`, README.md "Measurement validity"):

- conductor host (m1-mini, everyday mode, `guard.EverydayThreshold`): its load average, memory pressure and feed lag are recorded before and after every run, and no limit applies to them; a run is discarded only when it fails outright;
- talker host: its 1-min load average is recorded before and after every run, with no limit (decided 2026-11-07 by Zahary Karadjov; "Load per run" below), and every GPU ≤ 10 % busy before the run;
- talker: no client before the run, at most 1 (the conductor) during it.

- talker: not still recovering from an earlier run's GPU out-of-memory (no `oom_recovery` or `replay` during the run, unless one of the run's own replies ran out of memory).

12 accepted runs, 0 rejected attempts (run again).

Cloud talker (gemini): the talker-host, GPU and client conditions above do not apply to its runs; it has no host of ours and reports no client count (`guard.CLOUD_TALKERS`). Its protocol has no commit acknowledgement, so "commit sent → committed" and "committed → response.created" are empty below and the wait between them is outside the steps' sum: end → audible is the measure.

Talker deploys the accepted runs used (GET /health before each run):

- cloud talker gemini (gemini:gemini-2.5-flash-native-audio-preview-09-2025; no /health, no talker host): 12 runs

Load of the accepted runs, median (range):

| preset | runs | conductor load before | after            | memory pressure | memory free % | talker host load before | after | GPU 0 / 1 util before % | talker clients | feed lag s          |
| ------ | ---- | --------------------- | ---------------- | --------------- | ------------- | ----------------------- | ----- | ----------------------- | -------------- | ------------------- |
| gemini | 12   | 3.79 (3.38–5.20)      | 3.84 (3.41–5.20) | warning         | 36 (34–39)    | –                       | –     | –                       | None           | 0.000 (0.000–0.019) |

## Load per run

Each accepted run's 1-minute load average, the conductor host's beside the talker host's (gpu-server-002, no limit in this mode; – for a cloud talker, which has no host of ours):

| run                                          | conductor load before | after | memory pressure before / after | talker host load before | after |
| -------------------------------------------- | --------------------- | ----- | ------------------------------ | ----------------------- | ----- |
| 20261116-m1-gemini2-gemini-base-smalltalk-r1 | 3.76                  | 3.65  | warning / warning              | –                       | –     |
| 20261116-m1-gemini2-gemini-base-question-r1  | 3.75                  | 3.53  | warning / warning              | –                       | –     |
| 20261116-m1-gemini2-gemini-base-long-r1      | 3.81                  | 4.45  | warning / warning              | –                       | –     |
| 20261116-m1-gemini2-gemini-base-bargein-r1   | 4.45                  | 5.20  | warning / warning              | –                       | –     |
| 20261116-m1-gemini2-gemini-base-smalltalk-r2 | 5.20                  | 4.51  | warning / warning              | –                       | –     |
| 20261116-m1-gemini2-gemini-base-question-r2  | 4.51                  | 4.58  | warning / warning              | –                       | –     |
| 20261116-m1-gemini2-gemini-base-long-r2      | 4.58                  | 4.02  | warning / warning              | –                       | –     |
| 20261116-m1-gemini2-gemini-base-bargein-r2   | 3.85                  | 3.67  | warning / warning              | –                       | –     |
| 20261116-m1-gemini2-gemini-base-smalltalk-r3 | 3.46                  | 3.63  | warning / warning              | –                       | –     |
| 20261116-m1-gemini2-gemini-base-question-r3  | 3.63                  | 3.45  | warning / warning              | –                       | –     |
| 20261116-m1-gemini2-gemini-base-long-r3      | 3.49                  | 3.41  | warning / warning              | –                       | –     |
| 20261116-m1-gemini2-gemini-base-bargein-r3   | 3.38                  | 4.35  | warning / warning              | –                       | –     |

## End of speech → first audible reply, per stage

Median seconds of each step from the **true end of speech**, over the accepted runs (n = runs with an audible reply):

| preset / variant / utterance | n   | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | sum  | end → audible (median) |
| ---------------------------- | --- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ---- | ---------------------- |
| gemini/base/bargein          | 3/3 | 0.28                 | 0.07                                   | 0.00                        | –                       | –                            | 0.81                                            | 0.03                           | 1.19 | 3.78                   |
| gemini/base/long             | 3/3 | 0.20                 | 0.07                                   | 0.00                        | –                       | –                            | 0.47                                            | 0.01                           | 0.76 | 2.06                   |
| gemini/base/question         | 3/3 | 0.22                 | 0.08                                   | 0.00                        | –                       | –                            | 0.47                                            | 0.00                           | 0.77 | 2.06                   |
| gemini/base/smalltalk        | 3/3 | 0.18                 | 0.08                                   | 0.00                        | –                       | –                            | 0.79                                            | 0.03                           | 1.08 | 2.48                   |

## Per preset (median / p90)

### gemini

Gemini Live through the conductor's GeminiTalker (a cloud talker: no talker host or client count to record; the key from ../keys/with-gemini-key); runs only when named

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | --------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| –       | bargein   | 3   | None             | 0.00 / 0.02  | 0.28 / 0.29 | 0.35 / 0.37   | 0.35 / 0.37 | –         | 2.33 / 3.31      | 3.03 / 3.45 | 3.75 / 4.25      | 3.78 / 4.28      | 1.02 / 1.03 | –               | –          | –          | –            |
| –       | long      | 3   | None             | 0.00 / 0.01  | 0.20 / 0.20 | 0.27 / 0.27   | 0.27 / 0.27 | –         | 1.49 / 1.72      | 1.49 / 1.72 | 2.05 / 2.51      | 2.06 / 2.53      | 0.96 / 1.09 | –               | –          | –          | –            |
| –       | question  | 3   | None             | 0.00 / 0.00  | 0.22 / 0.22 | 0.30 / 0.30   | 0.30 / 0.30 | –         | 1.52 / 1.60      | 1.52 / 1.60 | 2.03 / 2.07      | 2.06 / 2.08      | 1.07 / 1.15 | –               | –          | –          | –            |
| –       | smalltalk | 3   | None             | 0.00 / 0.00  | 0.18 / 0.18 | 0.26 / 0.26   | 0.26 / 0.26 | –         | 1.68 / 1.89      | 1.68 / 1.89 | 2.45 / 2.68      | 2.48 / 2.70      | 0.85 / 0.87 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| –       | bargein   | 0.28 (24%)           | 0.07 (6%)                              | 0.00 (0%)                   | –                       | –                            | 0.81 (68%)                                      | 0.03 (2%)                      | 1.19  |
| –       | long      | 0.20 (27%)           | 0.07 (10%)                             | 0.00 (0%)                   | –                       | –                            | 0.47 (62%)                                      | 0.01 (2%)                      | 0.76  |
| –       | question  | 0.22 (28%)           | 0.08 (10%)                             | 0.00 (0%)                   | –                       | –                            | 0.47 (61%)                                      | 0.00 (1%)                      | 0.77  |
| –       | smalltalk | 0.18 (17%)           | 0.08 (7%)                              | 0.00 (0%)                   | –                       | –                            | 0.79 (73%)                                      | 0.03 (3%)                      | 1.08  |

- gemini / bargein: the talker stops 0.32 / 0.34 s after the user starts speaking over it
