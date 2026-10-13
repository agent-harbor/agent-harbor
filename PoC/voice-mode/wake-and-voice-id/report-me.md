# Wake name and voice ID: `me`

Generated 2026-10-12 20:05 from `/Users/zahary/.cache/agent-harbor/voice-poc/wake-and-voice-id/results-me.json`. Sets: `/Users/zahary/.cache/agent-harbor/voice-poc/recordings/me`, `/Users/zahary/.cache/agent-harbor/voice-poc/recordings/synthetic`. 41 main-set files, 1 speaker(s), 2.3 min of audio. CPU times are single-threaded inference on this machine (8 files in parallel).

## Stage 1 + 2a/2b: wake name

### Wake name "Harbor"

Trials (main set): 11 positives, 11 near-misses, 11 neutral, 5 other-name, 3 long passages. "rule" = first keyword token within 0.5 s of the speech onset (Silero VAD segment start); "+ASR" = rule, and whisper tiny.en's transcript of the segment's first 1.5 s opens with the name (Levenshtein ratio ≥ 0.8).

**gigaspeech-3.3M** (6.0 MB; keywords `▁HA R B OR @HARBOR`)

| boost | threshold | positives hit | near-miss FA | neutral FA | other-name FA | long-speech FA | positives (rule) | all negatives FA (rule) |
| ----- | --------- | ------------- | ------------ | ---------- | ------------- | -------------- | ---------------- | ----------------------- |
| 1.0   | 0.05      | 5/11 (45%)    | 6/11 (55%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 5/11 (45%)       | 3/30 (10%)              |
| 1.0   | 0.10      | 5/11 (45%)    | 6/11 (55%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 5/11 (45%)       | 3/30 (10%)              |
| 1.0   | 0.15      | 5/11 (45%)    | 6/11 (55%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 5/11 (45%)       | 3/30 (10%)              |
| 1.0   | 0.20      | 5/11 (45%)    | 6/11 (55%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 5/11 (45%)       | 3/30 (10%)              |
| 1.0   | 0.25      | 5/11 (45%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 5/11 (45%)       | 2/30 (7%)               |
| 1.0   | 0.30      | 3/11 (27%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 3/11 (27%)       | 2/30 (7%)               |
| 1.0   | 0.40      | 2/11 (18%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 2/11 (18%)       | 2/30 (7%)               |
| 2.0   | 0.05      | 5/11 (45%)    | 6/11 (55%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 5/11 (45%)       | 3/30 (10%)              |
| 2.0   | 0.10      | 5/11 (45%)    | 6/11 (55%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 5/11 (45%)       | 3/30 (10%)              |
| 2.0   | 0.15      | 5/11 (45%)    | 6/11 (55%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 5/11 (45%)       | 3/30 (10%)              |
| 2.0   | 0.20      | 4/11 (36%)    | 6/11 (55%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 4/11 (36%)       | 3/30 (10%)              |
| 2.0   | 0.25      | 3/11 (27%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 3/11 (27%)       | 2/30 (7%)               |
| 2.0   | 0.30      | 2/11 (18%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 2/11 (18%)       | 2/30 (7%)               |
| 2.0   | 0.40      | 1/11 (9%)     | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 1/11 (9%)        | 2/30 (7%)               |

**zh-en-3M-chunk16** (5.4 MB; keywords `HH AA1 R B ER0 @HARBOR`)

| boost | threshold | positives hit | near-miss FA | neutral FA | other-name FA | long-speech FA | positives (rule) | all negatives FA (rule) |
| ----- | --------- | ------------- | ------------ | ---------- | ------------- | -------------- | ---------------- | ----------------------- |
| 1.0   | 0.05      | 6/11 (55%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 6/11 (55%)       | 2/30 (7%)               |
| 1.0   | 0.10      | 6/11 (55%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 6/11 (55%)       | 2/30 (7%)               |
| 1.0   | 0.15      | 6/11 (55%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 6/11 (55%)       | 2/30 (7%)               |
| 1.0   | 0.20      | 5/11 (45%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 5/11 (45%)       | 2/30 (7%)               |
| 1.0   | 0.25      | 4/11 (36%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 4/11 (36%)       | 2/30 (7%)               |
| 1.0   | 0.30      | 3/11 (27%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 3/11 (27%)       | 2/30 (7%)               |
| 1.0   | 0.40      | 3/11 (27%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 3/11 (27%)       | 2/30 (7%)               |
| 2.0   | 0.05      | 8/11 (73%)    | 6/11 (55%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 8/11 (73%)       | 3/30 (10%)              |
| 2.0   | 0.10      | 8/11 (73%)    | 6/11 (55%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 8/11 (73%)       | 3/30 (10%)              |
| 2.0   | 0.15      | 8/11 (73%)    | 6/11 (55%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 8/11 (73%)       | 3/30 (10%)              |
| 2.0   | 0.20      | 7/11 (64%)    | 6/11 (55%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 7/11 (64%)       | 3/30 (10%)              |
| 2.0   | 0.25      | 5/11 (45%)    | 6/11 (55%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 5/11 (45%)       | 3/30 (10%)              |
| 2.0   | 0.30      | 2/11 (18%)    | 6/11 (55%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 2/11 (18%)       | 3/30 (10%)              |
| 2.0   | 0.40      | 1/11 (9%)     | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 1/11 (9%)        | 2/30 (7%)               |

**zh-en-3M-chunk8** (5.4 MB; keywords `HH AA1 R B ER0 @HARBOR`)

| boost | threshold | positives hit | near-miss FA | neutral FA | other-name FA | long-speech FA | positives (rule) | all negatives FA (rule) |
| ----- | --------- | ------------- | ------------ | ---------- | ------------- | -------------- | ---------------- | ----------------------- |
| 1.0   | 0.05      | 4/11 (36%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 4/11 (36%)       | 2/30 (7%)               |
| 1.0   | 0.10      | 4/11 (36%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 4/11 (36%)       | 2/30 (7%)               |
| 1.0   | 0.15      | 4/11 (36%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 4/11 (36%)       | 2/30 (7%)               |
| 1.0   | 0.20      | 4/11 (36%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 4/11 (36%)       | 2/30 (7%)               |
| 1.0   | 0.25      | 4/11 (36%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 4/11 (36%)       | 2/30 (7%)               |
| 1.0   | 0.30      | 4/11 (36%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 4/11 (36%)       | 2/30 (7%)               |
| 1.0   | 0.40      | 2/11 (18%)    | 3/11 (27%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 2/11 (18%)       | 0/30 (0%)               |
| 2.0   | 0.05      | 6/11 (55%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 6/11 (55%)       | 2/30 (7%)               |
| 2.0   | 0.10      | 6/11 (55%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 6/11 (55%)       | 2/30 (7%)               |
| 2.0   | 0.15      | 6/11 (55%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 6/11 (55%)       | 2/30 (7%)               |
| 2.0   | 0.20      | 3/11 (27%)    | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 3/11 (27%)       | 2/30 (7%)               |
| 2.0   | 0.25      | 1/11 (9%)     | 5/11 (45%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 1/11 (9%)        | 2/30 (7%)               |
| 2.0   | 0.30      | 1/11 (9%)     | 4/11 (36%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 1/11 (9%)        | 1/30 (3%)               |
| 2.0   | 0.40      | 0/11 (0%)     | 2/11 (18%)   | 0/11 (0%)  | 0/5 (0%)      | 0/3 (0%)       | 0/11 (0%)        | 0/30 (0%)               |

**Best config per model** (most positives kept under the rule, then fewest false accepts, then the highest threshold):

| model            | boost / thr | pos raw    | neg FA raw | pos rule   | near-miss FA rule | neg FA rule | pos +ASR  | near-miss FA +ASR | neg FA +ASR | ms per s audio (1 thread) | hit reported after name onset (median) |
| ---------------- | ----------- | ---------- | ---------- | ---------- | ----------------- | ----------- | --------- | ----------------- | ----------- | ------------------------- | -------------------------------------- |
| gigaspeech-3.3M  | 1.0 / 0.25  | 5/11 (45%) | 5/30 (17%) | 5/11 (45%) | 2/11 (18%)        | 2/30 (7%)   | 0/11 (0%) | 0/11 (0%)         | 0/30 (0%)   | 12.9                      | 0.76 s                                 |
| zh-en-3M-chunk16 | 2.0 / 0.15  | 8/11 (73%) | 6/30 (20%) | 8/11 (73%) | 3/11 (27%)        | 3/30 (10%)  | 0/11 (0%) | 0/11 (0%)         | 0/30 (0%)   | 43.7                      | 0.88 s                                 |
| zh-en-3M-chunk8  | 2.0 / 0.15  | 6/11 (55%) | 5/30 (17%) | 6/11 (55%) | 2/11 (18%)        | 2/30 (7%)   | 0/11 (0%) | 0/11 (0%)         | 0/30 (0%)   | 16.2                      | 0.88 s                                 |

**Onset-rule tolerance** (gigaspeech-3.3M, boost 1.0, threshold 0.25):

| max lead | positives kept | near-miss FA |
| -------- | -------------- | ------------ |
| 0.3 s    | 4/11 (36%)     | 2/11 (18%)   |
| 0.5 s    | 5/11 (45%)     | 2/11 (18%)   |
| 0.8 s    | 5/11 (45%)     | 3/11 (27%)   |

Keyword start minus speech onset: positives median 0.12 s (max 0.32 s); near-miss hits median 0.74 s (min 0.08 s).

**ASR name-match strictness** (gigaspeech-3.3M, after the onset rule; Levenshtein ratio of the first transcript word(s) to the name):

| min similarity | positives kept | near-miss FA | all negatives FA |
| -------------- | -------------- | ------------ | ---------------- |
| 0.5            | 1/11 (9%)      | 0/11 (0%)    | 0/30 (0%)        |
| 0.6            | 0/11 (0%)      | 0/11 (0%)    | 0/30 (0%)        |
| 0.7            | 0/11 (0%)      | 0/11 (0%)    | 0/30 (0%)        |
| 0.8            | 0/11 (0%)      | 0/11 (0%)    | 0/30 (0%)        |
| 0.9            | 0/11 (0%)      | 0/11 (0%)    | 0/30 (0%)        |

False accepts by prompt (gigaspeech-3.3M):

| group     | prompt                                   | raw | rule | +ASR |
| --------- | ---------------------------------------- | --- | ---- | ---- |
| near-miss | Arbor Day is next week.                  | 1/1 | 1/1  | 0/1  |
| near-miss | Harvard accepted her application.        | 1/1 | 1/1  | 0/1  |
| near-miss | I think the harbor is beautiful tonight. | 1/1 | 0/1  | 0/1  |
| near-miss | Let's meet at the harbor after lunch.    | 1/1 | 0/1  | 0/1  |
| near-miss | We sailed into the harbour at dawn.      | 1/1 | 0/1  | 0/1  |

Positives kept per speaker (gigaspeech-3.3M):

| speaker | rule       | +ASR      |
| ------- | ---------- | --------- |
| user    | 5/11 (45%) | 0/11 (0%) |

Positives rejected after rule + ASR:

- user: “Harbor, run the tests.” (ASR: “hardware run the best”)
- user: “Harbor, what's the weather like tomorrow?” (ASR: “How about what's the weather like?”)
- user: “Harbor.... What's the status of the build?” (ASR: “However.”)
- user: “Harbor, open the last pull request.” (ASR: “However, open the last puric.”)
- user: “Harbor, stop.” (ASR: “hardware stop.”)
- user: “Harbor, please summarize what changed since yesterday.” (ASR: “Alright, what change things?”)
- user: “Harbor, can you check why CI failed?” (ASR: “Power.”)
- user: “Harbor, commit and push.” (ASR: “I'm working with tempos.”)
- user: “Harbor.... Run the linter on the voice crate.” (ASR: “however”)
- user: “Harbor, cancel that.” (ASR: “hardware”)
- user: “Harbor, read me the last error message.” (ASR: “Have a ring in the last ever message.”)

### Wake name "Jarvis"

Trials (main set): 2 positives, 0 near-misses, 11 neutral, 22 other-name, 3 long passages. "rule" = first keyword token within 0.5 s of the speech onset (Silero VAD segment start); "+ASR" = rule, and whisper tiny.en's transcript of the segment's first 1.5 s opens with the name (Levenshtein ratio ≥ 0.8).

**gigaspeech-3.3M** (6.0 MB; keywords `▁JA R VI S @JARVIS`)

| boost | threshold | positives hit | near-miss FA | neutral FA | other-name FA | long-speech FA | positives (rule) | all negatives FA (rule) |
| ----- | --------- | ------------- | ------------ | ---------- | ------------- | -------------- | ---------------- | ----------------------- |
| 1.0   | 0.05      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.10      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.15      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.20      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.25      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.30      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.40      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.05      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.10      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.15      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.20      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.25      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.30      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.40      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |

**zh-en-3M-chunk16** (5.4 MB; keywords `JH AA1 R V AH0 S @JARVIS`)

| boost | threshold | positives hit | near-miss FA | neutral FA | other-name FA | long-speech FA | positives (rule) | all negatives FA (rule) |
| ----- | --------- | ------------- | ------------ | ---------- | ------------- | -------------- | ---------------- | ----------------------- |
| 1.0   | 0.05      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.10      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.15      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.20      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.25      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.30      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.40      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.05      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.10      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.15      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.20      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.25      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.30      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.40      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |

**zh-en-3M-chunk8** (5.4 MB; keywords `JH AA1 R V AH0 S @JARVIS`)

| boost | threshold | positives hit | near-miss FA | neutral FA | other-name FA | long-speech FA | positives (rule) | all negatives FA (rule) |
| ----- | --------- | ------------- | ------------ | ---------- | ------------- | -------------- | ---------------- | ----------------------- |
| 1.0   | 0.05      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.10      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.15      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.20      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.25      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.30      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 1.0   | 0.40      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.05      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.10      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.15      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.20      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.25      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.30      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |
| 2.0   | 0.40      | 0/2 (0%)      | –            | 0/11 (0%)  | 0/22 (0%)     | 0/3 (0%)       | 0/2 (0%)         | 0/36 (0%)               |

**Best config per model** (most positives kept under the rule, then fewest false accepts, then the highest threshold):

| model            | boost / thr | pos raw  | neg FA raw | pos rule | near-miss FA rule | neg FA rule | pos +ASR | near-miss FA +ASR | neg FA +ASR | ms per s audio (1 thread) | hit reported after name onset (median) |
| ---------------- | ----------- | -------- | ---------- | -------- | ----------------- | ----------- | -------- | ----------------- | ----------- | ------------------------- | -------------------------------------- |
| gigaspeech-3.3M  | 1.0 / 0.40  | 0/2 (0%) | 0/36 (0%)  | 0/2 (0%) | –                 | 0/36 (0%)   | 0/2 (0%) | –                 | 0/36 (0%)   | 13.7                      | –                                      |
| zh-en-3M-chunk16 | 1.0 / 0.40  | 0/2 (0%) | 0/36 (0%)  | 0/2 (0%) | –                 | 0/36 (0%)   | 0/2 (0%) | –                 | 0/36 (0%)   | 12.7                      | –                                      |
| zh-en-3M-chunk8  | 1.0 / 0.40  | 0/2 (0%) | 0/36 (0%)  | 0/2 (0%) | –                 | 0/36 (0%)   | 0/2 (0%) | –                 | 0/36 (0%)   | 21.9                      | –                                      |

**Onset-rule tolerance** (gigaspeech-3.3M, boost 1.0, threshold 0.40):

| max lead | positives kept | near-miss FA |
| -------- | -------------- | ------------ |
| 0.3 s    | 0/2 (0%)       | –            |
| 0.5 s    | 0/2 (0%)       | –            |
| 0.8 s    | 0/2 (0%)       | –            |

**ASR name-match strictness** (gigaspeech-3.3M, after the onset rule; Levenshtein ratio of the first transcript word(s) to the name):

| min similarity | positives kept | near-miss FA | all negatives FA |
| -------------- | -------------- | ------------ | ---------------- |
| 0.5            | 0/2 (0%)       | –            | 0/36 (0%)        |
| 0.6            | 0/2 (0%)       | –            | 0/36 (0%)        |
| 0.7            | 0/2 (0%)       | –            | 0/36 (0%)        |
| 0.8            | 0/2 (0%)       | –            | 0/36 (0%)        |
| 0.9            | 0/2 (0%)       | –            | 0/36 (0%)        |

Positives kept per speaker (gigaspeech-3.3M):

| speaker | rule     | +ASR     |
| ------- | -------- | -------- |
| user    | 0/2 (0%) | 0/2 (0%) |

"Hey Jarvis, …" utterances (gigaspeech-3.3M; not counted above): raw 1/3 (33%), rule 1/3 (33%), +ASR 0/3 (0%).

Positives rejected after rule + ASR:

- user: “Jarvis, run the tests.” (ASR: “There is run the test.”)
- user: “Jarvis, what time is it?” (ASR: “Jervis, what time is it?”)

ASR confirmation cost (whisper tiny.en (int8, sherpa-onnx), 102.8 MB): 750 ms per 1.5 s clip on one thread, run only after a keyword hit.

### Reference: openWakeWord "hey jarvis"

A dedicated, pre-trained wake-phrase model (melspectrogram + shared embedding + 1 small classifier). It only knows phrases it was trained on; it cannot be pointed at an arbitrary name.

| threshold | "Hey Jarvis, …" | "Jarvis, …" (no hey) | all other utterances FA |
| --------- | --------------- | -------------------- | ----------------------- |
| 0.3       | 3/3 (100%)      | 0/2 (0%)             | 0/36 (0%)               |
| 0.5       | 2/3 (67%)       | 0/2 (0%)             | 0/36 (0%)               |
| 0.7       | 2/3 (67%)       | 0/2 (0%)             | 0/36 (0%)               |

Size 3.7 MB (all three ONNX files); 22.6 ms per second of audio (Python loop, onnxruntime).

## Stage 2c: speaker verification

The two English VoxCeleb CAM++ exports (`wespeaker_en_voxceleb_CAM++`, `3dspeaker_speech_campplus_sv_en_voxceleb_16k`) are not in this table: with sherpa-onnx 1.13.2 and 1.13.8 they do not separate even sherpa's own reference speakers (different speakers score 0.85–0.98), while the zh-cn and zh/en CAM++ exports do; the zh/en "advanced" CAM++ stands in for CAM++.

Targets: user (each enrolled from its 3 enrollment passages, mean of L2-normalised embeddings). Probes: every non-enrollment utterance (~2–4 s, i.e. the utterance a wake hit would hand to stage 2). Impostors: all other speakers' probes (8 other speaker(s)). Scores are cosine similarities; one global threshold for all targets (as a product would ship).

| model                                                  | size    | dim | EER (all probes) | EER (wake utterances) | thr @ EER | thr @ FAR 1% / FRR | mean target | mean impostor | ms / utterance (1 thread) | ms per s audio |
| ------------------------------------------------------ | ------- | --- | ---------------- | --------------------- | --------- | ------------------ | ----------- | ------------- | ------------------------- | -------------- |
| 3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced | 28.3 MB | 192 | 0.0%             | 0.0%                  | 0.43      | 0.19 / 0%          | 0.67        | 0.05          | 53 ms                     | 19             |
| 3dspeaker_speech_eres2net_sv_en_voxceleb_16k           | 26.5 MB | 192 | 0.0%             | 0.0%                  | 0.42      | 0.21 / 0%          | 0.66        | 0.03          | 138 ms                    | 50             |
| 3dspeaker_speech_eres2netv2_sv_zh-cn_16k-common        | 71.4 MB | 192 | 0.0%             | 0.0%                  | 0.62      | 0.28 / 0%          | 0.76        | 0.15          | 303 ms                    | 110            |
| nemo_en_titanet_small                                  | 40.3 MB | 192 | 0.0%             | 0.0%                  | 0.43      | 0.15 / 0%          | 0.63        | 0.02          | 36 ms                     | 13             |
| wespeaker_en_voxceleb_resnet34                         | 26.5 MB | 256 | 0.0%             | 0.0%                  | 0.53      | 0.44 / 0%          | 0.71        | 0.30          | 165 ms                    | 60             |

Per target speaker (target mean / min score; hardest impostor speaker and its mean; max impostor score; per-target EER):

<details><summary>3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced</summary>

| target | target mean | target min | hardest impostor | its mean | max impostor | EER  |
| ------ | ----------- | ---------- | ---------------- | -------- | ------------ | ---- |
| user   | 0.67        | 0.43       | rishi            | 0.14     | 0.22         | 0.0% |

</details>

<details><summary>3dspeaker_speech_eres2net_sv_en_voxceleb_16k</summary>

| target | target mean | target min | hardest impostor | its mean | max impostor | EER  |
| ------ | ----------- | ---------- | ---------------- | -------- | ------------ | ---- |
| user   | 0.66        | 0.42       | daniel           | 0.15     | 0.24         | 0.0% |

</details>

<details><summary>3dspeaker_speech_eres2netv2_sv_zh-cn_16k-common</summary>

| target | target mean | target min | hardest impostor | its mean | max impostor | EER  |
| ------ | ----------- | ---------- | ---------------- | -------- | ------------ | ---- |
| user   | 0.76        | 0.62       | daniel           | 0.21     | 0.36         | 0.0% |

</details>

<details><summary>nemo_en_titanet_small</summary>

| target | target mean | target min | hardest impostor | its mean | max impostor | EER  |
| ------ | ----------- | ---------- | ---------------- | -------- | ------------ | ---- |
| user   | 0.63        | 0.43       | karen            | 0.10     | 0.18         | 0.0% |

</details>

<details><summary>wespeaker_en_voxceleb_resnet34</summary>

| target | target mean | target min | hardest impostor | its mean | max impostor | EER  |
| ------ | ----------- | ---------- | ---------------- | -------- | ------------ | ---- |
| user   | 0.71        | 0.53       | rishi            | 0.40     | 0.46         | 0.0% |

</details>
