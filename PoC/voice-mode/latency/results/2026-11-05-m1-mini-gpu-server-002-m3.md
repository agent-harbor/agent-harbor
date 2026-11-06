# Latency bench: m1-mini conductor, gpu-server-002.home.arpa talker

<!-- cspell:ignore bargein nosmart minicpm -->

Bench session `20261105-m1-m3`, exported 2026-11-06T14:37:44+0200. Every run, accepted or rejected, with the load of both hosts: [2026-11-05-m1-mini-gpu-server-002-m3.json](2026-11-05-m1-mini-gpu-server-002-m3.json) (validated by `check_results.py` --host-mode m1-mini).

**Everyday-use figures: measured on m1-mini, the operator's desktop, under its everyday load (decided 2026-11-04 by Zahary Karadjov). They are not idle-host figures and are not comparable in absolute terms with the m4 VMP-M2 baseline.**

## Measurement validity

A run counts only when (`guard.IdleThreshold`, README.md "Measurement validity"):

- conductor host (m1-mini, everyday mode, `guard.EverydayThreshold`): its load average, memory pressure and feed lag are recorded before and after every run, and no limit applies to them; a run is discarded only when it fails outright;
- talker host: 1-min load average ≤ 1 × CPUs before and after, every GPU ≤ 10 % busy before the run;
- talker: no client before the run, at most 1 (the conductor) during it.

- talker: not still recovering from an earlier run's GPU out-of-memory (no `oom_recovery` or `replay` during the run, unless one of the run's own replies ran out of memory).

180 accepted runs, 18 rejected attempts (run again).

Rejections by reason (a rejected attempt can have several):

- talker host load after N > N: 18

Cases left out of this session (4): context/ctx8000/question, context-update/upd8000/question, incremental-context/commit-ctx8000/question, incremental-context/incremental-ctx8000/question. Why: the 8000-token context cases ran the talker out of GPU memory before any audio in VMP-M2 (20 of 20 runs had a reply fail with CUDA OOM, 1 answered), so neither the leading-silence trim nor the first-audio settings can change them, and in VMP-M2 their OOM left the talker recovering during 15 later runs

Talker deploys the accepted runs used (GET /health before each run):

- started 2026-11-06T00:20:42Z, sources {'minicpm.py': 'd22bafb9012a', 'onset.py': '6f1693215755', 'server.py': '625cb015679c'}, settings {"first_chunk": 14, "first_chunk_secs": 0.56, "flow_steps": 5, "trim": {"lookback": 0.06, "max_trim": 2.0, "rms": 100.0, "window": 0.01}, "tts_chunk": 1, "tts_fp16": false, "wav_chunk": 12}: 36 runs
- started 2026-11-06T08:39:08Z, sources {'minicpm.py': 'd22bafb9012a', 'onset.py': '6f1693215755', 'server.py': '625cb015679c'}, settings {"first_chunk": 14, "first_chunk_secs": 0.56, "flow_steps": 5, "trim": {"lookback": 0.06, "max_trim": 2.0, "rms": 100.0, "window": 0.01}, "tts_chunk": 1, "tts_fp16": false, "wav_chunk": 12}: 36 runs
- started 2026-11-06T09:03:39Z, sources {'minicpm.py': 'd22bafb9012a', 'onset.py': '6f1693215755', 'server.py': '625cb015679c'}, settings {"first_chunk": 14, "first_chunk_secs": 0.56, "flow_steps": 5, "trim": {"lookback": 0.06, "max_trim": 2.0, "rms": 100.0, "window": 0.01}, "tts_chunk": 1, "tts_fp16": false, "wav_chunk": 12}: 36 runs
- started 2026-11-06T09:37:29Z, sources {'minicpm.py': 'd22bafb9012a', 'onset.py': '6f1693215755', 'server.py': '625cb015679c'}, settings {"first_chunk": 14, "first_chunk_secs": 0.56, "flow_steps": 5, "trim": {"lookback": 0.06, "max_trim": 2.0, "rms": 100.0, "window": 0.01}, "tts_chunk": 1, "tts_fp16": false, "wav_chunk": 12}: 36 runs
- started 2026-11-06T10:04:24Z, sources {'minicpm.py': 'd22bafb9012a', 'onset.py': '6f1693215755', 'server.py': '625cb015679c'}, settings {"first_chunk": 14, "first_chunk_secs": 0.56, "flow_steps": 5, "trim": {"lookback": 0.06, "max_trim": 2.0, "rms": 100.0, "window": 0.01}, "tts_chunk": 1, "tts_fp16": false, "wav_chunk": 12}: 36 runs

Load of the accepted runs, median (range):

| preset              | runs | conductor load before | after              | memory pressure | memory free % | talker host load before | after              | GPU 0 / 1 util before % | talker clients | feed lag s          |
| ------------------- | ---- | --------------------- | ------------------ | --------------- | ------------- | ----------------------- | ------------------ | ----------------------- | -------------- | ------------------- |
| baseline            | 20   | 14.73 (7.78–25.47)    | 15.54 (7.64–25.47) | warning         | 32 (28–36)    | 14.16 (4.80–23.84)      | 17.51 (4.80–23.60) | 0 (0–0)                 | 1              | 0.304 (0.054–0.729) |
| brain-early         | 10   | 14.37 (9.36–18.64)    | 13.64 (9.36–18.64) | warning         | 35 (29–39)    | 11.59 (5.39–15.68)      | 10.16 (5.39–16.50) | 0 (0–0)                 | 1              | 0.105 (0.068–0.310) |
| context             | 15   | 15.03 (6.24–18.04)    | 13.89 (7.42–18.87) | warning         | 30 (28–37)    | 9.46 (5.40–23.75)       | 10.63 (5.42–23.48) | 0 (0–0)                 | 1              | 0.095 (0.059–0.560) |
| context-update      | 10   | 12.34 (7.42–18.87)    | 12.04 (8.96–17.69) | warning         | 32 (29–39)    | 12.64 (7.48–20.68)      | 12.62 (6.64–21.74) | 0 (0–0)                 | 1              | 0.212 (0.065–0.720) |
| incremental         | 45   | 12.81 (8.74–19.35)    | 12.95 (8.74–19.35) | warning         | 32 (29–40)    | 14.03 (5.13–23.98)      | 14.67 (5.13–23.26) | 0 (0–0)                 | 1              | 0.214 (0.059–0.691) |
| incremental-context | 10   | 12.36 (9.25–16.92)    | 13.42 (9.89–16.92) | warning         | 32 (30–34)    | 14.96 (5.89–23.37)      | 15.69 (5.89–23.37) | 0 (0–0)                 | 1              | 0.203 (0.054–0.456) |
| partials            | 30   | 16.27 (8.21–22.53)    | 15.59 (8.21–20.13) | warning         | 32 (29–38)    | 12.04 (4.22–21.70)      | 12.10 (4.22–21.33) | 0 (0–0)                 | 1              | 0.289 (0.065–0.745) |
| vad                 | 40   | 16.12 (7.31–24.09)    | 16.12 (7.31–24.09) | warning         | 32 (28–37)    | 16.37 (4.37–22.86)      | 15.49 (4.37–22.86) | 0 (0–0)                 | 1              | 0.071 (0.000–0.699) |

