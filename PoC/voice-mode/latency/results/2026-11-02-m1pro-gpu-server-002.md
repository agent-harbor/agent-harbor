# Latency bench summary

<!-- cspell:ignore bargein nosmart -->

200 runs. Cells: median / p90 in seconds from the **true end of speech** of the utterance (barge-in: from the true start of the interrupting speech). n = runs with that stage.

Mac load average (1 min) before runs: median 138.0, range 14.4–316.1 on 10 cores; memory free 19–30 %.

## baseline

gpu talker, commit prefill, no partials, no context, VAD 0.2 s + Smart Turn, brain on

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent   | brain done    | note audible  |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ------------ | ------------- | ------------- |
| –       | bargein   | 5   | commit           | 0.62 / 2.56  | 0.30 / 0.30 | 0.44 / 0.50   | 0.44 / 0.50 | 0.45 / 0.52 | 0.45 / 0.52      | 1.20 / 1.81 | 1.22 / 1.81      | 1.52 / 2.11      | 0.67 / 0.79 | –               | 5.67 / 33.45 | 9.66 / 38.93  | –             |
| –       | long      | 5   | commit           | 1.81 / 2.87  | 0.20 / 0.24 | 1.11 / 1.86   | 1.11 / 1.87 | 1.14 / 2.08 | 1.14 / 2.08      | 2.61 / 2.79 | 2.62 / 2.81      | 2.75 / 3.03      | 1.50 / 2.51 | –               | 1.52 / 3.29  | 11.49 / 15.94 | 16.89 / 18.15 |
| –       | question  | 4   | commit           | 0.72 / 1.51  | 0.22 / 0.22 | 0.81 / 1.26   | 0.82 / 1.26 | 0.95 / 1.46 | 0.95 / 1.46      | 2.06 / 2.21 | 2.09 / 2.23      | 2.41 / 2.79      | 1.24 / 1.77 | –               | 1.70 / 2.31  | 11.13 / 16.92 | 14.32 / 18.69 |
| –       | smalltalk | 4   | commit           | 0.50 / 3.25  | 0.18 / 0.22 | 0.56 / 2.00   | 0.56 / 2.01 | 0.58 / 2.19 | 0.58 / 2.19      | 1.99 / 3.28 | 2.01 / 3.29      | 2.45 / 3.71      | 0.82 / 2.58 | –               | 2.58 / 3.93  | 21.77 / 30.89 | –             |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| –       | bargein   | 0.30 (19%)           | 0.14 (9%)                              | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 0.79 (51%)                                      | 0.30 (20%)                     | 1.55  |
| –       | long      | 0.20 (9%)            | 0.91 (42%)                             | 0.00 (0%)                   | 0.07 (3%)               | 0.00 (0%)                    | 0.74 (34%)                                      | 0.25 (12%)                     | 2.17  |
| –       | question  | 0.22 (11%)           | 0.61 (30%)                             | 0.00 (0%)                   | 0.12 (6%)               | 0.00 (0%)                    | 0.74 (37%)                                      | 0.32 (16%)                     | 2.01  |
| –       | smalltalk | 0.18 (9%)            | 0.38 (19%)                             | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 0.98 (49%)                                      | 0.44 (22%)                     | 2.00  |

- baseline / bargein: the talker stops 0.30 / 0.33 s after the user starts speaking over it
- baseline / bargein: talker timing (median / p90 s, count): commit_prefill 0.10 / 0.35 (15); context_prefill 0.19 / 0.21 (5); first_audio 0.94 / 1.12 (10); first_text 0.94 / 1.12 (10); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.10 / 0.35 (15)
- baseline / long: the talker stops 7.74 / 7.74 s after the user starts speaking over it
- baseline / long: talker timing (median / p90 s, count): commit_prefill 0.31 / 0.43 (12); context_prefill 0.15 / 0.22 (6); first_audio 0.96 / 2.38 (6); first_text 0.96 / 2.38 (6); queue_wait 0.00 / 0.01 (33); replay 0.67 / 0.67 (1); response_wait_pending 0.31 / 0.46 (15); text_item_prefill 0.05 / 0.05 (3)
- baseline / long: the talker failed 7 response(s) (CUDA out of memory. Tried to allocate 2.; CUDA out of memory. Tried to allocate 60…)
- baseline / question: talker timing (median / p90 s, count): commit_prefill 0.31 / 0.41 (4); context_prefill 0.17 / 0.20 (4); first_audio 0.83 / 1.05 (6); first_text 0.83 / 1.05 (6); queue_wait 0.00 / 0.02 (16); response_wait_pending 0.27 / 0.38 (8); text_item_prefill 0.04 / 0.04 (4)
- baseline / question: the talker failed 2 response(s) (CUDA out of memory. Tried to allocate 60…)
- baseline / question: 1 run(s) failed (rc 2; see the logs)
- baseline / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.25 / 0.28 (4); context_prefill 0.16 / 0.19 (5); first_audio 0.97 / 1.18 (3); first_text 0.97 / 1.18 (3); oom_recovery 0.00 / 0.00 (1); queue_wait 0.00 / 0.00 (8); replay 0.21 / 0.21 (1); response_wait_pending 0.25 / 0.28 (4)
- baseline / smalltalk: the talker failed 1 response(s) (CUDA out of memory. Tried to allocate 60…)
- baseline / smalltalk: 1 run(s) failed (rc 2; see the logs)

## brain-early

