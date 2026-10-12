# Wake name and voice ID: `synthetic`

Generated 2026-10-12 16:20 from `/Users/zahary/.cache/agent-harbor/voice-poc/wake-and-voice-id/results-synthetic.json`. Sets: `/Users/zahary/.cache/agent-harbor/voice-poc/recordings/synthetic`. 328 main-set files, 8 speaker(s), 18.7 min of audio. CPU times are single-threaded inference on this machine (8 files in parallel).

## Stage 1 + 2a/2b: wake name

### Wake name "Harbor"

Trials (main set): 88 positives, 88 near-misses, 88 neutral, 40 other-name, 24 long passages. "rule" = first keyword token within 0.5 s of the speech onset (Silero VAD segment start); "+ASR" = rule, and whisper tiny.en's transcript of the segment's first 1.5 s opens with the name (Levenshtein ratio ≥ 0.8).

**gigaspeech-3.3M** (6.0 MB; keywords `▁HA R B OR @HARBOR`)

| boost | threshold | positives hit | near-miss FA | neutral FA | other-name FA | long-speech FA | positives (rule) | all negatives FA (rule) |
| ----- | --------- | ------------- | ------------ | ---------- | ------------- | -------------- | ---------------- | ----------------------- |
| 1.0   | 0.05      | 85/88 (97%)   | 35/88 (40%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 85/88 (97%)      | 11/240 (5%)             |
| 1.0   | 0.10      | 85/88 (97%)   | 35/88 (40%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 85/88 (97%)      | 11/240 (5%)             |
| 1.0   | 0.15      | 85/88 (97%)   | 33/88 (38%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 85/88 (97%)      | 9/240 (4%)              |
| 1.0   | 0.20      | 84/88 (95%)   | 33/88 (38%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 84/88 (95%)      | 9/240 (4%)              |
| 1.0   | 0.25      | 81/88 (92%)   | 32/88 (36%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 81/88 (92%)      | 8/240 (3%)              |
| 1.0   | 0.30      | 74/88 (84%)   | 32/88 (36%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 74/88 (84%)      | 8/240 (3%)              |
| 1.0   | 0.40      | 52/88 (59%)   | 27/88 (31%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 52/88 (59%)      | 7/240 (3%)              |
| 2.0   | 0.05      | 84/88 (95%)   | 39/88 (44%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 84/88 (95%)      | 15/240 (6%)             |
| 2.0   | 0.10      | 83/88 (94%)   | 39/88 (44%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 83/88 (94%)      | 15/240 (6%)             |
| 2.0   | 0.15      | 81/88 (92%)   | 34/88 (39%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 81/88 (92%)      | 10/240 (4%)             |
| 2.0   | 0.20      | 75/88 (85%)   | 33/88 (38%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 75/88 (85%)      | 9/240 (4%)              |
| 2.0   | 0.25      | 64/88 (73%)   | 31/88 (35%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 64/88 (73%)      | 7/240 (3%)              |
| 2.0   | 0.30      | 44/88 (50%)   | 30/88 (34%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 44/88 (50%)      | 7/240 (3%)              |
| 2.0   | 0.40      | 24/88 (27%)   | 21/88 (24%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 24/88 (27%)      | 4/240 (2%)              |

**zh-en-3M-chunk16** (5.4 MB; keywords `HH AA1 R B ER0 @HARBOR`)

| boost | threshold | positives hit | near-miss FA | neutral FA | other-name FA | long-speech FA | positives (rule) | all negatives FA (rule) |
| ----- | --------- | ------------- | ------------ | ---------- | ------------- | -------------- | ---------------- | ----------------------- |
| 1.0   | 0.05      | 73/88 (83%)   | 25/88 (28%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 73/88 (83%)      | 6/240 (2%)              |
| 1.0   | 0.10      | 73/88 (83%)   | 25/88 (28%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 73/88 (83%)      | 6/240 (2%)              |
| 1.0   | 0.15      | 73/88 (83%)   | 25/88 (28%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 73/88 (83%)      | 6/240 (2%)              |
| 1.0   | 0.20      | 73/88 (83%)   | 25/88 (28%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 73/88 (83%)      | 6/240 (2%)              |
| 1.0   | 0.25      | 71/88 (81%)   | 25/88 (28%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 71/88 (81%)      | 6/240 (2%)              |
| 1.0   | 0.30      | 63/88 (72%)   | 25/88 (28%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 63/88 (72%)      | 6/240 (2%)              |
| 1.0   | 0.40      | 54/88 (61%)   | 22/88 (25%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 54/88 (61%)      | 4/240 (2%)              |
| 2.0   | 0.05      | 78/88 (89%)   | 31/88 (35%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 78/88 (89%)      | 8/240 (3%)              |
| 2.0   | 0.10      | 78/88 (89%)   | 31/88 (35%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 78/88 (89%)      | 8/240 (3%)              |
| 2.0   | 0.15      | 76/88 (86%)   | 31/88 (35%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 76/88 (86%)      | 8/240 (3%)              |
| 2.0   | 0.20      | 69/88 (78%)   | 30/88 (34%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 69/88 (78%)      | 7/240 (3%)              |
| 2.0   | 0.25      | 59/88 (67%)   | 30/88 (34%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 59/88 (67%)      | 7/240 (3%)              |
| 2.0   | 0.30      | 46/88 (52%)   | 26/88 (30%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 46/88 (52%)      | 3/240 (1%)              |
| 2.0   | 0.40      | 24/88 (27%)   | 19/88 (22%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 24/88 (27%)      | 1/240 (0%)              |

**zh-en-3M-chunk8** (5.4 MB; keywords `HH AA1 R B ER0 @HARBOR`)

| boost | threshold | positives hit | near-miss FA | neutral FA | other-name FA | long-speech FA | positives (rule) | all negatives FA (rule) |
| ----- | --------- | ------------- | ------------ | ---------- | ------------- | -------------- | ---------------- | ----------------------- |
| 1.0   | 0.05      | 70/88 (80%)   | 27/88 (31%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 70/88 (80%)      | 8/240 (3%)              |
| 1.0   | 0.10      | 70/88 (80%)   | 27/88 (31%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 70/88 (80%)      | 8/240 (3%)              |
| 1.0   | 0.15      | 70/88 (80%)   | 27/88 (31%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 70/88 (80%)      | 8/240 (3%)              |
| 1.0   | 0.20      | 70/88 (80%)   | 27/88 (31%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 70/88 (80%)      | 8/240 (3%)              |
| 1.0   | 0.25      | 67/88 (76%)   | 27/88 (31%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 67/88 (76%)      | 8/240 (3%)              |
| 1.0   | 0.30      | 66/88 (75%)   | 27/88 (31%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 66/88 (75%)      | 8/240 (3%)              |
| 1.0   | 0.40      | 55/88 (62%)   | 27/88 (31%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 55/88 (62%)      | 8/240 (3%)              |
| 2.0   | 0.05      | 74/88 (84%)   | 31/88 (35%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 74/88 (84%)      | 10/240 (4%)             |
| 2.0   | 0.10      | 74/88 (84%)   | 31/88 (35%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 74/88 (84%)      | 10/240 (4%)             |
| 2.0   | 0.15      | 74/88 (84%)   | 31/88 (35%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 74/88 (84%)      | 10/240 (4%)             |
| 2.0   | 0.20      | 73/88 (83%)   | 31/88 (35%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 73/88 (83%)      | 10/240 (4%)             |
| 2.0   | 0.25      | 62/88 (70%)   | 31/88 (35%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 62/88 (70%)      | 10/240 (4%)             |
| 2.0   | 0.30      | 53/88 (60%)   | 29/88 (33%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 53/88 (60%)      | 8/240 (3%)              |
| 2.0   | 0.40      | 36/88 (41%)   | 24/88 (27%)  | 0/88 (0%)  | 0/40 (0%)     | 0/24 (0%)      | 36/88 (41%)      | 6/240 (2%)              |

**Best config per model** (most positives kept under the rule, then fewest false accepts, then the highest threshold):

| model            | boost / thr | pos raw     | neg FA raw   | pos rule    | near-miss FA rule | neg FA rule | pos +ASR    | near-miss FA +ASR | neg FA +ASR | ms per s audio (1 thread) | hit reported after name onset (median) |
| ---------------- | ----------- | ----------- | ------------ | ----------- | ----------------- | ----------- | ----------- | ----------------- | ----------- | ------------------------- | -------------------------------------- |
| gigaspeech-3.3M  | 1.0 / 0.15  | 85/88 (97%) | 33/240 (14%) | 85/88 (97%) | 9/88 (10%)        | 9/240 (4%)  | 55/88 (62%) | 0/88 (0%)         | 0/240 (0%)  | 16.9                      | 0.72 s                                 |
| zh-en-3M-chunk16 | 2.0 / 0.10  | 78/88 (89%) | 31/240 (13%) | 78/88 (89%) | 8/88 (9%)         | 8/240 (3%)  | 54/88 (61%) | 0/88 (0%)         | 0/240 (0%)  | 16.6                      | 0.88 s                                 |
| zh-en-3M-chunk8  | 2.0 / 0.15  | 74/88 (84%) | 31/240 (13%) | 74/88 (84%) | 10/88 (11%)       | 10/240 (4%) | 52/88 (59%) | 0/88 (0%)         | 0/240 (0%)  | 18.8                      | 0.72 s                                 |

**Onset-rule tolerance** (gigaspeech-3.3M, boost 1.0, threshold 0.15):

| max lead | positives kept | near-miss FA |
| -------- | -------------- | ------------ |
| 0.3 s    | 84/88 (95%)    | 8/88 (9%)    |
| 0.5 s    | 85/88 (97%)    | 9/88 (10%)   |
| 0.8 s    | 85/88 (97%)    | 10/88 (11%)  |

Keyword start minus speech onset: positives median 0.13 s (max 0.32 s); near-miss hits median 0.96 s (min -0.03 s).

**ASR name-match strictness** (gigaspeech-3.3M, after the onset rule; Levenshtein ratio of the first transcript word(s) to the name):

| min similarity | positives kept | near-miss FA | all negatives FA |
| -------------- | -------------- | ------------ | ---------------- |
| 0.5            | 68/88 (77%)    | 7/88 (8%)    | 7/240 (3%)       |
| 0.6            | 58/88 (66%)    | 5/88 (6%)    | 5/240 (2%)       |
| 0.7            | 55/88 (62%)    | 0/88 (0%)    | 0/240 (0%)       |
| 0.8            | 55/88 (62%)    | 0/88 (0%)    | 0/240 (0%)       |
| 0.9            | 46/88 (52%)    | 0/88 (0%)    | 0/240 (0%)       |

False accepts by prompt (gigaspeech-3.3M):

| group     | prompt                                          | raw | rule | +ASR |
| --------- | ----------------------------------------------- | --- | ---- | ---- |
| near-miss | Honestly, harbor seals are my favourite animal. | 7/8 | 0/8  | 0/8  |
| near-miss | Let's meet at the harbor after lunch.           | 6/8 | 0/8  | 0/8  |
| near-miss | We sailed into the harbour at dawn.             | 6/8 | 0/8  | 0/8  |
| near-miss | Harper, can you pass me that cable?             | 5/8 | 5/8  | 0/8  |
| near-miss | I think the harbor is beautiful tonight.        | 5/8 | 0/8  | 0/8  |
| near-miss | Harvard accepted her application.               | 3/8 | 3/8  | 0/8  |
| near-miss | Barber shop is closed today.                    | 1/8 | 1/8  | 0/8  |

Positives kept per speaker (gigaspeech-3.3M):

| speaker  | rule         | +ASR         |
| -------- | ------------ | ------------ |
| daniel   | 11/11 (100%) | 8/11 (73%)   |
| eddy     | 11/11 (100%) | 10/11 (91%)  |
| flo      | 11/11 (100%) | 8/11 (73%)   |
| karen    | 11/11 (100%) | 6/11 (55%)   |
| moira    | 8/11 (73%)   | 6/11 (55%)   |
| rishi    | 11/11 (100%) | 5/11 (45%)   |
| samantha | 11/11 (100%) | 11/11 (100%) |
| tessa    | 11/11 (100%) | 1/11 (9%)    |

Positives rejected after rule + ASR:

- daniel: “Harbor, open the last pull request.” (ASR: “harder open the last ball rip”)
- daniel: “Harbor, can you check why CI failed?” (ASR: “"Haba" Can you check like...”)
- daniel: “Harbor, read me the last error message.” (ASR: “Haba, read me the last error.”)
- karen: “Harbor, what's the weather like tomorrow?” (ASR: “What's the way the life?”)
- karen: “Harbor.... What's the status of the build?” (ASR: “What?”)
- karen: “Harbor, can you check why CI failed?” (ASR: “Can you check why?”)
- karen: “Harbor.... Run the linter on the voice crate.” (ASR: “Hada, run.”)
- karen: “Harbor, read me the last error message.” (ASR: “"Haba, read me the last error”)
- moira: “Harbor, run the tests.” (ASR: “Hother, run the test.”)
- moira: “Harbor, what's the weather like tomorrow?” (ASR: “Howder, what's the weather like?”)
- moira: “Harbor, open the last pull request.” (ASR: “Harder, open the last bullet.”)
- moira: “Harbor, please summarize what changed since yesterday.” (ASR: “Harder, please sum her up”)
- moira: “Harbor, read me the last error message.” (ASR: “Harder, read me the last error.”)
- rishi: “Harbor, open the last pull request.” (ASR: “Haba, open the last full rig.”)
- rishi: “Harbor, please summarize what changed since yesterday.” (ASR: “Haba, please summarize.”)
- rishi: “Harbor, can you check why CI failed?” (ASR: “"Haba, can you check white?"”)
- rishi: “Harbor, commit and push.” (ASR: “Haba, commit and push.”)
- rishi: “Harbor.... Run the linter on the voice crate.” (ASR: “Haba, Randa.”)
- rishi: “Harbor, read me the last error message.” (ASR: “Haba, read me the last error.”)
- tessa: “Harbor, run the tests.” (ASR: “However, run the test.”)
- tessa: “Harbor, what's the weather like tomorrow?” (ASR: “However, what's the weather like?”)
- tessa: “Harbor.... What's the status of the build?” (ASR: “other one.”)
- tessa: “Harbor, open the last pull request.” (ASR: “However, open the last pool with.”)
- tessa: “Harbor, please summarize what changed since yesterday.” (ASR: “"Pava, please summarize."”)
- tessa: “Harbor, can you check why CI failed?” (ASR: “can you check one?”)

### Wake name "Jarvis"

Trials (main set): 16 positives, 0 near-misses, 88 neutral, 176 other-name, 24 long passages. "rule" = first keyword token within 0.5 s of the speech onset (Silero VAD segment start); "+ASR" = rule, and whisper tiny.en's transcript of the segment's first 1.5 s opens with the name (Levenshtein ratio ≥ 0.8).

**gigaspeech-3.3M** (6.0 MB; keywords `▁JA R VI S @JARVIS`)

| boost | threshold | positives hit | near-miss FA | neutral FA | other-name FA | long-speech FA | positives (rule) | all negatives FA (rule) |
| ----- | --------- | ------------- | ------------ | ---------- | ------------- | -------------- | ---------------- | ----------------------- |
| 1.0   | 0.05      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 1.0   | 0.10      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 1.0   | 0.15      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 1.0   | 0.20      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 1.0   | 0.25      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 1.0   | 0.30      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 1.0   | 0.40      | 11/16 (69%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 11/16 (69%)      | 0/288 (0%)              |
| 2.0   | 0.05      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 2.0   | 0.10      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 2.0   | 0.15      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 2.0   | 0.20      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 2.0   | 0.25      | 12/16 (75%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 12/16 (75%)      | 0/288 (0%)              |
| 2.0   | 0.30      | 7/16 (44%)    | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 7/16 (44%)       | 0/288 (0%)              |
| 2.0   | 0.40      | 5/16 (31%)    | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 5/16 (31%)       | 0/288 (0%)              |

**zh-en-3M-chunk16** (5.4 MB; keywords `JH AA1 R V AH0 S @JARVIS`)

| boost | threshold | positives hit | near-miss FA | neutral FA | other-name FA | long-speech FA | positives (rule) | all negatives FA (rule) |
| ----- | --------- | ------------- | ------------ | ---------- | ------------- | -------------- | ---------------- | ----------------------- |
| 1.0   | 0.05      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 1.0   | 0.10      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 1.0   | 0.15      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 1.0   | 0.20      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 1.0   | 0.25      | 12/16 (75%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 12/16 (75%)      | 0/288 (0%)              |
| 1.0   | 0.30      | 12/16 (75%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 12/16 (75%)      | 0/288 (0%)              |
| 1.0   | 0.40      | 11/16 (69%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 11/16 (69%)      | 0/288 (0%)              |
| 2.0   | 0.05      | 15/16 (94%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 15/16 (94%)      | 0/288 (0%)              |
| 2.0   | 0.10      | 15/16 (94%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 15/16 (94%)      | 0/288 (0%)              |
| 2.0   | 0.15      | 15/16 (94%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 15/16 (94%)      | 0/288 (0%)              |
| 2.0   | 0.20      | 14/16 (88%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 14/16 (88%)      | 0/288 (0%)              |
| 2.0   | 0.25      | 14/16 (88%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 14/16 (88%)      | 0/288 (0%)              |
| 2.0   | 0.30      | 12/16 (75%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 12/16 (75%)      | 0/288 (0%)              |
| 2.0   | 0.40      | 6/16 (38%)    | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 6/16 (38%)       | 0/288 (0%)              |

**zh-en-3M-chunk8** (5.4 MB; keywords `JH AA1 R V AH0 S @JARVIS`)

| boost | threshold | positives hit | near-miss FA | neutral FA | other-name FA | long-speech FA | positives (rule) | all negatives FA (rule) |
| ----- | --------- | ------------- | ------------ | ---------- | ------------- | -------------- | ---------------- | ----------------------- |
| 1.0   | 0.05      | 11/16 (69%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 11/16 (69%)      | 0/288 (0%)              |
| 1.0   | 0.10      | 11/16 (69%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 11/16 (69%)      | 0/288 (0%)              |
| 1.0   | 0.15      | 11/16 (69%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 11/16 (69%)      | 0/288 (0%)              |
| 1.0   | 0.20      | 11/16 (69%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 11/16 (69%)      | 0/288 (0%)              |
| 1.0   | 0.25      | 11/16 (69%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 11/16 (69%)      | 0/288 (0%)              |
| 1.0   | 0.30      | 11/16 (69%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 11/16 (69%)      | 0/288 (0%)              |
| 1.0   | 0.40      | 8/16 (50%)    | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 8/16 (50%)       | 0/288 (0%)              |
| 2.0   | 0.05      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 2.0   | 0.10      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 2.0   | 0.15      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 2.0   | 0.20      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 2.0   | 0.25      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 2.0   | 0.30      | 13/16 (81%)   | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 13/16 (81%)      | 0/288 (0%)              |
| 2.0   | 0.40      | 6/16 (38%)    | –            | 0/88 (0%)  | 0/176 (0%)    | 0/24 (0%)      | 6/16 (38%)       | 0/288 (0%)              |

**Best config per model** (most positives kept under the rule, then fewest false accepts, then the highest threshold):

| model            | boost / thr | pos raw     | neg FA raw | pos rule    | near-miss FA rule | neg FA rule | pos +ASR    | near-miss FA +ASR | neg FA +ASR | ms per s audio (1 thread) | hit reported after name onset (median) |
| ---------------- | ----------- | ----------- | ---------- | ----------- | ----------------- | ----------- | ----------- | ----------------- | ----------- | ------------------------- | -------------------------------------- |
| gigaspeech-3.3M  | 1.0 / 0.30  | 13/16 (81%) | 0/288 (0%) | 13/16 (81%) | –                 | 0/288 (0%)  | 12/16 (75%) | –                 | 0/288 (0%)  | 15.4                      | 0.98 s                                 |
| zh-en-3M-chunk16 | 2.0 / 0.15  | 15/16 (94%) | 0/288 (0%) | 15/16 (94%) | –                 | 0/288 (0%)  | 14/16 (88%) | –                 | 0/288 (0%)  | 14.0                      | 0.88 s                                 |
| zh-en-3M-chunk8  | 2.0 / 0.30  | 13/16 (81%) | 0/288 (0%) | 13/16 (81%) | –                 | 0/288 (0%)  | 12/16 (75%) | –                 | 0/288 (0%)  | 18.9                      | 0.88 s                                 |

**Onset-rule tolerance** (gigaspeech-3.3M, boost 1.0, threshold 0.30):

| max lead | positives kept | near-miss FA |
| -------- | -------------- | ------------ |
| 0.3 s    | 12/16 (75%)    | –            |
| 0.5 s    | 13/16 (81%)    | –            |
| 0.8 s    | 13/16 (81%)    | –            |

Keyword start minus speech onset: positives median 0.16 s (max 0.32 s).

**ASR name-match strictness** (gigaspeech-3.3M, after the onset rule; Levenshtein ratio of the first transcript word(s) to the name):

| min similarity | positives kept | near-miss FA | all negatives FA |
| -------------- | -------------- | ------------ | ---------------- |
| 0.5            | 12/16 (75%)    | –            | 0/288 (0%)       |
| 0.6            | 12/16 (75%)    | –            | 0/288 (0%)       |
| 0.7            | 12/16 (75%)    | –            | 0/288 (0%)       |
| 0.8            | 12/16 (75%)    | –            | 0/288 (0%)       |
| 0.9            | 11/16 (69%)    | –            | 0/288 (0%)       |

Positives kept per speaker (gigaspeech-3.3M):

| speaker  | rule       | +ASR       |
| -------- | ---------- | ---------- |
| daniel   | 2/2 (100%) | 2/2 (100%) |
| eddy     | 2/2 (100%) | 2/2 (100%) |
| flo      | 2/2 (100%) | 2/2 (100%) |
| karen    | 1/2 (50%)  | 1/2 (50%)  |
| moira    | 2/2 (100%) | 2/2 (100%) |
| rishi    | 0/2 (0%)   | 0/2 (0%)   |
| samantha | 2/2 (100%) | 2/2 (100%) |
| tessa    | 2/2 (100%) | 1/2 (50%)  |

"Hey Jarvis, …" utterances (gigaspeech-3.3M; not counted above): raw 17/24 (71%), rule 14/24 (58%), +ASR 0/24 (0%).

Positives rejected after rule + ASR:

- karen: “Jarvis, what time is it?” (ASR: “Jarvis, what time is it?”)
- rishi: “Jarvis, run the tests.” (ASR: “Jarvis, run the tank”)
- rishi: “Jarvis, what time is it?” (ASR: “Jarvis, what time?”)
- tessa: “Jarvis, what time is it?” (ASR: “Jogas, what time is it?”)

ASR confirmation cost (whisper tiny.en (int8, sherpa-onnx), 102.8 MB): 151 ms per 1.5 s clip on one thread, run only after a keyword hit.

### Reference: openWakeWord "hey jarvis"

A dedicated, pre-trained wake-phrase model (melspectrogram + shared embedding + 1 small classifier). It only knows phrases it was trained on; it cannot be pointed at an arbitrary name.

| threshold | "Hey Jarvis, …" | "Jarvis, …" (no hey) | all other utterances FA |
| --------- | --------------- | -------------------- | ----------------------- |
| 0.3       | 24/24 (100%)    | 14/16 (88%)          | 0/288 (0%)              |
| 0.5       | 24/24 (100%)    | 9/16 (56%)           | 0/288 (0%)              |
| 0.7       | 24/24 (100%)    | 9/16 (56%)           | 0/288 (0%)              |

Size 3.7 MB (all three ONNX files); 26.6 ms per second of audio (Python loop, onnxruntime).

## Stage 2c: speaker verification

The two English VoxCeleb CAM++ exports (`wespeaker_en_voxceleb_CAM++`, `3dspeaker_speech_campplus_sv_en_voxceleb_16k`) are not in this table: with sherpa-onnx 1.13.2 and 1.13.8 they do not separate even sherpa's own reference speakers (different speakers score 0.85–0.98), while the zh-cn and zh/en CAM++ exports do; the zh/en "advanced" CAM++ stands in for CAM++.

Targets: daniel, eddy, flo, karen, moira, rishi, samantha, tessa (each enrolled from its 3 enrollment passages, mean of L2-normalised embeddings). Probes: every non-enrollment utterance (~2–4 s, i.e. the utterance a wake hit would hand to stage 2). Impostors: all other speakers' probes (7 other speaker(s)). Scores are cosine similarities; one global threshold for all targets (as a product would ship).

| model                                                  | size    | dim | EER (all probes) | EER (wake utterances) | thr @ EER | thr @ FAR 1% / FRR | mean target | mean impostor | ms / utterance (1 thread) | ms per s audio |
| ------------------------------------------------------ | ------- | --- | ---------------- | --------------------- | --------- | ------------------ | ----------- | ------------- | ------------------------- | -------------- |
| 3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced | 28.3 MB | 192 | 0.7%             | 0.9%                  | 0.68      | 0.68 / 1%          | 0.86        | 0.35          | 49 ms                     | 18             |
| 3dspeaker_speech_eres2net_sv_en_voxceleb_16k           | 26.5 MB | 192 | 0.7%             | 0.8%                  | 0.60      | 0.59 / 0%          | 0.83        | 0.23          | 136 ms                    | 49             |
| 3dspeaker_speech_eres2netv2_sv_zh-cn_16k-common        | 71.4 MB | 192 | 1.9%             | 3.1%                  | 0.73      | 0.74 / 3%          | 0.88        | 0.48          | 334 ms                    | 120            |
| nemo_en_titanet_small                                  | 40.3 MB | 192 | 0.7%             | 0.9%                  | 0.64      | 0.63 / 1%          | 0.86        | 0.25          | 36 ms                     | 13             |
| wespeaker_en_voxceleb_resnet34                         | 26.5 MB | 256 | 3.9%             | 4.9%                  | 0.81      | 0.84 / 10%         | 0.91        | 0.62          | 182 ms                    | 65             |

Per target speaker (target mean / min score; hardest impostor speaker and its mean; max impostor score; per-target EER):

<details><summary>3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced</summary>

| target   | target mean | target min | hardest impostor | its mean | max impostor | EER  |
| -------- | ----------- | ---------- | ---------------- | -------- | ------------ | ---- |
| daniel   | 0.87        | 0.66       | tessa            | 0.34     | 0.43         | 0.0% |
| eddy     | 0.87        | 0.75       | flo              | 0.47     | 0.58         | 0.0% |
| flo      | 0.84        | 0.71       | eddy             | 0.48     | 0.58         | 0.0% |
| karen    | 0.87        | 0.74       | samantha         | 0.65     | 0.74         | 0.4% |
| moira    | 0.86        | 0.73       | tessa            | 0.52     | 0.60         | 0.0% |
| rishi    | 0.87        | 0.64       | samantha         | 0.39     | 0.47         | 0.0% |
| samantha | 0.88        | 0.78       | karen            | 0.64     | 0.74         | 0.0% |
| tessa    | 0.85        | 0.74       | moira            | 0.53     | 0.59         | 0.0% |

</details>

<details><summary>3dspeaker_speech_eres2net_sv_en_voxceleb_16k</summary>

| target   | target mean | target min | hardest impostor | its mean | max impostor | EER  |
| -------- | ----------- | ---------- | ---------------- | -------- | ------------ | ---- |
| daniel   | 0.84        | 0.57       | rishi            | 0.30     | 0.40         | 0.0% |
| eddy     | 0.83        | 0.75       | flo              | 0.27     | 0.39         | 0.0% |
| flo      | 0.78        | 0.67       | tessa            | 0.32     | 0.45         | 0.0% |
| karen    | 0.84        | 0.67       | samantha         | 0.56     | 0.64         | 0.0% |
| moira    | 0.86        | 0.60       | tessa            | 0.45     | 0.56         | 0.0% |
| rishi    | 0.84        | 0.60       | samantha         | 0.31     | 0.40         | 0.0% |
| samantha | 0.86        | 0.74       | karen            | 0.55     | 0.72         | 0.0% |
| tessa    | 0.82        | 0.67       | moira            | 0.49     | 0.57         | 0.0% |

</details>

<details><summary>3dspeaker_speech_eres2netv2_sv_zh-cn_16k-common</summary>

| target   | target mean | target min | hardest impostor | its mean | max impostor | EER  |
| -------- | ----------- | ---------- | ---------------- | -------- | ------------ | ---- |
| daniel   | 0.88        | 0.68       | rishi            | 0.58     | 0.66         | 0.0% |
| eddy     | 0.86        | 0.69       | flo              | 0.59     | 0.66         | 0.0% |
| flo      | 0.88        | 0.77       | eddy             | 0.57     | 0.67         | 0.0% |
| karen    | 0.89        | 0.70       | samantha         | 0.71     | 0.79         | 2.6% |
| moira    | 0.89        | 0.71       | tessa            | 0.66     | 0.75         | 2.1% |
| rishi    | 0.89        | 0.73       | samantha         | 0.52     | 0.60         | 0.0% |
| samantha | 0.89        | 0.69       | karen            | 0.71     | 0.80         | 2.6% |
| tessa    | 0.87        | 0.73       | moira            | 0.69     | 0.75         | 2.1% |

</details>

<details><summary>nemo_en_titanet_small</summary>

| target   | target mean | target min | hardest impostor | its mean | max impostor | EER  |
| -------- | ----------- | ---------- | ---------------- | -------- | ------------ | ---- |
| daniel   | 0.85        | 0.59       | tessa            | 0.27     | 0.46         | 0.0% |
| eddy     | 0.88        | 0.71       | flo              | 0.46     | 0.57         | 0.0% |
| flo      | 0.85        | 0.72       | eddy             | 0.49     | 0.55         | 0.0% |
| karen    | 0.88        | 0.64       | samantha         | 0.60     | 0.71         | 2.6% |
| moira    | 0.87        | 0.66       | tessa            | 0.44     | 0.56         | 0.0% |
| rishi    | 0.85        | 0.61       | samantha         | 0.35     | 0.40         | 0.0% |
| samantha | 0.87        | 0.74       | karen            | 0.60     | 0.68         | 0.0% |
| tessa    | 0.84        | 0.67       | moira            | 0.46     | 0.53         | 0.0% |

</details>

<details><summary>wespeaker_en_voxceleb_resnet34</summary>

| target   | target mean | target min | hardest impostor | its mean | max impostor | EER   |
| -------- | ----------- | ---------- | ---------------- | -------- | ------------ | ----- |
| daniel   | 0.91        | 0.73       | rishi            | 0.78     | 0.86         | 4.7%  |
| eddy     | 0.92        | 0.81       | daniel           | 0.77     | 0.86         | 4.9%  |
| flo      | 0.90        | 0.80       | tessa            | 0.75     | 0.82         | 0.6%  |
| karen    | 0.91        | 0.74       | samantha         | 0.82     | 0.88         | 10.5% |
| moira    | 0.89        | 0.75       | karen            | 0.68     | 0.78         | 0.4%  |
| rishi    | 0.89        | 0.69       | daniel           | 0.76     | 0.82         | 5.3%  |
| samantha | 0.91        | 0.79       | karen            | 0.81     | 0.88         | 4.7%  |
| tessa    | 0.92        | 0.82       | flo              | 0.75     | 0.82         | 0.4%  |

</details>
