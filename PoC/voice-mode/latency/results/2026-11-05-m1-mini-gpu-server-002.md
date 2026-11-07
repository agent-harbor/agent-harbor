# Latency bench: m1-mini conductor, gpu-server-002.home.arpa talker

<!-- cspell:ignore bargein nosmart -->

Bench session `20261105-m1-base`, exported 2026-11-06T12:03:30+0200. Every run, accepted or rejected, with the load of both hosts: [2026-11-05-m1-mini-gpu-server-002.json](2026-11-05-m1-mini-gpu-server-002.json) (validated by `check_results.py` --host-mode m1-mini).

**Everyday-use figures: measured on m1-mini, the operator's desktop, under its everyday load (decided 2026-11-04 by Zahary Karadjov). They are not idle-host figures and are not comparable in absolute terms with the m4 VMP-M2 baseline.**

## Measurement validity

A run counts only when (`guard.IdleThreshold`, README.md "Measurement validity"):

- conductor host (m1-mini, everyday mode, `guard.EverydayThreshold`): its load average, memory pressure and feed lag are recorded before and after every run, and no limit applies to them; a run is discarded only when it fails outright;
- talker host: 1-min load average ≤ 1 × CPUs before and after, every GPU ≤ 10 % busy before the run;
- talker: no client before the run, at most 1 (the conductor) during it.

- talker: not still recovering from an earlier run's GPU out-of-memory (no `oom_recovery` or `replay` during the run, unless one of the run's own replies ran out of memory).

200 accepted runs, 26 rejected attempts (run again).

Out of GPU memory (a finding, not a rejection): in 18 accepted runs a talker reply failed with CUDA OOM, and 0 of them still answered audibly (context-update/upd8000/question, context/ctx8000/question, incremental-context/commit-ctx8000/question, incremental-context/incremental-ctx8000/question). The runs after them that found the talker recovering were rejected and run again.

Rejections by reason (a rejected attempt can have several):

- talker host load after N > N: 15
- talker recovered from an earlier run's GPU out-of-memory during the run (N OOM recoveries, N replays): 11

Talker deploys the accepted runs used (GET /health before each run):

- not reported (a talker older than VMP-M3): 200 runs

Load of the accepted runs, median (range):

| preset              | runs | conductor load before | after               | memory pressure | memory free % | talker host load before | after              | GPU 0 / 1 util before % | talker clients | feed lag s          |
| ------------------- | ---- | --------------------- | ------------------- | --------------- | ------------- | ----------------------- | ------------------ | ----------------------- | -------------- | ------------------- |
| baseline            | 20   | 10.85 (4.74–19.24)    | 11.05 (5.00–20.70)  | warning         | 30 (28–38)    | 18.68 (9.82–23.12)      | 18.25 (9.41–22.82) | 0 (0–0)                 | 1              | 0.102 (0.065–0.965) |
| brain-early         | 10   | 11.86 (7.41–17.09)    | 11.76 (7.09–17.09)  | warning         | 30 (29–36)    | 13.25 (7.48–20.80)      | 12.62 (8.02–19.15) | 0 (0–0)                 | 1              | 0.077 (0.063–0.504) |
| context             | 20   | 12.82 (5.98–17.75)    | 13.14 (5.98–17.75)  | warning         | 30 (29–37)    | 12.39 (7.08–22.14)      | 12.24 (7.08–22.14) | 0 (0–0)                 | 1              | 0.092 (0.062–0.585) |
| context-update      | 15   | 13.64 (9.69–18.81)    | 13.71 (9.02–18.81)  | warning         | 30 (29–36)    | 12.10 (7.24–23.49)      | 12.39 (7.06–23.27) | 0 (0–0)                 | 1              | 0.119 (0.050–0.408) |
| incremental         | 45   | 14.87 (5.64–29.18)    | 15.08 (6.18–29.18)  | warning         | 30 (28–40)    | 13.55 (6.42–23.93)      | 13.55 (6.42–23.71) | 0 (0–0)                 | 1              | 0.231 (0.053–1.822) |
| incremental-context | 20   | 16.21 (10.81–22.80)   | 16.11 (11.44–22.80) | warning         | 32 (28–39)    | 13.63 (7.90–20.56)      | 13.84 (8.50–20.81) | 0 (0–0)                 | 1              | 0.164 (0.047–0.558) |
| partials            | 30   | 12.44 (6.12–18.53)    | 12.44 (6.78–18.53)  | warning         | 31 (29–39)    | 12.91 (8.55–21.31)      | 13.16 (7.48–21.20) | 0 (0–0)                 | 1              | 0.124 (0.064–0.623) |
| vad                 | 40   | 11.22 (6.47–20.70)    | 11.22 (6.12–18.92)  | warning         | 31 (28–40)    | 15.04 (8.88–22.06)      | 14.29 (8.88–21.54) | 0 (0–0)                 | 1              | 0.053 (0.000–0.808) |

## End of speech → first audible reply, per stage

Median seconds of each step from the **true end of speech**, over the accepted runs (n = runs with an audible reply):