## End of speech → first audible reply, per stage

Median seconds of each step from the **true end of speech**, over the accepted runs (n = runs with an audible reply):

| preset / variant / utterance                     | n   | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | sum  | end → audible (median) |
| ------------------------------------------------ | --- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ---- | ---------------------- |
| baseline/base/bargein                            | 5/5 | 0.30                 | 0.21                                   | 0.00                        | 0.02                    | 0.00                         | 0.65                                            | 0.15                           | 1.33 | 1.30                   |
| baseline/base/long                               | 5/5 | 0.20                 | 0.11                                   | 0.00                        | 0.00                    | 0.00                         | 1.12                                            | 0.16                           | 1.60 | 1.57                   |
| baseline/base/question                           | 5/5 | 0.22                 | 0.41                                   | 0.00                        | 0.07                    | 0.00                         | 0.99                                            | 0.11                           | 1.80 | 1.61                   |
| baseline/base/smalltalk                          | 5/5 | 0.18                 | 0.11                                   | 0.00                        | 0.01                    | 0.00                         | 0.91                                            | 0.09                           | 1.30 | 1.64                   |
| brain-early/early/question                       | 5/5 | 0.22                 | 0.13                                   | 0.00                        | 0.01                    | 0.00                         | 0.78                                            | 0.20                           | 1.33 | 1.30                   |
| brain-early/late/question                        | 5/5 | 0.22                 | 0.09                                   | 0.00                        | 0.01                    | 0.00                         | 0.70                                            | 0.19                           | 1.22 | 1.30                   |
| context/ctx0/question                            | 5/5 | 0.22                 | 0.32                                   | 0.00                        | 0.03                    | 0.00                         | 0.94                                            | 0.15                           | 1.66 | 1.63                   |
| context/ctx2000/question                         | 5/5 | 0.22                 | 0.13                                   | 0.00                        | 0.01                    | 0.00                         | 1.54                                            | 0.30                           | 2.20 | 2.20                   |
| context/ctx500/question                          | 5/5 | 0.22                 | 0.09                                   | 0.00                        | 0.01                    | 0.00                         | 1.00                                            | 0.09                           | 1.41 | 1.42                   |
| context-update/upd2000/question                  | 5/5 | 0.22                 | 0.26                                   | 0.00                        | 0.02                    | 0.00                         | 0.73                                            | 0.09                           | 1.32 | 1.70                   |
| context-update/upd500/question                   | 5/5 | 0.22                 | 0.10                                   | 0.00                        | 0.01                    | 0.00                         | 0.70                                            | 0.09                           | 1.12 | 1.22                   |
| incremental/commit/long                          | 5/5 | 0.20                 | 0.15                                   | 0.00                        | 0.01                    | 0.00                         | 0.88                                            | 0.13                           | 1.37 | 1.52                   |
| incremental/commit/question                      | 5/5 | 0.22                 | 0.13                                   | 0.00                        | 0.01                    | 0.00                         | 0.83                                            | 0.09                           | 1.28 | 1.34                   |
| incremental/commit/smalltalk                     | 5/5 | 0.18                 | 0.34                                   | 0.00                        | 0.03                    | 0.00                         | 0.92                                            | 0.19                           | 1.66 | 1.74                   |
| incremental/incremental/long                     | 5/5 | 0.20                 | 0.15                                   | 0.00                        | 0.01                    | 0.00                         | 0.79                                            | 0.13                           | 1.27 | 1.65                   |
| incremental/incremental/question                 | 5/5 | 0.22                 | 0.38                                   | 0.00                        | 0.04                    | 0.00                         | 0.46                                            | 0.20                           | 1.30 | 1.27                   |
| incremental/incremental/smalltalk                | 5/5 | 0.18                 | 0.09                                   | 0.00                        | 0.01                    | 0.00                         | 0.79                                            | 0.20                           | 1.28 | 1.28                   |
| incremental/incremental-p0.5/long                | 5/5 | 0.20                 | 0.18                                   | 0.00                        | 0.01                    | 0.00                         | 0.57                                            | 0.27                           | 1.23 | 1.57                   |
| incremental/incremental-p0.5/question            | 5/5 | 0.22                 | 0.15                                   | 0.00                        | 0.01                    | 0.00                         | 0.44                                            | 0.07                           | 0.89 | 0.96                   |
| incremental/incremental-p0.5/smalltalk           | 5/5 | 0.18                 | 0.09                                   | 0.00                        | 0.01                    | 0.00                         | 1.17                                            | 0.18                           | 1.63 | 1.64                   |
| incremental-context/commit-ctx2000/question      | 5/5 | 0.22                 | 0.12                                   | 0.00                        | 0.01                    | 0.00                         | 1.40                                            | 0.09                           | 1.83 | 1.98                   |
| incremental-context/incremental-ctx2000/question | 5/5 | 0.22                 | 0.39                                   | 0.00                        | 0.04                    | 0.00                         | 0.68                                            | 0.15                           | 1.47 | 1.38                   |
| partials/p0.0/long                               | 5/5 | 0.20                 | 0.44                                   | 0.00                        | 0.03                    | 0.00                         | 0.77                                            | 0.07                           | 1.51 | 1.73                   |
| partials/p0.0/question                           | 5/5 | 0.22                 | 0.09                                   | 0.00                        | 0.01                    | 0.00                         | 0.72                                            | 0.07                           | 1.11 | 1.24                   |
| partials/p0.5/long                               | 5/5 | 0.20                 | 0.10                                   | 0.00                        | 0.02                    | 0.00                         | 0.91                                            | 0.21                           | 1.44 | 2.08                   |
| partials/p0.5/question                           | 5/5 | 0.22                 | 0.11                                   | 0.00                        | 0.03                    | 0.00                         | 0.74                                            | 0.08                           | 1.17 | 1.26                   |
| partials/p1.0/long                               | 5/5 | 0.20                 | 0.38                                   | 0.00                        | 0.02                    | 0.00                         | 0.77                                            | 0.09                           | 1.45 | 1.80                   |
| partials/p1.0/question                           | 5/5 | 0.22                 | 0.11                                   | 0.00                        | 0.01                    | 0.00                         | 0.83                                            | 0.25                           | 1.42 | 1.40                   |
| vad/vad0.2-nosmart/question                      | 5/5 | 0.22                 | 0.00                                   | 0.00                        | 0.02                    | 0.00                         | 0.71                                            | 0.12                           | 1.08 | 1.16                   |
| vad/vad0.2-nosmart/smalltalk                     | 5/5 | 0.18                 | 0.00                                   | 0.00                        | 0.01                    | 0.00                         | 0.80                                            | 0.19                           | 1.18 | 1.18                   |
| vad/vad0.2-smart/question                        | 5/5 | 0.22                 | 0.11                                   | 0.00                        | 0.01                    | 0.00                         | 0.87                                            | 0.19                           | 1.40 | 1.46                   |
| vad/vad0.2-smart/smalltalk                       | 5/5 | 0.18                 | 0.22                                   | 0.00                        | 0.01                    | 0.00                         | 0.81                                            | 0.16                           | 1.39 | 1.36                   |
| vad/vad0.4-nosmart/question                      | 5/5 | 0.40                 | 0.00                                   | 0.00                        | 0.01                    | 0.00                         | 0.66                                            | 0.08                           | 1.15 | 1.27                   |
| vad/vad0.4-nosmart/smalltalk                     | 5/5 | 0.38                 | 0.00                                   | 0.00                        | 0.01                    | 0.00                         | 0.87                                            | 0.23                           | 1.50 | 1.44                   |
| vad/vad0.4-smart/question                        | 5/5 | 0.40                 | 0.10                                   | 0.00                        | 0.01                    | 0.00                         | 0.84                                            | 0.08                           | 1.42 | 1.52                   |
| vad/vad0.4-smart/smalltalk                       | 5/5 | 0.38                 | 0.39                                   | 0.00                        | 0.04                    | 0.00                         | 0.88                                            | 0.22                           | 1.91 | 1.82                   |