partials every 0.5 s, the stable partial goes to the brain early

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent  | brain done    | note audible  |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ----------- | ------------- | ------------- |
| early   | question  | 5   | commit           | 0.84 / 2.23  | 0.22 / 0.44 | 0.59 / 2.01   | 0.59 / 2.02 | 0.80 / 2.12 | 0.80 / 2.12      | 1.82 / 3.13 | 1.82 / 3.15      | 2.04 / 3.48      | 1.28 / 2.38 | 0.08 / 0.14     | 1.21 / 2.95 | 14.23 / 16.07 | 15.34 / 17.46 |
| late    | question  | 5   | commit           | 0.41 / 0.46  | 0.22 / 0.32 | 0.43 / 0.60   | 0.43 / 0.60 | 0.44 / 0.61 | 0.44 / 0.61      | 1.25 / 1.51 | 1.28 / 1.53      | 1.71 / 1.83      | 0.68 / 0.87 | 0.08 / 0.09     | 1.39 / 2.23 | 8.49 / 15.14  | 9.59 / 16.29  |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| early   | question  | 0.22 (13%)           | 0.41 (23%)                             | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 0.89 (50%)                                      | 0.22 (13%)                     | 1.75  |
| late    | question  | 0.22 (14%)           | 0.25 (16%)                             | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.82 (51%)                                      | 0.30 (19%)                     | 1.60  |

- early / question: 16 partials, latency 0.25 / 0.35 s
- early / question: talker timing (median / p90 s, count): commit_prefill 0.33 / 0.42 (5); context_prefill 0.14 / 0.28 (5); first_audio 0.78 / 1.10 (10); first_text 0.78 / 1.10 (10); queue_wait 0.00 / 0.00 (20); response_wait_pending 0.15 / 0.37 (10); text_item_prefill 0.04 / 0.05 (5)
- late / question: 16 partials, latency 0.25 / 0.28 s
- late / question: talker timing (median / p90 s, count): commit_prefill 0.32 / 0.36 (5); context_prefill 0.18 / 0.21 (5); first_audio 0.75 / 0.83 (10); first_text 0.75 / 0.83 (10); queue_wait 0.00 / 0.00 (20); response_wait_pending 0.17 / 0.33 (10); text_item_prefill 0.04 / 0.04 (5)

## context