| preset / variant / utterance                     | n   | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | sum  | end → audible (median) |
| ------------------------------------------------ | --- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ---- | ---------------------- |
| baseline/base/bargein                            | 5/5 | 0.28                 | 0.22                                   | 0.00                        | 0.01                    | 0.00                         | 0.77                                            | 0.43                           | 1.71 | 1.80                   |
| baseline/base/long                               | 5/5 | 0.20                 | 0.22                                   | 0.00                        | 0.01                    | 0.00                         | 1.17                                            | 0.29                           | 1.90 | 2.00                   |
| baseline/base/question                           | 5/5 | 0.22                 | 0.09                                   | 0.00                        | 0.01                    | 0.00                         | 1.01                                            | 0.29                           | 1.62 | 1.84                   |
| baseline/base/smalltalk                          | 5/5 | 0.18                 | 0.35                                   | 0.00                        | 0.01                    | 0.00                         | 1.12                                            | 0.41                           | 2.07 | 2.26                   |
| brain-early/early/question                       | 5/5 | 0.22                 | 0.10                                   | 0.00                        | 0.01                    | 0.00                         | 0.86                                            | 0.28                           | 1.47 | 1.56                   |
| brain-early/late/question                        | 5/5 | 0.22                 | 0.09                                   | 0.00                        | 0.01                    | 0.00                         | 1.02                                            | 0.37                           | 1.72 | 1.74                   |
| context/ctx0/question                            | 5/5 | 0.22                 | 0.09                                   | 0.00                        | 0.01                    | 0.00                         | 0.88                                            | 0.31                           | 1.51 | 1.65                   |
| context/ctx2000/question                         | 5/5 | 0.22                 | 0.09                                   | 0.00                        | 0.01                    | 0.00                         | 1.51                                            | 0.43                           | 2.25 | 2.40                   |
| context/ctx500/question                          | 5/5 | 0.22                 | 0.12                                   | 0.00                        | 0.02                    | 0.00                         | 0.95                                            | 0.28                           | 1.59 | 1.88                   |
| context/ctx8000/question                         | 1/5 | 0.22                 | 0.11                                   | 0.00                        | 0.01                    | 0.00                         | 3.52                                            | 0.26                           | 4.12 | 4.46                   |
| context-update/upd2000/question                  | 5/5 | 0.22                 | 0.14                                   | 0.00                        | 0.01                    | 0.00                         | 0.93                                            | 0.31                           | 1.61 | 1.76                   |
| context-update/upd500/question                   | 5/5 | 0.22                 | 0.32                                   | 0.00                        | 0.02                    | 0.00                         | 0.88                                            | 0.29                           | 1.74 | 1.73                   |
| context-update/upd8000/question                  | 0/5 | 0.22                 | 0.10                                   | 0.00                        | 0.01                    | 0.00                         | –                                               | –                              | –    | –                      |
| incremental/commit/long                          | 5/5 | 0.20                 | 0.29                                   | 0.00                        | 0.03                    | 0.00                         | 1.09                                            | 0.29                           | 1.89 | 2.10                   |
| incremental/commit/question                      | 5/5 | 0.22                 | 0.09                                   | 0.00                        | 0.01                    | 0.00                         | 0.94                                            | 0.25                           | 1.50 | 1.84                   |
| incremental/commit/smalltalk                     | 5/5 | 0.18                 | 0.41                                   | 0.00                        | 0.06                    | 0.00                         | 0.87                                            | 0.33                           | 1.84 | 1.79                   |
| incremental/incremental/long                     | 5/5 | 0.20                 | 0.33                                   | 0.00                        | 0.02                    | 0.00                         | 0.92                                            | 0.31                           | 1.79 | 2.08                   |
| incremental/incremental/question                 | 5/5 | 0.22                 | 0.33                                   | 0.00                        | 0.02                    | 0.00                         | 0.55                                            | 0.16                           | 1.27 | 1.52                   |
| incremental/incremental/smalltalk                | 5/5 | 0.18                 | 0.25                                   | 0.00                        | 0.01                    | 0.00                         | 0.84                                            | 0.41                           | 1.69 | 1.83                   |
| incremental/incremental-p0.5/long                | 5/5 | 0.20                 | 0.20                                   | 0.00                        | 0.01                    | 0.00                         | 0.75                                            | 0.29                           | 1.45 | 1.42                   |
| incremental/incremental-p0.5/question            | 5/5 | 0.22                 | 0.10                                   | 0.00                        | 0.01                    | 0.00                         | 0.79                                            | 0.30                           | 1.42 | 1.46                   |
| incremental/incremental-p0.5/smalltalk           | 5/5 | 0.18                 | 0.19                                   | 0.00                        | 0.01                    | 0.00                         | 0.78                                            | 0.47                           | 1.63 | 1.78                   |
| incremental-context/commit-ctx2000/question      | 5/5 | 0.22                 | 0.24                                   | 0.00                        | 0.02                    | 0.00                         | 1.46                                            | 0.30                           | 2.24 | 2.22                   |
| incremental-context/commit-ctx8000/question      | 1/5 | 0.22                 | 0.39                                   | 0.00                        | 0.04                    | 0.00                         | 3.49                                            | 0.31                           | 4.46 | 4.62                   |
| incremental-context/incremental-ctx2000/question | 5/5 | 0.22                 | 0.12                                   | 0.00                        | 0.01                    | 0.00                         | 1.11                                            | 0.34                           | 1.80 | 1.78                   |
| incremental-context/incremental-ctx8000/question | 0/5 | 0.22                 | 0.12                                   | 0.00                        | 0.01                    | 0.00                         | –                                               | –                              | –    | –                      |
| partials/p0.0/long                               | 5/5 | 0.20                 | 0.09                                   | 0.00                        | 0.01                    | 0.00                         | 1.11                                            | 0.30                           | 1.70 | 1.72                   |
| partials/p0.0/question                           | 5/5 | 0.22                 | 0.13                                   | 0.00                        | 0.01                    | 0.00                         | 1.01                                            | 0.27                           | 1.64 | 1.72                   |
| partials/p0.5/long                               | 5/5 | 0.20                 | 0.44                                   | 0.00                        | 0.02                    | 0.00                         | 1.44                                            | 0.29                           | 2.40 | 2.30                   |
| partials/p0.5/question                           | 5/5 | 0.22                 | 0.09                                   | 0.00                        | 0.01                    | 0.00                         | 0.89                                            | 0.41                           | 1.62 | 1.78                   |
| partials/p1.0/long                               | 5/5 | 0.20                 | 0.10                                   | 0.00                        | 0.01                    | 0.00                         | 1.28                                            | 0.44                           | 2.03 | 2.16                   |
| partials/p1.0/question                           | 5/5 | 0.22                 | 0.12                                   | 0.00                        | 0.01                    | 0.00                         | 1.05                                            | 0.30                           | 1.70 | 1.66                   |
| vad/vad0.2-nosmart/question                      | 5/5 | 0.22                 | 0.00                                   | 0.00                        | 0.01                    | 0.00                         | 0.98                                            | 0.41                           | 1.63 | 1.72                   |
| vad/vad0.2-nosmart/smalltalk                     | 5/5 | 0.18                 | 0.00                                   | 0.00                        | 0.01                    | 0.00                         | 0.99                                            | 0.37                           | 1.55 | 1.58                   |
| vad/vad0.2-smart/question                        | 5/5 | 0.22                 | 0.09                                   | 0.00                        | 0.01                    | 0.00                         | 0.97                                            | 0.33                           | 1.62 | 1.72                   |
| vad/vad0.2-smart/smalltalk                       | 5/5 | 0.18                 | 0.10                                   | 0.00                        | 0.01                    | 0.00                         | 1.01                                            | 0.37                           | 1.67 | 1.86                   |
| vad/vad0.4-nosmart/question                      | 5/5 | 0.40                 | 0.00                                   | 0.00                        | 0.01                    | 0.00                         | 1.01                                            | 0.30                           | 1.72 | 1.76                   |
| vad/vad0.4-nosmart/smalltalk                     | 5/5 | 0.38                 | 0.00                                   | 0.00                        | 0.03                    | 0.00                         | 0.96                                            | 0.42                           | 1.80 | 1.78                   |
| vad/vad0.4-smart/question                        | 5/5 | 0.40                 | 0.08                                   | 0.00                        | 0.01                    | 0.00                         | 0.95                                            | 0.27                           | 1.71 | 1.74                   |
| vad/vad0.4-smart/smalltalk                       | 5/5 | 0.38                 | 0.09                                   | 0.00                        | 0.01                    | 0.00                         | 1.00                                            | 0.31                           | 1.78 | 1.86                   |