## Per preset (median / p90)

### baseline

gpu talker, commit prefill, no partials, no context, VAD 0.2 s + Smart Turn, brain on

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| –       | bargein   | 5   | commit           | 0.33 / 0.70  | 0.30 / 0.30 | 0.51 / 0.85   | 0.51 / 0.85 | 0.52 / 0.89 | 0.52 / 0.89      | 1.24 / 1.51 | 1.24 / 1.51      | 1.30 / 1.76      | 0.80 / 1.15 | –               | –          | –          | –            |
| –       | long      | 5   | commit           | 0.27 / 0.59  | 0.20 / 0.20 | 0.31 / 0.70   | 0.31 / 0.70 | 0.32 / 0.76 | 0.32 / 0.76      | 1.42 / 1.89 | 1.42 / 2.01      | 1.57 / 2.16      | 0.69 / 1.18 | –               | –          | –          | –            |
| –       | question  | 5   | commit           | 0.45 / 0.57  | 0.22 / 0.22 | 0.63 / 0.72   | 0.63 / 0.73 | 0.71 / 0.82 | 0.71 / 0.82      | 1.41 / 2.82 | 1.41 / 2.82      | 1.61 / 2.98      | 1.10 / 1.13 | –               | –          | –          | –            |
| –       | smalltalk | 5   | commit           | 0.09 / 0.58  | 0.18 / 0.18 | 0.29 / 0.75   | 0.29 / 0.75 | 0.29 / 0.79 | 0.29 / 0.79      | 1.39 / 1.95 | 1.40 / 1.95      | 1.64 / 2.03      | 0.56 / 1.16 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| –       | bargein   | 0.30 (22%)           | 0.21 (16%)                             | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 0.65 (49%)                                      | 0.15 (11%)                     | 1.33  |
| –       | long      | 0.20 (13%)           | 0.11 (7%)                              | 0.00 (0%)                   | 0.00 (0%)               | 0.00 (0%)                    | 1.12 (70%)                                      | 0.16 (10%)                     | 1.60  |
| –       | question  | 0.22 (12%)           | 0.41 (23%)                             | 0.00 (0%)                   | 0.07 (4%)               | 0.00 (0%)                    | 0.99 (55%)                                      | 0.11 (6%)                      | 1.80  |
| –       | smalltalk | 0.18 (14%)           | 0.11 (8%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.91 (71%)                                      | 0.09 (7%)                      | 1.30  |

- baseline / bargein: the talker stops 0.32 / 0.33 s after the user starts speaking over it
- baseline / bargein: talker timing (median / p90 s, count): cancel_received 1.68 / 3.31 (10); commit_prefill 0.09 / 0.34 (15); context_prefill 0.16 / 0.20 (5); first_audio 0.75 / 0.91 (10); first_text 0.75 / 0.91 (10); leading_silence_trimmed 0.21 / 0.23 (15); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.09 / 0.34 (15)
- baseline / long: talker timing (median / p90 s, count): cancel_received 0.11 / 0.27 (10); commit_prefill 0.38 / 0.57 (15); context_prefill 0.15 / 0.22 (5); first_audio 1.11 / 1.25 (5); first_text 1.11 / 1.25 (5); leading_silence_trimmed 0.00 / 0.22 (15); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.37 / 0.57 (15)
- baseline / question: talker timing (median / p90 s, count): commit_prefill 0.38 / 0.68 (5); context_prefill 0.16 / 0.22 (5); first_audio 0.83 / 2.20 (5); first_text 0.83 / 2.20 (5); leading_silence_trimmed 0.21 / 0.23 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.38 / 0.68 (5)
- baseline / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.34 / 0.56 (5); context_prefill 0.20 / 0.35 (5); first_audio 0.91 / 1.32 (5); first_text 0.91 / 1.32 (5); leading_silence_trimmed 0.21 / 0.23 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.34 / 0.56 (5)

### brain-early

partials every 0.5 s, the stable partial goes to the brain early

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| early   | question  | 5   | commit           | 0.11 / 0.21  | 0.22 / 0.22 | 0.35 / 0.45   | 0.35 / 0.45 | 0.36 / 0.46 | 0.36 / 0.47      | 1.08 / 1.34 | 1.09 / 1.46      | 1.30 / 1.61      | 0.69 / 0.74 | 0.05 / 0.10     | –          | –          | –            |
| late    | question  | 5   | commit           | 0.07 / 0.31  | 0.22 / 0.22 | 0.31 / 0.54   | 0.31 / 0.54 | 0.32 / 0.56 | 0.32 / 0.56      | 1.00 / 1.61 | 1.03 / 1.61      | 1.30 / 1.72      | 0.60 / 1.02 | 0.09 / 0.10     | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| early   | question  | 0.22 (16%)           | 0.13 (10%)                             | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.78 (58%)                                      | 0.20 (15%)                     | 1.33  |
| late    | question  | 0.22 (18%)           | 0.09 (8%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.70 (58%)                                      | 0.19 (15%)                     | 1.22  |

- early / question: 15 partials, latency 0.24 / 0.31 s
- early / question: talker timing (median / p90 s, count): commit_prefill 0.32 / 0.35 (5); context_prefill 0.15 / 0.15 (5); first_audio 0.76 / 0.87 (5); first_text 0.76 / 0.87 (5); leading_silence_trimmed 0.21 / 0.22 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.32 / 0.35 (5)
- late / question: 15 partials, latency 0.26 / 0.32 s
- late / question: talker timing (median / p90 s, count): commit_prefill 0.31 / 0.53 (5); context_prefill 0.14 / 0.25 (5); first_audio 0.69 / 1.05 (5); first_text 0.69 / 1.05 (5); leading_silence_trimmed 0.21 / 0.21 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.30 / 0.53 (5)

### context

screen context of ~0/500/2000/8000 tokens in the talker's instructions

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| ctx0    | question  | 5   | commit           | 0.32 / 0.37  | 0.22 / 0.22 | 0.54 / 0.59   | 0.55 / 0.59 | 0.58 / 0.62 | 0.58 / 0.62      | 1.51 / 2.13 | 1.51 / 2.14      | 1.63 / 2.24      | 0.86 / 1.04 | –               | –          | –          | –            |
| ctx2000 | question  | 5   | commit           | 0.11 / 0.46  | 0.22 / 0.22 | 0.35 / 0.67   | 0.35 / 0.67 | 0.36 / 0.71 | 0.36 / 0.71      | 1.87 / 2.15 | 1.93 / 2.46      | 2.20 / 2.86      | 0.72 / 0.98 | –               | –          | –          | –            |
| ctx500  | question  | 5   | commit           | 0.07 / 0.27  | 0.22 / 0.22 | 0.31 / 0.48   | 0.31 / 0.48 | 0.32 / 0.52 | 0.32 / 0.52      | 1.31 / 2.19 | 1.32 / 2.20      | 1.42 / 2.26      | 0.63 / 0.87 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| ctx0    | question  | 0.22 (13%)           | 0.32 (19%)                             | 0.00 (0%)                   | 0.03 (2%)               | 0.00 (0%)                    | 0.94 (56%)                                      | 0.15 (9%)                      | 1.66  |
| ctx2000 | question  | 0.22 (10%)           | 0.13 (6%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 1.54 (70%)                                      | 0.30 (14%)                     | 2.20  |
| ctx500  | question  | 0.22 (16%)           | 0.09 (6%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 1.00 (71%)                                      | 0.09 (6%)                      | 1.41  |

- ctx0 / question: talker timing (median / p90 s, count): commit_prefill 0.38 / 0.56 (5); context_prefill 0.15 / 0.21 (5); first_audio 0.95 / 1.69 (5); first_text 0.95 / 1.69 (5); leading_silence_trimmed 0.22 / 0.22 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.38 / 0.56 (5)
- ctx2000 / question: talker timing (median / p90 s, count): commit_prefill 0.83 / 0.92 (5); context_prefill 0.65 / 0.74 (5); first_audio 1.43 / 1.54 (5); first_text 1.43 / 1.54 (5); leading_silence_trimmed 0.21 / 0.22 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.83 / 0.92 (5)
- ctx500 / question: talker timing (median / p90 s, count): commit_prefill 0.45 / 0.62 (5); context_prefill 0.31 / 0.35 (5); first_audio 1.00 / 1.76 (5); first_text 1.00 / 1.76 (5); leading_silence_trimmed 0.22 / 0.23 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.45 / 0.62 (5)

### context-update

screen context of ~500/2000/8000 tokens inserted mid-session as a system item

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| upd2000 | question  | 5   | commit           | 0.27 / 0.58  | 0.22 / 0.22 | 0.48 / 0.69   | 0.48 / 0.72 | 0.53 / 0.83 | 0.53 / 0.83      | 1.59 / 2.35 | 1.59 / 2.35      | 1.70 / 2.48      | 0.78 / 1.20 | –               | –          | –          | –            |
| upd500  | question  | 5   | commit           | 0.08 / 0.32  | 0.22 / 0.22 | 0.32 / 0.54   | 0.32 / 0.54 | 0.33 / 0.57 | 0.33 / 0.58      | 1.14 / 1.25 | 1.15 / 1.26      | 1.22 / 1.45      | 0.79 / 0.87 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| upd2000 | question  | 0.22 (17%)           | 0.26 (20%)                             | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 0.73 (56%)                                      | 0.09 (7%)                      | 1.32  |
| upd500  | question  | 0.22 (20%)           | 0.10 (9%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.70 (62%)                                      | 0.09 (8%)                      | 1.12  |

- upd2000 / question: talker timing (median / p90 s, count): commit_prefill 0.18 / 0.43 (5); first_audio 0.76 / 1.91 (5); first_text 0.76 / 1.91 (5); leading_silence_trimmed 0.22 / 0.22 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.18 / 0.43 (5)
- upd2000 / question: screen update item.create → item.created 0.01 / 0.01 s
- upd500 / question: talker timing (median / p90 s, count): commit_prefill 0.13 / 0.13 (5); first_audio 0.67 / 0.79 (5); first_text 0.67 / 0.78 (5); leading_silence_trimmed 0.21 / 0.24 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.13 / 0.13 (5)
- upd500 / question: screen update item.create → item.created 0.01 / 0.01 s

### incremental

incremental prefill (talker support required), with and without partials

| variant          | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ---------------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| commit           | long      | 5   | commit           | 0.58 / 0.62  | 0.20 / 0.20 | 0.35 / 0.70   | 0.35 / 0.70 | 0.36 / 0.74 | 0.36 / 0.74      | 1.43 / 1.94 | 1.43 / 1.94      | 1.52 / 2.11      | 0.88 / 1.10 | –               | –          | –          | –            |
| commit           | question  | 5   | commit           | 0.11 / 0.24  | 0.22 / 0.22 | 0.34 / 0.47   | 0.34 / 0.47 | 0.35 / 0.50 | 0.35 / 0.50      | 1.21 / 1.35 | 1.24 / 1.35      | 1.34 / 1.42      | 0.66 / 0.78 | –               | –          | –          | –            |
| commit           | smalltalk | 5   | commit           | 0.34 / 0.47  | 0.18 / 0.18 | 0.52 / 0.63   | 0.52 / 0.63 | 0.56 / 0.68 | 0.56 / 0.68      | 1.47 / 1.63 | 1.48 / 1.63      | 1.74 / 1.85      | 0.80 / 0.94 | –               | –          | –          | –            |
| incremental      | long      | 5   | incremental      | 0.52 / 0.63  | 0.20 / 0.20 | 0.35 / 0.73   | 0.35 / 0.73 | 0.35 / 0.78 | 0.35 / 0.78      | 1.37 / 1.66 | 1.38 / 1.67      | 1.65 / 1.73      | 0.87 / 1.20 | –               | –          | –          | –            |
| incremental      | question  | 5   | incremental      | 0.38 / 0.54  | 0.22 / 0.22 | 0.60 / 0.72   | 0.60 / 0.73 | 0.64 / 0.80 | 0.64 / 0.80      | 1.19 / 1.39 | 1.20 / 1.39      | 1.27 / 1.55      | 1.01 / 1.10 | –               | –          | –          | –            |
| incremental      | smalltalk | 5   | incremental      | 0.08 / 0.28  | 0.18 / 0.18 | 0.27 / 0.46   | 0.27 / 0.46 | 0.28 / 0.50 | 0.28 / 0.50      | 0.87 / 2.13 | 1.07 / 2.14      | 1.28 / 2.29      | 0.53 / 0.92 | –               | –          | –          | –            |
| incremental-p0.5 | long      | 5   | incremental      | 0.47 / 0.56  | 0.20 / 0.20 | 0.38 / 0.76   | 0.38 / 0.76 | 0.39 / 0.80 | 0.39 / 0.80      | 0.95 / 2.00 | 1.18 / 2.00      | 1.57 / 2.27      | 0.69 / 1.30 | 0.25 / 0.55     | –          | –          | –            |
| incremental-p0.5 | question  | 5   | incremental      | 0.13 / 0.31  | 0.22 / 0.22 | 0.37 / 0.54   | 0.37 / 0.54 | 0.37 / 0.57 | 0.38 / 0.57      | 0.87 / 1.35 | 0.87 / 1.35      | 0.96 / 1.55      | 0.63 / 0.91 | 0.06 / 0.23     | –          | –          | –            |
| incremental-p0.5 | smalltalk | 5   | incremental      | 0.07 / 0.33  | 0.18 / 0.18 | 0.27 / 0.51   | 0.27 / 0.51 | 0.28 / 0.55 | 0.28 / 0.55      | 1.53 / 1.74 | 1.54 / 1.74      | 1.64 / 2.01      | 0.78 / 0.96 | -0.13 / 0.21    | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant          | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ---------------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| commit           | long      | 0.20 (15%)           | 0.15 (11%)                             | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 0.88 (64%)                                      | 0.13 (9%)                      | 1.37  |
| commit           | question  | 0.22 (17%)           | 0.13 (10%)                             | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.83 (65%)                                      | 0.09 (7%)                      | 1.28  |
| commit           | smalltalk | 0.18 (11%)           | 0.34 (20%)                             | 0.00 (0%)                   | 0.03 (2%)               | 0.00 (0%)                    | 0.92 (55%)                                      | 0.19 (11%)                     | 1.66  |
| incremental      | long      | 0.20 (16%)           | 0.15 (12%)                             | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.79 (62%)                                      | 0.13 (10%)                     | 1.27  |
| incremental      | question  | 0.22 (17%)           | 0.38 (29%)                             | 0.00 (0%)                   | 0.04 (3%)               | 0.00 (0%)                    | 0.46 (35%)                                      | 0.20 (15%)                     | 1.30  |
| incremental      | smalltalk | 0.18 (14%)           | 0.09 (7%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.79 (62%)                                      | 0.20 (16%)                     | 1.28  |
| incremental-p0.5 | long      | 0.20 (16%)           | 0.18 (14%)                             | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.57 (47%)                                      | 0.27 (22%)                     | 1.23  |
| incremental-p0.5 | question  | 0.22 (25%)           | 0.15 (16%)                             | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.44 (50%)                                      | 0.07 (8%)                      | 0.89  |
| incremental-p0.5 | smalltalk | 0.18 (11%)           | 0.09 (6%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 1.17 (72%)                                      | 0.18 (11%)                     | 1.63  |

- commit / long: talker timing (median / p90 s, count): cancel_received 0.10 / 0.20 (10); commit_prefill 0.37 / 0.51 (15); context_prefill 0.15 / 0.15 (5); first_audio 0.88 / 1.43 (5); first_text 0.88 / 1.43 (5); leading_silence_trimmed 0.00 / 0.22 (15); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.36 / 0.51 (15)
- commit / question: talker timing (median / p90 s, count): commit_prefill 0.33 / 0.35 (5); context_prefill 0.14 / 0.14 (5); first_audio 0.81 / 0.97 (5); first_text 0.81 / 0.97 (5); leading_silence_trimmed 0.21 / 0.22 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.33 / 0.35 (5)
- commit / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.32 / 0.34 (5); context_prefill 0.14 / 0.15 (5); first_audio 0.94 / 1.05 (5); first_text 0.94 / 1.05 (5); leading_silence_trimmed 0.21 / 0.24 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.32 / 0.34 (5)
- incremental / long: talker timing (median / p90 s, count): cancel_received 0.12 / 0.26 (10); commit_prefill 0.05 / 0.09 (15); context_prefill 0.15 / 0.15 (5); first_audio 0.79 / 1.20 (5); first_text 0.79 / 1.19 (5); leading_silence_trimmed 0.00 / 0.22 (15); prefill_chunk 0.05 / 0.11 (55); queue_wait 0.00 / 0.00 (85); response_wait_pending 0.05 / 0.09 (15)
- incremental / question: talker timing (median / p90 s, count): commit_prefill 0.04 / 0.07 (5); context_prefill 0.14 / 0.18 (5); first_audio 0.46 / 0.79 (5); first_text 0.46 / 0.79 (5); leading_silence_trimmed 0.21 / 0.21 (5); prefill_chunk 0.04 / 0.08 (10); queue_wait 0.00 / 0.00 (20); response_wait_pending 0.04 / 0.07 (5)
- incremental / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.04 / 0.23 (5); context_prefill 0.14 / 0.22 (5); first_audio 0.59 / 1.72 (5); first_text 0.59 / 1.71 (5); leading_silence_trimmed 0.21 / 0.24 (5); prefill_chunk 0.04 / 0.10 (5); queue_wait 0.00 / 0.00 (15); response_wait_pending 0.04 / 0.23 (5)
- incremental-p0.5 / long: 94 partials, latency 0.29 / 0.39 s
- incremental-p0.5 / long: talker timing (median / p90 s, count): cancel_received 0.10 / 0.28 (10); commit_prefill 0.05 / 0.08 (15); context_prefill 0.19 / 0.21 (5); first_audio 0.57 / 1.28 (5); first_text 0.57 / 1.28 (5); leading_silence_trimmed 0.00 / 0.21 (15); prefill_chunk 0.05 / 0.14 (55); queue_wait 0.00 / 0.00 (85); response_wait_pending 0.05 / 0.08 (15)
- incremental-p0.5 / question: 15 partials, latency 0.26 / 0.46 s
- incremental-p0.5 / question: talker timing (median / p90 s, count): commit_prefill 0.05 / 0.10 (5); context_prefill 0.17 / 0.24 (5); first_audio 0.43 / 0.83 (5); first_text 0.43 / 0.83 (5); leading_silence_trimmed 0.21 / 0.21 (5); prefill_chunk 0.05 / 0.18 (10); queue_wait 0.00 / 0.00 (20); response_wait_pending 0.05 / 0.10 (5)
- incremental-p0.5 / smalltalk: 10 partials, latency 0.30 / 0.41 s
- incremental-p0.5 / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.09 / 0.13 (5); context_prefill 0.17 / 0.22 (5); first_audio 1.18 / 1.25 (5); first_text 1.18 / 1.25 (5); leading_silence_trimmed 0.21 / 0.22 (5); prefill_chunk 0.05 / 0.11 (5); queue_wait 0.00 / 0.00 (15); response_wait_pending 0.09 / 0.13 (5)

### incremental-context

incremental prefill with 2000/8000 tokens of screen context

| variant             | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------------------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| commit-ctx2000      | question  | 5   | commit           | 0.10 / 0.33  | 0.22 / 0.22 | 0.34 / 0.55   | 0.34 / 0.55 | 0.35 / 0.59 | 0.35 / 0.59      | 1.74 / 1.95 | 1.84 / 1.95      | 1.98 / 2.07      | 0.67 / 0.99 | –               | –          | –          | –            |
| incremental-ctx2000 | question  | 5   | incremental      | 0.39 / 0.45  | 0.22 / 0.22 | 0.61 / 0.64   | 0.61 / 0.64 | 0.64 / 0.71 | 0.64 / 0.71      | 1.19 / 1.57 | 1.19 / 1.57      | 1.38 / 1.71      | 0.91 / 1.00 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant             | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------------------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| commit-ctx2000      | question  | 0.22 (12%)           | 0.12 (7%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 1.40 (76%)                                      | 0.09 (5%)                      | 1.83  |
| incremental-ctx2000 | question  | 0.22 (15%)           | 0.39 (26%)                             | 0.00 (0%)                   | 0.04 (2%)               | 0.00 (0%)                    | 0.68 (46%)                                      | 0.15 (10%)                     | 1.47  |

- commit-ctx2000 / question: talker timing (median / p90 s, count): commit_prefill 0.86 / 0.91 (5); context_prefill 0.70 / 0.76 (5); first_audio 1.32 / 1.43 (5); first_text 1.32 / 1.43 (5); leading_silence_trimmed 0.21 / 0.23 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.86 / 0.91 (5)
- incremental-ctx2000 / question: talker timing (median / p90 s, count): commit_prefill 0.05 / 0.06 (5); context_prefill 0.66 / 0.72 (5); first_audio 0.69 / 0.92 (5); first_text 0.69 / 0.92 (5); leading_silence_trimmed 0.22 / 0.25 (5); prefill_chunk 0.05 / 0.05 (10); queue_wait 0.00 / 0.00 (20); response_wait_pending 0.05 / 0.06 (5)

### partials

streaming STT partials every 0.5 / 1.0 s (0 = the baseline)

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| p0.0    | long      | 5   | commit           | 0.43 / 0.70  | 0.20 / 0.20 | 0.63 / 0.83   | 0.63 / 0.83 | 0.66 / 0.90 | 0.66 / 0.90      | 1.67 / 2.34 | 1.68 / 2.35      | 1.73 / 2.42      | 1.09 / 1.39 | –               | –          | –          | –            |
| p0.0    | question  | 5   | commit           | 0.07 / 0.56  | 0.22 / 0.22 | 0.31 / 0.76   | 0.31 / 0.76 | 0.32 / 0.81 | 0.32 / 0.81      | 1.11 / 1.58 | 1.11 / 1.58      | 1.24 / 1.66      | 0.60 / 1.10 | –               | –          | –          | –            |
| p0.5    | long      | 5   | commit           | 0.29 / 0.59  | 0.20 / 0.20 | 0.30 / 0.75   | 0.30 / 0.75 | 0.31 / 0.83 | 0.31 / 0.83      | 1.75 / 2.60 | 1.76 / 2.61      | 2.08 / 2.82      | 0.95 / 1.15 | 0.22 / 0.48     | –          | –          | –            |
| p0.5    | question  | 5   | commit           | 0.09 / 0.45  | 0.22 / 0.22 | 0.33 / 0.66   | 0.33 / 0.66 | 0.35 / 0.70 | 0.35 / 0.70      | 1.09 / 3.15 | 1.10 / 3.16      | 1.26 / 3.28      | 0.59 / 1.04 | 0.07 / 0.17     | –          | –          | –            |
| p1.0    | long      | 5   | commit           | 0.39 / 0.70  | 0.20 / 0.20 | 0.58 / 0.84   | 0.58 / 0.85 | 0.59 / 0.90 | 0.59 / 0.90      | 1.54 / 2.10 | 1.55 / 2.11      | 1.80 / 2.21      | 1.03 / 1.23 | 0.13 / 0.31     | –          | –          | –            |
| p1.0    | question  | 5   | commit           | 0.09 / 0.39  | 0.22 / 0.22 | 0.33 / 0.60   | 0.33 / 0.62 | 0.34 / 0.66 | 0.34 / 0.66      | 1.14 / 1.52 | 1.15 / 1.53      | 1.40 / 1.83      | 0.60 / 0.94 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| p0.0    | long      | 0.20 (13%)           | 0.44 (29%)                             | 0.00 (0%)                   | 0.03 (2%)               | 0.00 (0%)                    | 0.77 (51%)                                      | 0.07 (5%)                      | 1.51  |
| p0.0    | question  | 0.22 (20%)           | 0.09 (8%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.72 (65%)                                      | 0.07 (6%)                      | 1.11  |
| p0.5    | long      | 0.20 (14%)           | 0.10 (7%)                              | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 0.91 (64%)                                      | 0.21 (15%)                     | 1.44  |
| p0.5    | question  | 0.22 (19%)           | 0.11 (9%)                              | 0.00 (0%)                   | 0.03 (2%)               | 0.00 (0%)                    | 0.74 (63%)                                      | 0.08 (7%)                      | 1.17  |
| p1.0    | long      | 0.20 (14%)           | 0.38 (26%)                             | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 0.77 (53%)                                      | 0.09 (6%)                      | 1.45  |
| p1.0    | question  | 0.22 (15%)           | 0.11 (8%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.83 (58%)                                      | 0.25 (18%)                     | 1.42  |

- p0.0 / long: talker timing (median / p90 s, count): cancel_received 0.13 / 0.26 (10); commit_prefill 0.37 / 0.69 (15); context_prefill 0.14 / 0.17 (5); first_audio 0.79 / 1.81 (5); first_text 0.79 / 1.81 (5); leading_silence_trimmed 0.00 / 0.22 (15); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.36 / 0.69 (15)
- p0.0 / question: talker timing (median / p90 s, count): commit_prefill 0.31 / 0.34 (5); context_prefill 0.14 / 0.15 (5); first_audio 0.72 / 0.83 (5); first_text 0.72 / 0.83 (5); leading_silence_trimmed 0.21 / 0.23 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.31 / 0.34 (5)
- p0.5 / long: 94 partials, latency 0.27 / 0.39 s
- p0.5 / long: talker timing (median / p90 s, count): cancel_received 0.14 / 0.27 (10); commit_prefill 0.36 / 0.59 (15); context_prefill 0.15 / 0.19 (5); first_audio 0.91 / 2.12 (5); first_text 0.91 / 2.12 (5); leading_silence_trimmed 0.00 / 0.21 (15); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.36 / 0.59 (15)
- p0.5 / question: 15 partials, latency 0.25 / 0.40 s
- p0.5 / question: talker timing (median / p90 s, count): commit_prefill 0.32 / 0.63 (5); context_prefill 0.14 / 0.22 (5); first_audio 0.75 / 2.45 (5); first_text 0.75 / 2.45 (5); leading_silence_trimmed 0.21 / 0.23 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.32 / 0.63 (5)
- p1.0 / long: 45 partials, latency 0.28 / 0.37 s
- p1.0 / long: talker timing (median / p90 s, count): cancel_received 0.15 / 0.26 (10); commit_prefill 0.36 / 0.41 (15); context_prefill 0.15 / 0.15 (5); first_audio 0.73 / 1.46 (5); first_text 0.73 / 1.46 (5); leading_silence_trimmed 0.00 / 0.21 (15); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.36 / 0.41 (15)
- p1.0 / question: 5 partials, latency 0.25 / 0.29 s
- p1.0 / question: talker timing (median / p90 s, count): commit_prefill 0.31 / 0.34 (5); context_prefill 0.14 / 0.15 (5); first_audio 0.83 / 0.91 (5); first_text 0.83 / 0.91 (5); leading_silence_trimmed 0.21 / 0.22 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.31 / 0.34 (5)

### vad

VAD stop window 0.2/0.4 s, with and without Smart Turn

| variant        | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| -------------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| vad0.2-nosmart | question  | 5   | commit           | 0.01 / 0.06  | 0.22 / 0.22 | 0.22 / 0.22   | 0.22 / 0.23 | 0.24 / 0.29 | 0.25 / 0.29      | 0.95 / 1.26 | 0.96 / 1.26      | 1.16 / 1.42      | 0.56 / 0.58 | –               | –          | –          | –            |
| vad0.2-nosmart | smalltalk | 5   | commit           | 0.01 / 0.02  | 0.18 / 0.18 | 0.18 / 0.18   | 0.18 / 0.18 | 0.20 / 0.21 | 0.20 / 0.21      | 0.99 / 1.69 | 0.99 / 1.70      | 1.18 / 1.87      | 0.44 / 0.58 | –               | –          | –          | –            |
| vad0.2-smart   | question  | 5   | commit           | 0.09 / 0.36  | 0.22 / 0.22 | 0.33 / 0.55   | 0.33 / 0.56 | 0.34 / 0.62 | 0.34 / 0.62      | 1.19 / 2.04 | 1.19 / 2.04      | 1.46 / 2.23      | 0.66 / 1.05 | –               | –          | –          | –            |
| vad0.2-smart   | smalltalk | 5   | commit           | 0.20 / 0.33  | 0.18 / 0.18 | 0.40 / 0.52   | 0.40 / 0.52 | 0.41 / 0.56 | 0.41 / 0.56      | 1.26 / 1.72 | 1.27 / 1.73      | 1.36 / 1.90      | 0.72 / 0.84 | –               | –          | –          | –            |
| vad0.4-nosmart | question  | 5   | commit           | 0.01 / 0.15  | 0.40 / 0.40 | 0.40 / 0.41   | 0.40 / 0.41 | 0.42 / 0.56 | 0.42 / 0.57      | 1.07 / 1.26 | 1.09 / 1.27      | 1.27 / 1.35      | 0.76 / 0.85 | –               | –          | –          | –            |
| vad0.4-nosmart | smalltalk | 5   | commit           | 0.00 / 0.02  | 0.38 / 0.38 | 0.38 / 0.38   | 0.38 / 0.39 | 0.40 / 0.41 | 0.40 / 0.41      | 1.26 / 1.37 | 1.26 / 1.37      | 1.44 / 1.61      | 0.66 / 0.68 | –               | –          | –          | –            |
| vad0.4-smart   | question  | 5   | commit           | 0.08 / 0.27  | 0.40 / 0.40 | 0.50 / 0.65   | 0.50 / 0.65 | 0.51 / 0.71 | 0.51 / 0.71      | 1.40 / 1.47 | 1.40 / 1.47      | 1.52 / 1.59      | 0.80 / 1.00 | –               | –          | –          | –            |
| vad0.4-smart   | smalltalk | 5   | commit           | 0.41 / 0.59  | 0.38 / 0.38 | 0.76 / 0.94   | 0.77 / 0.95 | 0.83 / 1.01 | 0.83 / 1.01      | 1.61 / 1.92 | 1.61 / 1.92      | 1.82 / 2.03      | 1.07 / 1.28 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant        | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| -------------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| vad0.2-nosmart | question  | 0.22 (20%)           | 0.00 (0%)                              | 0.00 (0%)                   | 0.02 (2%)               | 0.00 (0%)                    | 0.71 (66%)                                      | 0.12 (11%)                     | 1.08  |
| vad0.2-nosmart | smalltalk | 0.18 (15%)           | 0.00 (0%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.80 (68%)                                      | 0.19 (16%)                     | 1.18  |
| vad0.2-smart   | question  | 0.22 (16%)           | 0.11 (8%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.87 (62%)                                      | 0.19 (14%)                     | 1.40  |
| vad0.2-smart   | smalltalk | 0.18 (13%)           | 0.22 (16%)                             | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.81 (59%)                                      | 0.16 (12%)                     | 1.39  |
| vad0.4-nosmart | question  | 0.40 (35%)           | 0.00 (0%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.66 (57%)                                      | 0.08 (7%)                      | 1.15  |
| vad0.4-nosmart | smalltalk | 0.38 (25%)           | 0.00 (0%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.87 (58%)                                      | 0.23 (15%)                     | 1.50  |
| vad0.4-smart   | question  | 0.40 (28%)           | 0.10 (7%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.84 (59%)                                      | 0.08 (5%)                      | 1.42  |
| vad0.4-smart   | smalltalk | 0.38 (20%)           | 0.39 (20%)                             | 0.00 (0%)                   | 0.04 (2%)               | 0.00 (0%)                    | 0.88 (46%)                                      | 0.22 (12%)                     | 1.91  |

- vad0.2-nosmart / question: talker timing (median / p90 s, count): commit_prefill 0.33 / 0.38 (5); context_prefill 0.14 / 0.19 (5); first_audio 0.70 / 1.00 (5); first_text 0.69 / 1.00 (5); leading_silence_trimmed 0.21 / 0.23 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.33 / 0.38 (5)
- vad0.2-nosmart / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.27 / 0.53 (5); context_prefill 0.15 / 0.18 (5); first_audio 0.80 / 1.48 (5); first_text 0.79 / 1.48 (5); leading_silence_trimmed 0.21 / 0.25 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.27 / 0.53 (5)
- vad0.2-smart / question: talker timing (median / p90 s, count): commit_prefill 0.40 / 0.48 (5); context_prefill 0.15 / 0.17 (5); first_audio 0.87 / 1.48 (5); first_text 0.87 / 1.48 (5); leading_silence_trimmed 0.21 / 0.22 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.40 / 0.48 (5)
- vad0.2-smart / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.29 / 0.37 (5); context_prefill 0.14 / 0.17 (5); first_audio 0.81 / 1.23 (5); first_text 0.81 / 1.23 (5); leading_silence_trimmed 0.21 / 0.23 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.29 / 0.37 (5)
- vad0.4-nosmart / question: talker timing (median / p90 s, count): commit_prefill 0.29 / 0.38 (5); context_prefill 0.14 / 0.15 (5); first_audio 0.66 / 0.85 (5); first_text 0.66 / 0.85 (5); leading_silence_trimmed 0.21 / 0.21 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.29 / 0.38 (5)
- vad0.4-nosmart / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.32 / 0.33 (5); context_prefill 0.14 / 0.15 (5); first_audio 0.87 / 0.97 (5); first_text 0.87 / 0.97 (5); leading_silence_trimmed 0.21 / 0.22 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.32 / 0.33 (5)
- vad0.4-smart / question: talker timing (median / p90 s, count): commit_prefill 0.33 / 0.37 (5); context_prefill 0.14 / 0.15 (5); first_audio 0.84 / 0.92 (5); first_text 0.84 / 0.92 (5); leading_silence_trimmed 0.22 / 0.23 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.33 / 0.37 (5)
- vad0.4-smart / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.34 / 0.36 (5); context_prefill 0.14 / 0.16 (5); first_audio 0.88 / 0.95 (5); first_text 0.88 / 0.94 (5); leading_silence_trimmed 0.21 / 0.23 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.34 / 0.36 (5)