screen context of ~0/500/2000/8000 tokens in the talker's instructions

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| ctx0    | question  | 5   | commit           | 0.43 / 0.85  | 0.22 / 0.23 | 0.63 / 0.95   | 0.63 / 0.95 | 0.69 / 1.11 | 0.69 / 1.11      | 1.63 / 1.89 | 1.64 / 1.90      | 1.98 / 2.06      | 0.94 / 1.39 | –               | –          | –          | –            |
| ctx2000 | question  | 5   | commit           | 0.29 / 1.42  | 0.22 / 0.22 | 0.49 / 1.47   | 0.49 / 1.47 | 0.54 / 1.59 | 0.54 / 1.59      | 2.08 / 3.33 | 2.10 / 3.34      | 2.37 / 3.59      | 0.80 / 1.85 | –               | –          | –          | –            |
| ctx500  | question  | 5   | commit           | 0.38 / 0.63  | 0.22 / 0.23 | 0.62 / 0.76   | 0.62 / 0.76 | 0.64 / 0.89 | 0.64 / 0.89      | 1.62 / 1.84 | 1.63 / 1.86      | 1.92 / 2.23      | 0.92 / 1.17 | –               | –          | –          | –            |
| ctx8000 | question  | 5   | commit           | 0.21 / 1.39  | 0.22 / 0.36 | 0.45 / 1.25   | 0.45 / 1.26 | 0.46 / 1.54 | 0.46 / 1.54      | 5.46 / 5.46 | 5.46 / 5.46      | 5.68 / 5.68      | 0.70 / 0.75 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| ctx0    | question  | 0.22 (12%)           | 0.41 (22%)                             | 0.00 (0%)                   | 0.05 (3%)               | 0.00 (0%)                    | 0.91 (48%)                                      | 0.29 (15%)                     | 1.88  |
| ctx2000 | question  | 0.22 (9%)            | 0.29 (12%)                             | 0.00 (0%)                   | 0.04 (2%)               | 0.00 (0%)                    | 1.62 (66%)                                      | 0.29 (12%)                     | 2.46  |
| ctx500  | question  | 0.22 (11%)           | 0.40 (20%)                             | 0.00 (0%)                   | 0.07 (4%)               | 0.00 (0%)                    | 0.98 (50%)                                      | 0.30 (15%)                     | 1.96  |
| ctx8000 | question  | 0.22 (4%)            | 0.23 (4%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 5.15 (88%)                                      | 0.22 (4%)                      | 5.83  |

- ctx0 / question: talker timing (median / p90 s, count): commit_prefill 0.33 / 0.54 (5); context_prefill 0.14 / 0.21 (5); first_audio 0.95 / 1.21 (5); first_text 0.95 / 1.21 (5); queue_wait 0.00 / 0.04 (10); response_wait_pending 0.33 / 0.54 (5)
- ctx2000 / question: talker timing (median / p90 s, count): commit_prefill 0.90 / 1.01 (5); context_prefill 0.75 / 0.80 (5); first_audio 1.61 / 1.82 (5); first_text 1.61 / 1.82 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.90 / 1.00 (5)
- ctx500 / question: talker timing (median / p90 s, count): commit_prefill 0.44 / 0.47 (5); context_prefill 0.30 / 0.31 (5); first_audio 0.99 / 1.10 (5); first_text 0.99 / 1.10 (5); queue_wait 0.00 / 0.01 (10); response_wait_pending 0.44 / 0.47 (5)
- ctx8000 / question: talker timing (median / p90 s, count): commit_prefill 4.57 / 4.57 (1); context_prefill 2.57 / 2.57 (1); first_audio 5.15 / 5.15 (1); first_text 5.15 / 5.15 (1); oom_recovery 0.00 / 0.00 (2); queue_wait 0.00 / 0.00 (6); response_wait_pending 4.57 / 4.57 (1)
- ctx8000 / question: the talker failed 3 response(s) (CUDA out of memory. Tried to allocate 21…)

## context-update

screen context of ~500/2000/8000 tokens inserted mid-session as a system item

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| upd2000 | question  | 5   | commit           | 0.38 / 0.96  | 0.22 / 0.22 | 0.43 / 0.75   | 0.43 / 0.75 | 0.45 / 0.93 | 0.45 / 0.93      | 1.31 / 1.71 | 1.32 / 1.71      | 1.60 / 2.03      | 0.73 / 1.22 | –               | –          | –          | –            |
| upd500  | question  | 5   | commit           | 0.15 / 0.96  | 0.22 / 0.22 | 0.39 / 0.74   | 0.39 / 0.74 | 0.40 / 0.81 | 0.40 / 0.81      | 1.31 / 2.83 | 1.32 / 2.85      | 1.56 / 3.42      | 0.74 / 1.07 | –               | –          | –          | –            |
| upd8000 | question  | 5   | commit           | 0.64 / 2.80  | 0.22 / 0.25 | 0.87 / 1.83   | 0.87 / 1.84 | 0.90 / 2.04 | 0.90 / 2.05      | –           | –                | –                | 1.15 / 2.39 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| upd2000 | question  | 0.22 (14%)           | 0.20 (13%)                             | 0.00 (0%)                   | 0.03 (2%)               | 0.00 (0%)                    | 0.86 (54%)                                      | 0.28 (18%)                     | 1.61  |
| upd500  | question  | 0.22 (13%)           | 0.17 (10%)                             | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.95 (58%)                                      | 0.31 (19%)                     | 1.66  |
| upd8000 | question  | 0.22 (25%)           | 0.64 (72%)                             | 0.00 (1%)                   | 0.03 (3%)               | 0.00 (0%)                    | –                                               | –                              | 0.90  |

- upd2000 / question: talker timing (median / p90 s, count): commit_prefill 0.16 / 0.19 (5); context_prefill 0.13 / 0.13 (1); first_audio 0.88 / 0.97 (5); first_text 0.88 / 0.97 (5); queue_wait 0.00 / 0.00 (11); response_wait_pending 0.16 / 0.18 (5); text_item_prefill 0.73 / 0.73 (1)
- upd2000 / question: screen update item.create → item.created 0.01 / 0.01 s
- upd500 / question: talker timing (median / p90 s, count): commit_prefill 0.19 / 1.04 (5); context_prefill 0.13 / 0.13 (2); first_audio 0.95 / 2.22 (5); first_text 0.95 / 2.22 (5); oom_recovery 0.00 / 0.00 (1); queue_wait 0.00 / 1.47 (11); replay 0.47 / 0.47 (1); response_wait_pending 0.19 / 1.04 (5); text_item_prefill 0.23 / 0.23 (1)
- upd500 / question: screen update item.create → item.created 0.01 / 0.01 s
- upd8000 / question: talker timing (median / p90 s, count): context_prefill 0.14 / 0.15 (14); oom_recovery 0.00 / 0.00 (4); queue_wait 0.00 / 0.00 (10)
- upd8000 / question: screen update item.create → item.created 0.01 / 0.03 s
- upd8000 / question: the talker failed 4 response(s) (CUDA out of memory. Tried to allocate 20…)

## incremental

incremental prefill (talker support required), with and without partials

| variant          | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ---------------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| commit           | long      | 4   | commit           | 2.07 / 3.23  | 0.20 / 0.20 | 0.75 / 1.74   | 0.75 / 1.75 | 0.79 / 1.90 | 0.79 / 1.90      | 2.09 / 2.97 | 2.10 / 2.98      | 2.36 / 3.41      | 1.09 / 2.31 | –               | –          | –          | –            |
| commit           | question  | 5   | commit           | 0.16 / 0.60  | 0.22 / 0.22 | 0.38 / 0.74   | 0.40 / 0.76 | 0.41 / 0.85 | 0.41 / 0.85      | 1.45 / 1.60 | 1.46 / 1.61      | 1.76 / 1.79      | 0.66 / 1.12 | –               | –          | –          | –            |
| commit           | smalltalk | 5   | commit           | 0.14 / 0.53  | 0.18 / 0.18 | 0.31 / 0.72   | 0.31 / 0.72 | 0.35 / 0.74 | 0.35 / 0.74      | 1.56 / 1.85 | 1.57 / 1.86      | 2.01 / 2.28      | 0.58 / 1.01 | –               | –          | –          | –            |
| incremental      | long      | 4   | incremental      | 2.01 / 3.77  | 0.20 / 0.25 | 1.39 / 2.70   | 1.39 / 2.74 | 1.48 / 3.38 | 1.48 / 3.38      | 2.64 / 3.89 | 2.66 / 3.91      | 3.03 / 4.27      | 2.05 / 4.06 | –               | –          | –          | –            |
| incremental      | question  | 4   | incremental      | 0.53 / 0.99  | 0.22 / 0.22 | 0.71 / 1.07   | 0.71 / 1.07 | 0.79 / 1.24 | 0.79 / 1.25      | 1.76 / 1.93 | 1.77 / 1.93      | 1.97 / 2.19      | 1.05 / 1.60 | –               | –          | –          | –            |
| incremental      | smalltalk | 4   | incremental      | 0.41 / 0.80  | 0.18 / 0.19 | 0.51 / 0.88   | 0.51 / 0.88 | 0.56 / 0.97 | 0.56 / 0.97      | 1.44 / 1.63 | 1.44 / 1.64      | 1.79 / 1.94      | 0.84 / 1.21 | –               | –          | –          | –            |
| incremental-p0.5 | long      | 4   | incremental      | 1.56 / 1.96  | 0.21 / 0.41 | 1.43 / 1.94   | 1.43 / 1.94 | 1.48 / 1.99 | 1.48 / 1.99      | 2.58 / 2.69 | 2.68 / 2.73      | 3.04 / 3.08      | 1.79 / 2.32 | 0.34 / 0.59     | –          | –          | –            |
| incremental-p0.5 | question  | 4   | incremental      | 0.44 / 0.97  | 0.22 / 0.37 | 0.66 / 1.15   | 0.66 / 1.15 | 0.69 / 1.27 | 0.69 / 1.27      | 1.51 / 1.88 | 1.54 / 1.90      | 1.66 / 2.13      | 0.94 / 1.56 | 0.05 / 0.06     | –          | –          | –            |
| incremental-p0.5 | smalltalk | 4   | incremental      | 0.87 / 1.01  | 0.18 / 0.18 | 0.96 / 1.06   | 0.97 / 1.06 | 1.01 / 1.08 | 1.01 / 1.08      | 1.75 / 1.77 | 1.76 / 1.78      | 2.10 / 2.18      | 1.29 / 1.31 | -0.14 / 0.22    | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant          | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ---------------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| commit           | long      | 0.20 (10%)           | 0.55 (27%)                             | 0.00 (0%)                   | 0.04 (2%)               | 0.00 (0%)                    | 0.96 (46%)                                      | 0.32 (15%)                     | 2.06  |
| commit           | question  | 0.22 (18%)           | 0.16 (13%)                             | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.70 (57%)                                      | 0.15 (12%)                     | 1.24  |
| commit           | smalltalk | 0.18 (10%)           | 0.14 (7%)                              | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 1.13 (61%)                                      | 0.41 (22%)                     | 1.87  |
| incremental      | long      | 0.20 (8%)            | 1.16 (46%)                             | 0.00 (0%)                   | 0.08 (3%)               | 0.00 (0%)                    | 0.72 (28%)                                      | 0.37 (15%)                     | 2.54  |
| incremental      | question  | 0.22 (14%)           | 0.49 (31%)                             | 0.00 (0%)                   | 0.07 (5%)               | 0.00 (0%)                    | 0.61 (38%)                                      | 0.19 (12%)                     | 1.59  |
| incremental      | smalltalk | 0.18 (11%)           | 0.40 (25%)                             | 0.00 (0%)                   | 0.04 (3%)               | 0.00 (0%)                    | 0.67 (42%)                                      | 0.30 (19%)                     | 1.60  |
| incremental-p0.5 | long      | 0.21 (9%)            | 1.16 (48%)                             | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 0.74 (30%)                                      | 0.30 (13%)                     | 2.42  |
| incremental-p0.5 | question  | 0.22 (15%)           | 0.44 (30%)                             | 0.00 (0%)                   | 0.02 (2%)               | 0.00 (0%)                    | 0.52 (36%)                                      | 0.26 (18%)                     | 1.47  |
| incremental-p0.5 | smalltalk | 0.18 (9%)            | 0.78 (39%)                             | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 0.68 (35%)                                      | 0.32 (16%)                     | 1.98  |

- commit / long: talker timing (median / p90 s, count): commit_prefill 0.31 / 0.36 (9); context_prefill 0.14 / 0.18 (4); first_audio 0.97 / 1.00 (3); first_text 0.97 / 1.00 (3); queue_wait 0.00 / 0.00 (21); response_wait_pending 0.31 / 0.36 (9)
- commit / long: the talker failed 3 response(s) (CUDA out of memory. Tried to allocate 2.…)
- commit / long: 1 run(s) failed (rc 2; see the logs)
- commit / question: talker timing (median / p90 s, count): commit_prefill 0.30 / 0.32 (5); context_prefill 0.15 / 0.15 (5); first_audio 0.69 / 0.98 (3); first_text 0.69 / 0.98 (3); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.30 / 0.32 (5)
- commit / question: the talker failed 2 response(s) (CUDA out of memory. Tried to allocate 60…)
- commit / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.26 / 0.38 (5); context_prefill 0.14 / 0.17 (6); first_audio 1.12 / 1.22 (3); first_text 1.12 / 1.22 (3); oom_recovery 0.00 / 0.00 (2); queue_wait 0.00 / 0.00 (10); replay 0.20 / 0.20 (1); response_wait_pending 0.26 / 0.38 (5)
- commit / smalltalk: the talker failed 2 response(s) (CUDA out of memory. Tried to allocate 60…)
- incremental / long: talker timing (median / p90 s, count): commit_prefill 0.04 / 0.06 (9); context_prefill 0.15 / 0.15 (3); first_audio 0.76 / 0.96 (3); first_text 0.75 / 0.96 (3); prefill_chunk 0.04 / 0.06 (34); queue_wait 0.00 / 0.00 (65); response_wait_pending 0.04 / 0.06 (9); rollback 0.00 / 0.00 (1)
- incremental / long: the talker failed 3 response(s) (CUDA out of memory. Tried to allocate 2.…)
- incremental / long: 1 run(s) failed (rc 2; see the logs)
- incremental / question: talker timing (median / p90 s, count): commit_prefill 0.04 / 0.04 (3); context_prefill 0.16 / 0.16 (3); first_audio 0.70 / 0.78 (3); first_text 0.70 / 0.78 (3); prefill_chunk 0.04 / 0.04 (6); queue_wait 0.00 / 0.00 (15); response_wait_pending 0.04 / 0.04 (3)
- incremental / question: the talker failed 1 response(s) (CUDA out of memory. Tried to allocate 2.…)
- incremental / question: 1 run(s) failed (rc 2; see the logs)
- incremental / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.04 / 0.04 (3); context_prefill 0.17 / 0.20 (3); first_audio 0.68 / 0.75 (3); first_text 0.68 / 0.75 (3); prefill_chunk 0.05 / 0.05 (3); queue_wait 0.00 / 0.00 (11); response_wait_pending 0.04 / 0.04 (3)
- incremental / smalltalk: the talker failed 1 response(s) (CUDA out of memory. Tried to allocate 2.…)
- incremental / smalltalk: 1 run(s) failed (rc 2; see the logs)
- incremental-p0.5 / long: 69 partials, latency 0.27 / 0.41 s
- incremental-p0.5 / long: talker timing (median / p90 s, count): commit_prefill 0.04 / 0.05 (9); context_prefill 0.15 / 0.18 (3); first_audio 0.69 / 0.84 (3); first_text 0.69 / 0.84 (3); prefill_chunk 0.04 / 0.05 (33); queue_wait 0.00 / 0.00 (65); response_wait_pending 0.04 / 0.05 (9)
- incremental-p0.5 / long: the talker failed 3 response(s) (CUDA out of memory. Tried to allocate 2.…)
- incremental-p0.5 / long: 1 run(s) failed (rc 2; see the logs)
- incremental-p0.5 / question: 13 partials, latency 0.26 / 0.36 s
- incremental-p0.5 / question: talker timing (median / p90 s, count): commit_prefill 0.04 / 0.08 (3); context_prefill 0.14 / 0.14 (3); first_audio 0.52 / 0.67 (3); first_text 0.52 / 0.67 (3); prefill_chunk 0.04 / 0.05 (6); queue_wait 0.00 / 0.00 (15); response_wait_pending 0.04 / 0.08 (3)
- incremental-p0.5 / question: the talker failed 1 response(s) (CUDA out of memory. Tried to allocate 2.…)
- incremental-p0.5 / question: 1 run(s) failed (rc 2; see the logs)
- incremental-p0.5 / smalltalk: 8 partials, latency 0.25 / 0.28 s
- incremental-p0.5 / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.04 / 0.06 (3); context_prefill 0.21 / 0.21 (3); first_audio 0.67 / 0.83 (3); first_text 0.67 / 0.83 (3); prefill_chunk 0.04 / 0.04 (3); queue_wait 0.00 / 0.00 (11); response_wait_pending 0.04 / 0.06 (3)
- incremental-p0.5 / smalltalk: the talker failed 1 response(s) (CUDA out of memory. Tried to allocate 2.…)
- incremental-p0.5 / smalltalk: 1 run(s) failed (rc 2; see the logs)

## incremental-context

incremental prefill with 2000/8000 tokens of screen context

| variant             | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------------------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| commit-ctx2000      | question  | 4   | commit           | 1.19 / 2.34  | 0.22 / 0.22 | 1.22 / 1.63   | 1.22 / 1.64 | 1.44 / 1.89 | 1.45 / 1.90      | 2.86 / 3.31 | 2.88 / 3.33      | 3.14 / 3.65      | 1.42 / 1.99 | –               | –          | –          | –            |
| commit-ctx8000      | question  | 4   | commit           | 1.39 / 3.12  | 0.21 / 0.22 | 1.20 / 2.54   | 1.20 / 2.56 | 1.40 / 2.76 | 1.40 / 2.76      | –           | –                | –                | 1.69 / 3.15 | –               | –          | –          | –            |
| incremental-ctx2000 | question  | 4   | incremental      | 0.49 / 1.03  | 0.22 / 0.24 | 0.61 / 1.02   | 0.61 / 1.02 | 0.67 / 1.29 | 0.67 / 1.29      | 2.37 / 2.87 | 2.38 / 2.89      | 2.70 / 3.24      | 0.96 / 1.56 | –               | –          | –          | –            |
| incremental-ctx8000 | question  | 4   | incremental      | 0.84 / 1.08  | 0.22 / 0.25 | 0.85 / 1.07   | 0.85 / 1.07 | 0.99 / 1.23 | 0.99 / 1.23      | –           | –                | –                | 1.36 / 1.55 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant             | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------------------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| commit-ctx2000      | question  | 0.22 (7%)            | 1.00 (32%)                             | 0.00 (0%)                   | 0.13 (4%)               | 0.00 (0%)                    | 1.48 (47%)                                      | 0.30 (10%)                     | 3.14  |
| commit-ctx8000      | question  | 0.21 (15%)           | 1.01 (72%)                             | 0.01 (0%)                   | 0.18 (13%)              | 0.00 (0%)                    | –                                               | –                              | 1.41  |
| incremental-ctx2000 | question  | 0.22 (9%)            | 0.37 (15%)                             | 0.00 (0%)                   | 0.06 (2%)               | 0.00 (0%)                    | 1.52 (61%)                                      | 0.32 (13%)                     | 2.49  |
| incremental-ctx8000 | question  | 0.22 (24%)           | 0.61 (65%)                             | 0.00 (0%)                   | 0.10 (11%)              | 0.00 (0%)                    | –                                               | –                              | 0.93  |

- commit-ctx2000 / question: talker timing (median / p90 s, count): commit_prefill 0.95 / 0.98 (4); context_prefill 0.80 / 0.82 (4); first_audio 1.61 / 1.65 (4); first_text 1.61 / 1.65 (4); queue_wait 0.00 / 0.03 (8); response_wait_pending 0.95 / 0.97 (4)
- commit-ctx2000 / question: 1 run(s) failed (rc 2; see the logs)
- commit-ctx8000 / question: talker timing (median / p90 s, count): oom_recovery 0.00 / 0.00 (2); queue_wait 0.00 / 0.00 (4)
- commit-ctx8000 / question: the talker failed 3 response(s) (CUDA out of memory. Tried to allocate 21…)
- commit-ctx8000 / question: 1 run(s) failed (rc 2; see the logs)
- incremental-ctx2000 / question: talker timing (median / p90 s, count): commit_prefill 0.05 / 0.08 (4); context_prefill 0.75 / 0.79 (6); first_audio 1.79 / 1.82 (3); first_text 1.79 / 1.82 (3); oom_recovery 0.00 / 0.00 (2); prefill_chunk 0.05 / 0.05 (8); queue_wait 0.00 / 0.02 (16); replay 0.92 / 0.93 (2); response_wait_pending 0.05 / 0.08 (4)
- incremental-ctx2000 / question: the talker failed 1 response(s) (CUDA out of memory. Tried to allocate 60…)
- incremental-ctx2000 / question: 1 run(s) failed (rc 2; see the logs)
- incremental-ctx8000 / question: talker timing (median / p90 s, count): oom_recovery 0.00 / 0.00 (6); queue_wait 0.00 / 1.43 (12)
- incremental-ctx8000 / question: the talker failed 3 response(s) (CUDA out of memory. Tried to allocate 21…)
- incremental-ctx8000 / question: 1 run(s) failed (rc 2; see the logs)

## partials

streaming STT partials every 0.5 / 1.0 s (0 = the baseline)

| variant | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| ------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| p0.0    | long      | 5   | commit           | 1.64 / 1.85  | 0.20 / 0.21 | 1.30 / 1.88   | 1.30 / 1.89 | 1.63 / 2.07 | 1.65 / 2.07      | 2.35 / 2.81 | 2.37 / 2.83      | 2.65 / 3.02      | 2.16 / 2.51 | –               | –          | –          | –            |
| p0.0    | question  | 5   | commit           | 1.15 / 2.08  | 0.22 / 0.30 | 1.19 / 1.45   | 1.20 / 1.46 | 1.41 / 1.66 | 1.41 / 1.66      | 2.13 / 2.39 | 2.13 / 2.40      | 2.52 / 2.85      | 1.66 / 1.98 | –               | –          | –          | –            |
| p0.5    | long      | 5   | commit           | 1.12 / 2.17  | 0.20 / 0.20 | 0.96 / 2.00   | 0.96 / 2.01 | 0.98 / 2.12 | 0.98 / 2.12      | 2.04 / 3.04 | 2.05 / 3.06      | 2.34 / 3.45      | 1.35 / 2.44 | 0.17 / 0.35     | –          | –          | –            |
| p0.5    | question  | 5   | commit           | 0.57 / 1.97  | 0.22 / 0.23 | 0.78 / 1.77   | 0.79 / 1.80 | 0.79 / 1.87 | 0.79 / 1.87      | 1.62 / 2.71 | 1.63 / 2.71      | 1.88 / 2.88      | 1.09 / 2.17 | 0.06 / 0.09     | –          | –          | –            |
| p1.0    | long      | 5   | commit           | 1.22 / 4.20  | 0.20 / 0.20 | 0.75 / 1.63   | 0.75 / 1.65 | 0.76 / 1.69 | 0.77 / 1.70      | 1.59 / 2.70 | 1.60 / 2.72      | 2.00 / 3.04      | 1.07 / 1.97 | 0.13 / 0.17     | –          | –          | –            |
| p1.0    | question  | 5   | commit           | 0.60 / 0.90  | 0.22 / 0.22 | 0.82 / 1.07   | 0.82 / 1.10 | 0.86 / 1.14 | 0.86 / 1.15      | 1.60 / 2.07 | 1.60 / 2.09      | 1.71 / 2.39      | 1.12 / 1.41 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| ------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| p0.0    | long      | 0.20 (8%)            | 1.22 (46%)                             | 0.00 (0%)                   | 0.15 (6%)               | 0.00 (0%)                    | 0.78 (30%)                                      | 0.29 (11%)                     | 2.65  |
| p0.0    | question  | 0.22 (9%)            | 0.98 (38%)                             | 0.00 (0%)                   | 0.19 (7%)               | 0.00 (0%)                    | 0.77 (30%)                                      | 0.42 (16%)                     | 2.58  |
| p0.5    | long      | 0.20 (8%)            | 0.82 (35%)                             | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 1.02 (43%)                                      | 0.30 (13%)                     | 2.36  |
| p0.5    | question  | 0.22 (12%)           | 0.58 (31%)                             | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.80 (43%)                                      | 0.25 (13%)                     | 1.86  |
| p1.0    | long      | 0.20 (10%)           | 0.55 (27%)                             | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.97 (47%)                                      | 0.33 (16%)                     | 2.06  |
| p1.0    | question  | 0.22 (11%)           | 0.59 (29%)                             | 0.00 (0%)                   | 0.03 (1%)               | 0.00 (0%)                    | 0.88 (43%)                                      | 0.33 (16%)                     | 2.05  |

- p0.0 / long: talker timing (median / p90 s, count): commit_prefill 0.28 / 0.35 (15); context_prefill 0.15 / 0.19 (5); first_audio 0.89 / 0.94 (5); first_text 0.89 / 0.94 (5); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.28 / 0.35 (15)
- p0.0 / question: talker timing (median / p90 s, count): commit_prefill 0.33 / 0.33 (5); context_prefill 0.15 / 0.21 (5); first_audio 0.90 / 1.01 (5); first_text 0.90 / 1.01 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.32 / 0.33 (5)
- p0.5 / long: 88 partials, latency 0.26 / 0.32 s
- p0.5 / long: talker timing (median / p90 s, count): commit_prefill 0.36 / 0.38 (15); context_prefill 0.15 / 0.18 (5); first_audio 1.02 / 1.06 (5); first_text 1.02 / 1.06 (5); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.36 / 0.38 (15)
- p0.5 / question: 16 partials, latency 0.25 / 0.32 s
- p0.5 / question: talker timing (median / p90 s, count): commit_prefill 0.33 / 0.34 (5); context_prefill 0.19 / 0.20 (5); first_audio 0.79 / 0.83 (5); first_text 0.79 / 0.83 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.33 / 0.34 (5)
- p1.0 / long: 41 partials, latency 0.27 / 0.33 s
- p1.0 / long: talker timing (median / p90 s, count): commit_prefill 0.32 / 0.37 (15); context_prefill 0.15 / 0.18 (5); first_audio 0.97 / 1.04 (6); first_text 0.97 / 1.04 (6); queue_wait 0.00 / 0.00 (30); response_wait_pending 0.32 / 0.37 (15)
- p1.0 / question: 5 partials, latency 0.26 / 0.27 s
- p1.0 / question: talker timing (median / p90 s, count): commit_prefill 0.30 / 0.37 (5); context_prefill 0.15 / 0.21 (5); first_audio 0.86 / 0.94 (5); first_text 0.86 / 0.94 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.30 / 0.37 (5)

## vad

VAD stop window 0.2/0.4 s, with and without Smart Turn

| variant        | utterance | n   | talker x_prefill | Mac feed lag | VAD pause   | turn complete | commit sent | committed   | response.created | first text  | first audible rx | audible playback | STT final   | partial = final | brain sent | brain done | note audible |
| -------------- | --------- | --- | ---------------- | ------------ | ----------- | ------------- | ----------- | ----------- | ---------------- | ----------- | ---------------- | ---------------- | ----------- | --------------- | ---------- | ---------- | ------------ |
| vad0.2-nosmart | question  | 5   | commit           | 0.07 / 0.51  | 0.22 / 0.26 | 0.22 / 0.27   | 0.22 / 0.28 | 0.24 / 0.49 | 0.24 / 0.49      | 1.30 / 2.17 | 1.31 / 2.18      | 1.60 / 2.53      | 0.59 / 0.82 | –               | –          | –          | –            |
| vad0.2-nosmart | smalltalk | 5   | commit           | 0.17 / 0.57  | 0.18 / 0.23 | 0.18 / 0.23   | 0.18 / 0.24 | 0.19 / 0.28 | 0.19 / 0.28      | 1.06 / 1.15 | 1.07 / 1.16      | 1.50 / 1.52      | 0.43 / 0.52 | –               | –          | –          | –            |
| vad0.2-smart   | question  | 5   | commit           | 0.46 / 2.07  | 0.22 / 0.50 | 0.62 / 1.75   | 0.62 / 1.77 | 0.64 / 1.96 | 0.64 / 1.96      | 1.39 / 2.68 | 1.39 / 2.69      | 1.83 / 2.99      | 0.95 / 2.33 | –               | –          | –          | –            |
| vad0.2-smart   | smalltalk | 5   | commit           | 0.49 / 2.36  | 0.18 / 0.18 | 0.63 / 1.81   | 0.63 / 1.84 | 0.71 / 2.17 | 0.71 / 2.17      | 1.53 / 2.85 | 1.53 / 2.85      | 1.89 / 3.23      | 0.95 / 2.44 | –               | –          | –          | –            |
| vad0.4-nosmart | question  | 5   | commit           | 0.09 / 0.55  | 0.40 / 0.53 | 0.40 / 0.55   | 0.40 / 0.55 | 0.43 / 0.73 | 0.43 / 0.73      | 1.23 / 1.40 | 1.24 / 1.42      | 1.52 / 1.82      | 0.77 / 1.00 | –               | –          | –          | –            |
| vad0.4-nosmart | smalltalk | 5   | commit           | 0.32 / 0.74  | 0.38 / 0.46 | 0.38 / 0.47   | 0.38 / 0.47 | 0.40 / 0.52 | 0.40 / 0.52      | 1.33 / 1.47 | 1.35 / 1.48      | 1.72 / 1.92      | 0.63 / 0.77 | –               | –          | –          | –            |
| vad0.4-smart   | question  | 5   | commit           | 1.13 / 1.45  | 0.40 / 0.47 | 0.95 / 1.52   | 0.95 / 1.53 | 1.00 / 1.80 | 1.00 / 1.80      | 1.91 / 2.41 | 1.94 / 2.42      | 2.25 / 2.68      | 1.25 / 2.07 | –               | –          | –          | –            |
| vad0.4-smart   | smalltalk | 5   | commit           | 0.28 / 1.49  | 0.38 / 0.50 | 0.67 / 1.45   | 0.67 / 1.46 | 0.68 / 1.62 | 0.68 / 1.62      | 1.65 / 2.59 | 1.66 / 2.61      | 1.96 / 2.96      | 0.93 / 1.99 | –               | –          | –          | –            |

Path from the end of speech to the first audible reply (median s, share of the total):

| variant        | utterance | true end → VAD pause | VAD pause → turn complete (Smart Turn) | turn complete → commit sent | commit sent → committed | committed → response.created | response.created → first audible audio received | received → audible in playback | total |
| -------------- | --------- | -------------------- | -------------------------------------- | --------------------------- | ----------------------- | ---------------------------- | ----------------------------------------------- | ------------------------------ | ----- |
| vad0.2-nosmart | question  | 0.22 (15%)           | 0.00 (0%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.88 (62%)                                      | 0.30 (21%)                     | 1.42  |
| vad0.2-nosmart | smalltalk | 0.18 (12%)           | 0.00 (0%)                              | 0.00 (0%)                   | 0.01 (1%)               | 0.00 (0%)                    | 0.88 (58%)                                      | 0.44 (29%)                     | 1.51  |
| vad0.2-smart   | question  | 0.22 (13%)           | 0.41 (24%)                             | 0.00 (0%)                   | 0.03 (1%)               | 0.00 (0%)                    | 0.76 (43%)                                      | 0.34 (19%)                     | 1.76  |
| vad0.2-smart   | smalltalk | 0.18 (9%)            | 0.45 (24%)                             | 0.00 (0%)                   | 0.08 (4%)               | 0.00 (0%)                    | 0.83 (44%)                                      | 0.37 (19%)                     | 1.90  |
| vad0.4-nosmart | question  | 0.40 (26%)           | 0.00 (0%)                              | 0.00 (0%)                   | 0.03 (2%)               | 0.00 (0%)                    | 0.80 (53%)                                      | 0.29 (19%)                     | 1.52  |
| vad0.4-nosmart | smalltalk | 0.38 (22%)           | 0.00 (0%)                              | 0.00 (0%)                   | 0.02 (1%)               | 0.00 (0%)                    | 0.95 (56%)                                      | 0.34 (20%)                     | 1.69  |
| vad0.4-smart   | question  | 0.40 (19%)           | 0.54 (25%)                             | 0.00 (0%)                   | 0.05 (2%)               | 0.00 (0%)                    | 0.91 (42%)                                      | 0.26 (12%)                     | 2.16  |
| vad0.4-smart   | smalltalk | 0.38 (19%)           | 0.29 (15%)                             | 0.00 (0%)                   | 0.01 (0%)               | 0.00 (0%)                    | 0.93 (46%)                                      | 0.39 (19%)                     | 2.00  |

- vad0.2-nosmart / question: talker timing (median / p90 s, count): commit_prefill 0.34 / 1.34 (5); context_prefill 0.14 / 0.17 (5); first_audio 0.95 / 1.94 (5); first_text 0.94 / 1.94 (5); queue_wait 0.00 / 0.69 (10); response_wait_pending 0.33 / 1.34 (5)
- vad0.2-nosmart / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.25 / 0.27 (5); context_prefill 0.15 / 0.18 (5); first_audio 0.87 / 0.90 (5); first_text 0.87 / 0.90 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.25 / 0.27 (5)
- vad0.2-smart / question: talker timing (median / p90 s, count): commit_prefill 0.31 / 0.37 (5); context_prefill 0.15 / 0.20 (5); first_audio 0.75 / 0.99 (5); first_text 0.75 / 0.99 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.31 / 0.36 (5)
- vad0.2-smart / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.29 / 0.41 (5); context_prefill 0.15 / 0.21 (5); first_audio 0.93 / 1.04 (5); first_text 0.93 / 1.03 (5); queue_wait 0.00 / 0.03 (10); response_wait_pending 0.29 / 0.41 (5)
- vad0.4-nosmart / question: talker timing (median / p90 s, count): commit_prefill 0.32 / 0.32 (5); context_prefill 0.16 / 0.20 (5); first_audio 0.81 / 0.88 (5); first_text 0.81 / 0.88 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.32 / 0.32 (5)
- vad0.4-nosmart / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.29 / 0.35 (5); context_prefill 0.15 / 0.22 (5); first_audio 0.95 / 1.01 (5); first_text 0.95 / 1.01 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.29 / 0.35 (5)
- vad0.4-smart / question: talker timing (median / p90 s, count): commit_prefill 0.31 / 0.33 (5); context_prefill 0.19 / 0.20 (5); first_audio 0.94 / 0.95 (5); first_text 0.94 / 0.95 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.31 / 0.33 (5)
- vad0.4-smart / smalltalk: talker timing (median / p90 s, count): commit_prefill 0.28 / 0.51 (5); context_prefill 0.15 / 0.15 (5); first_audio 0.93 / 1.16 (5); first_text 0.93 / 1.16 (5); queue_wait 0.00 / 0.00 (10); response_wait_pending 0.28 / 0.50 (5)