## Per preset (median / p90)

### baseline

gpu talker, commit prefill, no partials, no context, VAD 0.2 s + Smart Turn, brain on

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| –       | bargein   | 5   | commit           | 0.24 / 0.55  | 0.28 / 0.30 | 0.50 / 0.76   | 0.50 / 0.76 | 0.51 / 0.78 | 0.51 / 0.78      | 1.33 / 1.80 | 1.35 / 1.82      | 1.80 / 2.17      | 0.75 / 1.02 | –               | –          | –          | –            |
| –       | long      | 5   | commit           | 0.35 / 0.73  | 0.20 / 0.20 | 0.42 / 0.87   | 0.42 / 0.88 | 0.43 / 0.97 | 0.43 / 0.97      | 1.61 / 2.10 | 1.63 / 2.11      | 2.00 / 2.38      | 0.84 / 1.33 | –               | –          | –          | –            |
| –       | question  | 5   | commit           | 0.08 / 0.10  | 0.22 / 0.22 | 0.31 / 0.33   | 0.31 / 0.33 | 0.32 / 0.34 | 0.32 / 0.34      | 1.34 / 2.75 | 1.36 / 2.76      | 1.84 / 3.17      | 0.63 / 0.72 | –               | –          | –          | –            |
| –       | smalltalk | 5   | commit           | 0.33 / 0.58  | 0.18 / 0.18 | 0.53 / 0.73   | 0.53 / 0.73 | 0.54 / 0.80 | 0.54 / 0.80      | 1.81 / 2.86 | 1.82 / 2.88      | 2.26 / 3.26      | 0.80 / 1.07 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| –       | bargein   | 0.28 (16%)           | 0.22 (13%)                             | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 0.77 (45%)                                      | 0.43 (25%)                     | 1.71  |
| –       | long      | 0.20 (11%)           | 0.22 (12%)                             | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 1.17 (62%)                                      | 0.29 (15%)                     | 1.90  |
| –       | question  | 0.22 (14%)           | 0.09 (6%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 1.01 (63%)                                      | 0.29 (18%)                     | 1.62  |
| –       | smalltalk | 0.18 (9%)            | 0.35 (17%)                             | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 1.12 (54%)                                      | 0.41 (20%)                     | 2.07  |

- baseline / bargein: the talker stops 0.32 / 0.34 s after the user starts speaking over it
- baseline / bargein: talker timing (median / p90 s, count): cancel_received 1.80 / 3.93 (10); commit_prefill 0.17 / 0.39 (15); context_prefill 0.16 / 0.23 (5); first_audio 0.98 / 1.57 (10); first_text 0.98 / 1.57 (10); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.17 / 0.39 (15)
- baseline / long: talker timing (median / p90 s, count): cancel_received 0.14 / 0.27 (10); commit_prefill 0.44 / 0.62 (15); context_prefill 0.16 / 0.20 (5); first_audio 1.19 / 1.30 (5); first_text 1.19 / 1.30 (5); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.44 / 0.61 (15)
- baseline / question: talker timing (median / p90 s, count): commit_prefill 0.35 / 0.49 (5); context_prefill 0.15 / 0.19 (5); first_audio 1.00 / 2.43 (5); first_text 1.00 / 2.43 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.35 / 0.49 (5)
- baseline / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.34 / 0.62 (5); context_prefill 0.21 / 0.25 (5); first_audio 1.10 / 2.39 (5); first_text 1.10 / 2.39 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.34 / 0.61 (5)

### brain-early

partials every 0.5 s, the stable partial goes to the brain early

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| early   | question  | 5   | commit           | 0.08 / 0.32  | 0.22 / 0.22 | 0.32 / 0.54   | 0.32 / 0.54 | 0.33 / 0.57 | 0.33 / 0.57      | 1.34 / 1.36 | 1.35 / 1.37      | 1.56 / 1.63      | 0.70 / 0.83 | 0.06 / 0.13     | –          | –          | –            |
| late    | question  | 5   | commit           | 0.07 / 0.40  | 0.22 / 0.22 | 0.31 / 0.60   | 0.31 / 0.60 | 0.32 / 0.65 | 0.32 / 0.65      | 1.46 / 1.66 | 1.47 / 1.67      | 1.74 / 2.11      | 0.63 / 0.92 | 0.07 / 0.12     | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| early   | question  | 0.22 (15%)           | 0.10 (7%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.86 (59%)                                      | 0.28 (19%)                     | 1.47  |
| late    | question  | 0.22 (13%)           | 0.09 (5%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 1.02 (60%)                                      | 0.37 (22%)                     | 1.72  |

- early / question: 15 partials, latency 0.25 / 0.32 s
- early / question: talker timing (median / p90 s, count): commit_prefill 0.34 / 0.44 (5); context_prefill 0.15 / 0.15 (5); first_audio 0.86 / 0.97 (5); first_text 0.86 / 0.97 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.34 / 0.44 (5)
- late / question: 15 partials, latency 0.25 / 0.34 s
- late / question: talker timing (median / p90 s, count): commit_prefill 0.34 / 0.39 (5); context_prefill 0.15 / 0.16 (5); first_audio 1.04 / 1.12 (5); first_text 1.04 / 1.12 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.34 / 0.39 (5)

### context

screen context of ~0/500/2000/8000 tokens in the talker's instructions

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| ctx0    | question  | 5   | commit           | 0.08 / 0.23  | 0.22 / 0.22 | 0.31 / 0.45   | 0.31 / 0.46 | 0.32 / 0.47 | 0.32 / 0.47      | 1.41 / 2.16 | 1.43 / 2.17      | 1.65 / 2.95      | 0.73 / 0.79 | –               | –          | –          | –            |
| ctx2000 | question  | 5   | commit           | 0.07 / 0.45  | 0.22 / 0.22 | 0.31 / 0.64   | 0.31 / 0.65 | 0.32 / 0.71 | 0.32 / 0.71      | 2.07 / 2.16 | 2.08 / 2.17      | 2.40 / 2.59      | 0.84 / 1.08 | –               | –          | –          | –            |
| ctx500  | question  | 5   | commit           | 0.10 / 0.46  | 0.22 / 0.22 | 0.34 / 0.65   | 0.34 / 0.65 | 0.35 / 0.72 | 0.35 / 0.72      | 1.71 / 1.94 | 1.72 / 1.95      | 1.88 / 2.42      | 0.90 / 0.99 | –               | –          | –          | –            |
| ctx8000 | question  | 5   | commit           | 0.09 / 0.52  | 0.22 / 0.22 | 0.33 / 0.71   | 0.33 / 0.72 | 0.34 / 0.78 | 0.34 / 0.78      | 4.19 / 4.19 | 4.20 / 4.20      | 4.46 / 4.46      | 0.61 / 1.09 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| ctx0    | question  | 0.22 (14%)           | 0.09 (6%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 0.88 (58%)                                      | 0.31 (21%)                     | 1.51  |
| ctx2000 | question  | 0.22 (10%)           | 0.09 (4%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 1.51 (67%)                                      | 0.43 (19%)                     | 2.25  |
| ctx500  | question  | 0.22 (14%)           | 0.12 (8%)                              | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 0.95 (60%)                                      | 0.28 (18%)                     | 1.59  |
| ctx8000 | question  | 0.22 (5%)            | 0.11 (3%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 3.52 (85%)                                      | 0.26 (6%)                      | 4.12  |

- ctx0 / question: talker timing (median / p90 s, count): commit_prefill 0.37 / 0.72 (5); context_prefill 0.15 / 0.33 (5); first_audio 0.87 / 1.82 (5); first_text 0.87 / 1.82 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.37 / 0.72 (5)
- ctx2000 / question: talker timing (median / p90 s, count): commit_prefill 0.89 / 0.93 (5); context_prefill 0.73 / 0.78 (5); first_audio 1.50 / 1.69 (5); first_text 1.50 / 1.68 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.89 / 0.93 (5)
- ctx500 / question: talker timing (median / p90 s, count): commit_prefill 0.44 / 0.55 (5); context_prefill 0.31 / 0.39 (5); first_audio 0.99 / 1.48 (5); first_text 0.99 / 1.48 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.44 / 0.55 (5)
- ctx8000 / question: talker timing (median / p90 s, count): commit_prefill 2.70 / 2.73 (2); context_prefill 2.44 / 2.50 (3); first_audio 3.55 / 3.55 (1); first_text 3.55 / 3.55 (1); oom_recovery 0.00 / 0.00 (4); queue_wait 0.00 / 0.00 (7); replay 2.66 / 2.66 (1); response_wait_pending 2.70 / 2.73 (2)
- ctx8000 / question: the talker failed 4 response(s) (CUDA out of memory. Tried to allocate 20; CUDA out of memory. Tried to allocate 21; CUDA out of memory. Tried to allocate 60…)

### context-update

screen context of ~500/2000/8000 tokens inserted mid-session as a system item

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| upd2000 | question  | 5   | commit           | 0.12 / 0.34  | 0.22 / 0.22 | 0.36 / 0.57   | 0.36 / 0.57 | 0.37 / 0.59 | 0.37 / 0.59      | 1.37 / 1.49 | 1.39 / 1.50      | 1.76 / 1.83      | 0.70 / 0.92 | –               | –          | –          | –            |
| upd500  | question  | 5   | commit           | 0.31 / 0.39  | 0.22 / 0.22 | 0.54 / 0.61   | 0.54 / 0.61 | 0.56 / 0.65 | 0.56 / 0.65      | 1.44 / 1.91 | 1.44 / 1.92      | 1.73 / 2.23      | 0.85 / 0.92 | –               | –          | –          | –            |
| upd8000 | question  | 5   | commit           | 0.08 / 0.25  | 0.22 / 0.22 | 0.32 / 0.48   | 0.32 / 0.48 | 0.32 / 0.50 | 0.32 / 0.50      | –           | –                | –                | 0.59 / 0.77 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| upd2000 | question  | 0.22 (14%)           | 0.14 (9%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.93 (58%)                                      | 0.31 (19%)                     | 1.61  |
| upd500  | question  | 0.22 (13%)           | 0.32 (18%)                             | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 0.88 (51%)                                      | 0.29 (17%)                     | 1.74  |
| upd8000 | question  | 0.22 (67%)           | 0.10 (30%)                             | 0.00 (0%)                   | 0.01 (3%)               | 0.00 (0%)                    | –                                               | –                              | 0.33  |

- upd2000 / question: talker timing (median / p90 s, count): commit_prefill 0.16 / 0.27 (5); first_audio 0.91 / 1.15 (5); first_text 0.91 / 1.15 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.16 / 0.27 (5)
- upd2000 / question: screen update item.create → item.created 0.01 / 0.01 s
- upd500 / question: talker timing (median / p90 s, count): commit_prefill 0.17 / 0.33 (5); first_audio 0.87 / 1.48 (5); first_text 0.87 / 1.47 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.17 / 0.33 (5)
- upd500 / question: screen update item.create → item.created 0.01 / 0.01 s
- upd8000 / question: talker timing (median / p90 s, count): context_prefill 0.13 / 0.14 (20); oom_recovery 0.00 / 0.00 (10); queue_wait 0.00 / 0.33 (10)
- upd8000 / question: screen update item.create → item.created 0.01 / 0.01 s
- upd8000 / question: the talker failed 5 response(s) (CUDA out of memory. Tried to allocate 20…)

### incremental

incremental prefill (talker support required), with and without partials

| variant          | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ---------------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| commit           | long      | 5   | commit           | 0.85 / 0.94  | 0.20 / 0.20 | 0.48 / 0.95   | 0.49 / 0.97 | 0.51 / 1.09 | 0.51 / 1.09      | 1.80 / 2.14 | 1.81 / 2.15      | 2.10 / 2.43      | 0.88 / 1.60 | –               | –          | –          | –            |
| commit           | question  | 5   | commit           | 0.07 / 0.10  | 0.22 / 0.22 | 0.31 / 0.33   | 0.31 / 0.33 | 0.31 / 0.34 | 0.31 / 0.34      | 1.24 / 2.74 | 1.25 / 2.75      | 1.84 / 3.03      | 0.58 / 0.83 | –               | –          | –          | –            |
| commit           | smalltalk | 5   | commit           | 0.43 / 0.49  | 0.18 / 0.18 | 0.58 / 0.59   | 0.59 / 0.59 | 0.64 / 0.69 | 0.64 / 0.69      | 1.49 / 1.50 | 1.50 / 1.51      | 1.79 / 1.91      | 0.91 / 0.94 | –               | –          | –          | –            |
| incremental      | long      | 5   | incremental      | 0.33 / 1.36  | 0.20 / 0.20 | 0.53 / 0.93   | 0.53 / 0.95 | 0.56 / 1.03 | 0.56 / 1.04      | 1.79 / 2.23 | 1.81 / 2.24      | 2.08 / 2.54      | 0.94 / 1.49 | –               | –          | –          | –            |
| incremental      | question  | 5   | incremental      | 0.32 / 0.55  | 0.22 / 0.22 | 0.55 / 0.73   | 0.55 / 0.75 | 0.57 / 0.81 | 0.57 / 0.81      | 1.24 / 1.38 | 1.24 / 1.39      | 1.52 / 1.65      | 0.84 / 1.07 | –               | –          | –          | –            |
| incremental      | smalltalk | 5   | incremental      | 0.23 / 0.51  | 0.18 / 0.18 | 0.41 / 0.62   | 0.41 / 0.63 | 0.42 / 0.72 | 0.42 / 0.72      | 1.41 / 2.92 | 1.41 / 2.93      | 1.83 / 3.26      | 0.82 / 1.13 | –               | –          | –          | –            |
| incremental-p0.5 | long      | 5   | incremental      | 0.37 / 0.60  | 0.20 / 0.20 | 0.40 / 0.54   | 0.40 / 0.54 | 0.40 / 0.56 | 0.41 / 0.56      | 1.10 / 1.59 | 1.10 / 1.60      | 1.42 / 1.89      | 0.78 / 1.05 | 0.29 / 0.41     | –          | –          | –            |
| incremental-p0.5 | question  | 5   | incremental      | 0.08 / 0.22  | 0.22 / 0.22 | 0.32 / 0.46   | 0.32 / 0.46 | 0.33 / 0.47 | 0.33 / 0.47      | 1.15 / 1.83 | 1.16 / 1.84      | 1.46 / 2.14      | 0.67 / 0.82 | 0.13 / 0.21     | –          | –          | –            |
| incremental-p0.5 | smalltalk | 5   | incremental      | 0.18 / 0.37  | 0.18 / 0.18 | 0.37 / 0.57   | 0.37 / 0.57 | 0.38 / 0.58 | 0.38 / 0.58      | 1.30 / 2.65 | 1.31 / 2.67      | 1.78 / 3.05      | 0.76 / 0.99 | -0.14 / -0.06   | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant          | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ---------------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| commit           | long      | 0.20 (10%)           | 0.29 (15%)                             | 0.00 (0%)                   | 0.03 (1%)               | 0.00 (0%)                    | 1.09 (58%)                                      | 0.29 (15%)                     | 1.89  |
| commit           | question  | 0.22 (15%)           | 0.09 (6%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 0.94 (62%)                                      | 0.25 (17%)                     | 1.50  |
| commit           | smalltalk | 0.18 (10%)           | 0.41 (22%)                             | 0.00 (0%)                   | 0.06 (3%)               | 0.00 (0%)                    | 0.87 (47%)                                      | 0.33 (18%)                     | 1.84  |
| incremental      | long      | 0.20 (11%)           | 0.33 (19%)                             | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 0.92 (51%)                                      | 0.31 (17%)                     | 1.79  |
| incremental      | question  | 0.22 (17%)           | 0.33 (26%)                             | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 0.55 (43%)                                      | 0.16 (12%)                     | 1.27  |
| incremental      | smalltalk | 0.18 (11%)           | 0.25 (15%)                             | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.84 (50%)                                      | 0.41 (25%)                     | 1.69  |
| incremental-p0.5 | long      | 0.20 (14%)           | 0.20 (13%)                             | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.75 (51%)                                      | 0.29 (20%)                     | 1.45  |
| incremental-p0.5 | question  | 0.22 (15%)           | 0.10 (7%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.79 (56%)                                      | 0.30 (21%)                     | 1.42  |
| incremental-p0.5 | smalltalk | 0.18 (11%)           | 0.19 (12%)                             | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 0.78 (48%)                                      | 0.47 (29%)                     | 1.63  |

- commit / long: talker timing (median / p90 s, count): cancel_received 0.12 / 0.25 (10); commit_prefill 0.37 / 0.72 (15); context_prefill 0.14 / 0.27 (5); first_audio 1.11 / 1.36 (5); first_text 1.11 / 1.36 (5); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.37 / 0.72 (15)
- commit / question: talker timing (median / p90 s, count): commit_prefill 0.32 / 0.58 (5); context_prefill 0.14 / 0.18 (5); first_audio 0.92 / 2.39 (5); first_text 0.92 / 2.39 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.32 / 0.58 (5)
- commit / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.23 / 0.33 (5); context_prefill 0.14 / 0.19 (5); first_audio 0.88 / 1.06 (5); first_text 0.88 / 1.06 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.23 / 0.33 (5)
- incremental / long: talker timing (median / p90 s, count): cancel_received 0.10 / 0.30 (10); commit_prefill 0.07 / 0.16 (15); context_prefill 0.14 / 0.16 (5); first_audio 0.91 / 1.67 (5); first_text 0.91 / 1.67 (5); prefill_chunk 0.05 / 0.17 (56); queue_wait 0.00 / 0.00 (85); response_wait_pending 0.07 / 0.16 (15); rollback 0.00 / 0.00 (1)
- incremental / question: talker timing (median / p90 s, count): commit_prefill 0.04 / 0.06 (5); context_prefill 0.15 / 0.18 (5); first_audio 0.54 / 0.85 (5); first_text 0.54 / 0.85 (5); prefill_chunk 0.04 / 0.05 (10); queue_wait 0.00 / 0.00 (20); response_wait_pending 0.04 / 0.06 (5)
- incremental / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.07 / 0.15 (5); context_prefill 0.16 / 0.16 (5); first_audio 0.82 / 2.30 (5); first_text 0.82 / 2.30 (5); prefill_chunk 0.04 / 0.07 (5); queue_wait 0.00 / 0.00 (15); response_wait_pending 0.07 / 0.15 (5)
- incremental-p0.5 / long: 95 partials, latency 0.28 / 0.35 s
- incremental-p0.5 / long: talker timing (median / p90 s, count): cancel_received 0.12 / 0.26 (10); commit_prefill 0.04 / 0.09 (15); context_prefill 0.14 / 0.19 (5); first_audio 0.75 / 1.14 (5); first_text 0.74 / 1.14 (5); prefill_chunk 0.05 / 0.10 (55); queue_wait 0.00 / 0.00 (85); response_wait_pending 0.04 / 0.09 (15)
- incremental-p0.5 / question: 15 partials, latency 0.35 / 0.42 s
- incremental-p0.5 / question: talker timing (median / p90 s, count): commit_prefill 0.07 / 0.15 (5); context_prefill 0.16 / 0.28 (5); first_audio 0.78 / 1.50 (5); first_text 0.78 / 1.50 (5); prefill_chunk 0.08 / 0.13 (10); queue_wait 0.00 / 0.00 (20); response_wait_pending 0.07 / 0.15 (5)
- incremental-p0.5 / smalltalk: 10 partials, latency 0.27 / 0.46 s
- incremental-p0.5 / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.06 / 0.26 (5); context_prefill 0.14 / 0.20 (5); first_audio 0.76 / 2.25 (5); first_text 0.76 / 2.25 (5); prefill_chunk 0.06 / 0.10 (5); queue_wait 0.00 / 0.00 (15); response_wait_pending 0.05 / 0.26 (5)

### incremental-context

incremental prefill with 2000/8000 tokens of screen context

| variant             | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------------------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| commit-ctx2000      | question  | 5   | commit           | 0.22 / 0.40  | 0.22 / 0.22 | 0.46 / 0.61   | 0.46 / 0.61 | 0.48 / 0.66 | 0.48 / 0.66      | 1.91 / 2.06 | 1.92 / 2.07      | 2.22 / 2.56      | 0.75 / 0.96 | –               | –          | –          | –            |
| commit-ctx8000      | question  | 5   | commit           | 0.44 / 0.51  | 0.22 / 0.22 | 0.61 / 0.70   | 0.61 / 0.71 | 0.70 / 0.77 | 0.70 / 0.77      | 4.30 / 4.30 | 4.31 / 4.31      | 4.62 / 4.62      | 0.96 / 1.15 | –               | –          | –          | –            |
| incremental-ctx2000 | question  | 5   | incremental      | 0.10 / 0.43  | 0.22 / 0.22 | 0.34 / 0.63   | 0.34 / 0.64 | 0.35 / 0.69 | 0.35 / 0.69      | 1.44 / 2.43 | 1.44 / 2.44      | 1.78 / 2.86      | 0.87 / 1.04 | –               | –          | –          | –            |
| incremental-ctx8000 | question  | 5   | incremental      | 0.11 / 0.41  | 0.22 / 0.22 | 0.34 / 0.60   | 0.34 / 0.60 | 0.35 / 0.66 | 0.35 / 0.66      | –           | –                | –                | 0.79 / 0.93 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant             | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------------------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| commit-ctx2000      | question  | 0.22 (10%)           | 0.24 (11%)                             | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 1.46 (65%)                                      | 0.30 (13%)                     | 2.24  |
| commit-ctx8000      | question  | 0.22 (5%)            | 0.39 (9%)                              | 0.00 (0%)                   | 0.04 (1%)               | 0.00 (0%)                    | 3.49 (78%)                                      | 0.31 (7%)                      | 4.46  |
| incremental-ctx2000 | question  | 0.22 (12%)           | 0.12 (7%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 1.11 (62%)                                      | 0.34 (19%)                     | 1.80  |
| incremental-ctx8000 | question  | 0.22 (62%)           | 0.12 (35%)                             | 0.00 (0%)                   | 0.01 (2%)               | 0.00 (0%)                    | –                                               | –                              | 0.35  |

- commit-ctx2000 / question: talker timing (median / p90 s, count): commit_prefill 0.81 / 0.92 (5); context_prefill 0.66 / 0.77 (5); first_audio 1.47 / 1.54 (5); first_text 1.47 / 1.54 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.81 / 0.92 (5)
- commit-ctx8000 / question: talker timing (median / p90 s, count): commit_prefill 3.93 / 4.94 (2); context_prefill 2.53 / 2.54 (3); first_audio 3.54 / 3.54 (1); first_text 3.54 / 3.54 (1); oom_recovery 0.00 / 0.00 (5); queue_wait 0.00 / 0.00 (7); replay 2.76 / 2.76 (1); response_wait_pending 3.93 / 4.94 (2)
- commit-ctx8000 / question: the talker failed 4 response(s) (CUDA out of memory. Tried to allocate 20; CUDA out of memory. Tried to allocate 60…)
- incremental-ctx2000 / question: talker timing (median / p90 s, count): commit_prefill 0.09 / 0.16 (5); context_prefill 0.66 / 0.85 (5); first_audio 1.09 / 1.85 (5); first_text 1.09 / 1.85 (5); prefill_chunk 0.06 / 0.18 (10); queue_wait 0.00 / 0.00 (20); response_wait_pending 0.09 / 0.16 (5)
- incremental-ctx8000 / question: talker timing (median / p90 s, count): oom_recovery 0.00 / 0.00 (15); queue_wait 0.34 / 1.11 (15)
- incremental-ctx8000 / question: the talker failed 5 response(s) (CUDA out of memory. Tried to allocate 20; CUDA out of memory. Tried to allocate 21…)

### partials

streaming STT partials every 0.5 / 1.0 s (0 = the baseline)

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| p0.0    | long      | 5   | commit           | 0.29 / 0.46  | 0.20 / 0.20 | 0.29 / 0.31   | 0.29 / 0.31 | 0.30 / 0.31 | 0.30 / 0.31      | 1.41 / 1.51 | 1.42 / 1.52      | 1.72 / 1.89      | 0.65 / 0.68 | –               | –          | –          | –            |
| p0.0    | question  | 5   | commit           | 0.11 / 0.45  | 0.22 / 0.22 | 0.35 / 0.66   | 0.35 / 0.66 | 0.36 / 0.70 | 0.36 / 0.70      | 1.42 / 1.68 | 1.44 / 1.70      | 1.72 / 1.99      | 0.65 / 0.98 | –               | –          | –          | –            |
| p0.5    | long      | 5   | commit           | 0.43 / 0.50  | 0.20 / 0.20 | 0.64 / 0.71   | 0.64 / 0.71 | 0.66 / 0.75 | 0.66 / 0.75      | 1.84 / 2.46 | 1.85 / 2.49      | 2.30 / 2.74      | 1.03 / 1.06 | 0.31 / 0.48     | –          | –          | –            |
| p0.5    | question  | 5   | commit           | 0.07 / 0.37  | 0.22 / 0.22 | 0.31 / 0.59   | 0.31 / 0.59 | 0.31 / 0.62 | 0.32 / 0.62      | 1.19 / 1.93 | 1.20 / 1.93      | 1.78 / 2.43      | 0.61 / 0.92 | 0.09 / 0.14     | –          | –          | –            |
| p1.0    | long      | 5   | commit           | 0.20 / 0.44  | 0.20 / 0.20 | 0.30 / 0.53   | 0.30 / 0.53 | 0.31 / 0.57 | 0.31 / 0.57      | 1.72 / 1.83 | 1.72 / 1.85      | 2.16 / 2.33      | 0.69 / 0.90 | 0.18 / 0.30     | –          | –          | –            |
| p1.0    | question  | 5   | commit           | 0.10 / 0.20  | 0.22 / 0.22 | 0.34 / 0.43   | 0.34 / 0.44 | 0.35 / 0.46 | 0.35 / 0.46      | 1.36 / 1.48 | 1.36 / 1.49      | 1.66 / 1.87      | 0.67 / 0.81 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| p0.0    | long      | 0.20 (12%)           | 0.09 (6%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 1.11 (65%)                                      | 0.30 (17%)                     | 1.70  |
| p0.0    | question  | 0.22 (13%)           | 0.13 (8%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 1.01 (61%)                                      | 0.27 (17%)                     | 1.64  |
| p0.5    | long      | 0.20 (8%)            | 0.44 (18%)                             | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 1.44 (60%)                                      | 0.29 (12%)                     | 2.40  |
| p0.5    | question  | 0.22 (13%)           | 0.09 (6%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 0.89 (55%)                                      | 0.41 (25%)                     | 1.62  |
| p1.0    | long      | 0.20 (10%)           | 0.10 (5%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 1.28 (63%)                                      | 0.44 (22%)                     | 2.03  |
| p1.0    | question  | 0.22 (13%)           | 0.12 (7%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 1.05 (62%)                                      | 0.30 (17%)                     | 1.70  |

- p0.0 / long: talker timing (median / p90 s, count): cancel_received 0.11 / 0.25 (10); commit_prefill 0.33 / 0.46 (15); context_prefill 0.14 / 0.15 (5); first_audio 1.10 / 1.22 (5); first_text 1.09 / 1.22 (5); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.33 / 0.45 (15)
- p0.0 / question: talker timing (median / p90 s, count): commit_prefill 0.32 / 0.41 (5); context_prefill 0.14 / 0.14 (5); first_audio 0.99 / 1.05 (5); first_text 0.99 / 1.05 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.32 / 0.41 (5)
- p0.5 / long: 95 partials, latency 0.29 / 0.38 s
- p0.5 / long: talker timing (median / p90 s, count): cancel_received 0.13 / 0.27 (10); commit_prefill 0.37 / 0.50 (15); context_prefill 0.16 / 0.21 (5); first_audio 1.42 / 1.97 (5); first_text 1.42 / 1.97 (5); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.37 / 0.50 (15)
- p0.5 / question: 15 partials, latency 0.28 / 0.35 s
- p0.5 / question: talker timing (median / p90 s, count): commit_prefill 0.38 / 0.46 (5); context_prefill 0.15 / 0.20 (5); first_audio 0.89 / 1.34 (5); first_text 0.89 / 1.34 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.38 / 0.46 (5)
- p1.0 / long: 47 partials, latency 0.30 / 0.41 s
- p1.0 / long: talker timing (median / p90 s, count): cancel_received 0.11 / 0.27 (10); commit_prefill 0.38 / 0.55 (15); context_prefill 0.14 / 0.18 (5); first_audio 1.24 / 1.50 (5); first_text 1.24 / 1.50 (5); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.38 / 0.55 (15)
- p1.0 / question: 5 partials, latency 0.26 / 0.32 s
- p1.0 / question: talker timing (median / p90 s, count): commit_prefill 0.35 / 0.38 (5); context_prefill 0.15 / 0.16 (5); first_audio 1.05 / 1.09 (5); first_text 1.05 / 1.09 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.35 / 0.38 (5)

### vad

VAD stop window 0.2/0.4 s, with and without Smart Turn

| variant        | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| -------------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| vad0.2-nosmart | question  | 5   | commit           | 0.01 / 0.05  | 0.22 / 0.22 | 0.22 / 0.22   | 0.22 / 0.23 | 0.23 / 0.24 | 0.24 / 0.24      | 1.16 / 1.75 | 1.21 / 1.88      | 1.72 / 2.34      | 0.51 / 0.62 | –               | –          | –          | –            |
| vad0.2-nosmart | smalltalk | 5   | commit           | 0.01 / 0.03  | 0.18 / 0.18 | 0.18 / 0.18   | 0.18 / 0.18 | 0.19 / 0.20 | 0.19 / 0.20      | 1.17 / 1.27 | 1.18 / 1.28      | 1.58 / 1.64      | 0.45 / 0.50 | –               | –          | –          | –            |
| vad0.2-smart   | question  | 5   | commit           | 0.07 / 0.21  | 0.22 / 0.22 | 0.30 / 0.44   | 0.30 / 0.44 | 0.33 / 0.46 | 0.33 / 0.46      | 1.32 / 1.47 | 1.34 / 1.48      | 1.72 / 1.91      | 0.59 / 0.72 | –               | –          | –          | –            |
| vad0.2-smart   | smalltalk | 5   | commit           | 0.09 / 0.37  | 0.18 / 0.18 | 0.28 / 0.55   | 0.28 / 0.55 | 0.29 / 0.59 | 0.29 / 0.59      | 1.56 / 1.98 | 1.56 / 2.00      | 1.86 / 2.39      | 0.61 / 0.85 | –               | –          | –          | –            |
| vad0.4-nosmart | question  | 5   | commit           | 0.01 / 0.02  | 0.40 / 0.40 | 0.40 / 0.40   | 0.40 / 0.41 | 0.41 / 0.42 | 0.41 / 0.42      | 1.41 / 1.49 | 1.42 / 1.50      | 1.76 / 1.83      | 0.70 / 0.73 | –               | –          | –          | –            |
| vad0.4-nosmart | smalltalk | 5   | commit           | 0.02 / 0.03  | 0.38 / 0.38 | 0.38 / 0.38   | 0.38 / 0.38 | 0.41 / 0.42 | 0.41 / 0.42      | 1.37 / 1.39 | 1.38 / 1.40      | 1.78 / 1.85      | 0.66 / 0.67 | –               | –          | –          | –            |
| vad0.4-smart   | question  | 5   | commit           | 0.07 / 0.14  | 0.40 / 0.40 | 0.49 / 0.56   | 0.49 / 0.56 | 0.49 / 0.57 | 0.49 / 0.57      | 1.51 / 1.55 | 1.53 / 1.55      | 1.74 / 1.78      | 0.78 / 0.91 | –               | –          | –          | –            |
| vad0.4-smart   | smalltalk | 5   | commit           | 0.07 / 0.51  | 0.38 / 0.38 | 0.46 / 0.84   | 0.46 / 0.85 | 0.47 / 0.92 | 0.47 / 0.92      | 1.51 / 1.88 | 1.52 / 1.88      | 1.86 / 2.23      | 0.73 / 1.20 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant        | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| -------------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| vad0.2-nosmart | question  | 0.22 (14%)           | 0.00 (0%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.98 (61%)                                      | 0.41 (25%)                     | 1.63  |
| vad0.2-nosmart | smalltalk | 0.18 (12%)           | 0.00 (0%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.99 (64%)                                      | 0.37 (24%)                     | 1.55  |
| vad0.2-smart   | question  | 0.22 (14%)           | 0.09 (5%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.97 (60%)                                      | 0.33 (21%)                     | 1.62  |
| vad0.2-smart   | smalltalk | 0.18 (11%)           | 0.10 (6%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 1.01 (61%)                                      | 0.37 (22%)                     | 1.67  |
| vad0.4-nosmart | question  | 0.40 (23%)           | 0.00 (0%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 1.01 (59%)                                      | 0.30 (17%)                     | 1.72  |
| vad0.4-nosmart | smalltalk | 0.38 (21%)           | 0.00 (0%)                              | 0.00 (0%)                   | 0.03 (1%)               | 0.00 (0%)                    | 0.96 (54%)                                      | 0.42 (24%)                     | 1.80  |
| vad0.4-smart   | question  | 0.40 (23%)           | 0.08 (5%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 0.95 (56%)                                      | 0.27 (16%)                     | 1.71  |
| vad0.4-smart   | smalltalk | 0.38 (21%)           | 0.09 (5%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 1.00 (56%)                                      | 0.31 (17%)                     | 1.78  |

- vad0.2-nosmart / question: talker timing (median / p90 s, count): commit_prefill 0.31 / 0.56 (5); context_prefill 0.14 / 0.22 (5); first_audio 0.93 / 1.52 (5); first_text 0.92 / 1.52 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.31 / 0.56 (5)
- vad0.2-nosmart / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.26 / 0.33 (5); context_prefill 0.14 / 0.14 (5); first_audio 0.98 / 1.08 (5); first_text 0.98 / 1.08 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.26 / 0.33 (5)
- vad0.2-smart / question: talker timing (median / p90 s, count): commit_prefill 0.35 / 0.38 (5); context_prefill 0.14 / 0.17 (5); first_audio 0.97 / 1.07 (5); first_text 0.97 / 1.07 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.35 / 0.38 (5)
- vad0.2-smart / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.30 / 0.50 (5); context_prefill 0.14 / 0.28 (5); first_audio 0.97 / 1.64 (5); first_text 0.97 / 1.63 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.29 / 0.50 (5)
- vad0.4-nosmart / question: talker timing (median / p90 s, count): commit_prefill 0.36 / 0.37 (5); context_prefill 0.14 / 0.15 (5); first_audio 1.00 / 1.08 (5); first_text 1.00 / 1.08 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.36 / 0.37 (5)
- vad0.4-nosmart / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.31 / 0.32 (5); context_prefill 0.14 / 0.15 (5); first_audio 0.97 / 0.99 (5); first_text 0.97 / 0.99 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.31 / 0.32 (5)
- vad0.4-smart / question: talker timing (median / p90 s, count): commit_prefill 0.33 / 0.37 (5); context_prefill 0.15 / 0.16 (5); first_audio 0.94 / 1.03 (5); first_text 0.94 / 1.03 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.33 / 0.37 (5)
- vad0.4-smart / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.32 / 0.35 (5); context_prefill 0.14 / 0.18 (5); first_audio 0.99 / 1.07 (5); first_text 0.99 / 1.07 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.32 / 0.34 (5)
