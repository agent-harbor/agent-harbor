<!-- cspell:disable -->

# STT prompt: on-screen identifiers (2026-11-05-m1-mini-stt-prompt)

voice-stt `http://gpu-server-002.home.arpa:8771` (deepdml/faster-whisper-large-v3-turbo-ct2), 40 identifier-heavy utterances (macOS say, voices Samantha and Daniel) over 10 screens, 3 rounds; bench: stt_prompt_bench.py; check: check_stt_prompt_results.py.

**Everyday-use figures: measured on m1-mini, the operator's desktop, under its everyday load (decided 2026-11-04 by Zahary Karadjov). They are not idle-host figures and are not comparable in absolute terms with the m4 VMP-M2 baseline.**

## Validity

WER comes from the server's transcripts (greedy decoding at temperature 0 on gpu-server-002's GPU), which the conductor host's CPU load cannot change. m1-mini everyday mode: its load and memory pressure are recorded for every round (and its 1-min load for every request), no load limit applies, and gpu-server-002 must meet guard.IdleThreshold's talker-host part; each round alternates the conditions utterance by utterance (the first one rotating), so they see the same load. At least 3 such rounds give the latency.

| round | m1-mini load before | m1-mini load after | m1-mini memory  | gpu-server-002 load before | after | GPUs busy before | latency counts |
| ----- | ------------------- | ------------------ | --------------- | -------------------------- | ----- | ---------------- | -------------- |
| 1     | 9.99                | 9.48               | warning/warning | 11.52                      | 11.92 | 0:0% 1:0%        | yes            |
| 2     | 10.72               | 11.49              | warning/warning | 10.85                      | 11.09 | 0:0% 1:0%        | yes            |
| 3     | 15.38               | 12.00              | warning/warning | 10.68                      | 12.81 | 0:0% 1:0%        | yes            |

Transcripts that differed between rounds: 0 of 240 repeats.

## Word error rate

| condition | exact WER (95 % CI) | word WER (95 % CI)  | identifier recall | utterances exact |
| --------- | ------------------- | ------------------- | ----------------- | ---------------- |
| none      | 0.743 (0.648-0.847) | 0.280 (0.204-0.364) | 0.000 (56)        | 0/40             |
| screen    | 0.486 (0.368-0.611) | 0.146 (0.078-0.228) | 0.268 (56)        | 12/40            |
| other     | 0.760 (0.650-0.872) | 0.331 (0.231-0.439) | 0.000 (56)        | 1/40             |

| paired against none | WER difference (95 % CI)  | better / worse / same | Wilcoxon p |
| ------------------- | ------------------------- | --------------------- | ---------- |
| screen-none exact   | -0.257 (-0.376 to -0.148) | 22 / 2 / 16           | 6.3e-05    |
| screen-none words   | -0.134 (-0.219 to -0.054) | 18 / 3 / 19           | 0.002335   |
| other-none exact    | +0.017 (-0.028 to +0.067) | 5 / 5 / 30            | 0.4102     |
| other-none words    | +0.050 (-0.022 to +0.142) | 6 / 6 / 28            | 0.4683     |

## Latency (request → transcript): MEASURED

| condition | requests | median s | IQR s       | max s |
| --------- | -------- | -------- | ----------- | ----- |
| none      | 120      | 0.261    | 0.244-0.288 | 0.464 |
| screen    | 120      | 0.262    | 0.243-0.296 | 0.399 |
| other     | 120      | 0.264    | 0.248-0.289 | 0.386 |

| paired against none | utterances | median difference s | Wilcoxon p |
| ------------------- | ---------- | ------------------- | ---------- |
| screen-none         | 40         | -0.000              | 0.403      |
| other-none          | 40         | +0.007              | 0.2226     |

## Errors without the prompt that the prompt fixed, and the reverse

- s1u2 ref 'Does ScreenContext call speech_started?': none 'Does Scream Context call speech started?' (4), screen 'Does ScreamContext call speech started?' (3)
- s1u4 ref 'What is STT_PROMPT_CHARS set to?': none 'What is STT prompt char said to vote?' (5), screen 'What is stt-prompt-char set to vote?' (2)
- s2u2 ref 'Is reprobuild still on dev?': none 'Is Reprobuld still on dev?' (1), screen 'is reprobuild still on dev?' (0)
- s2u3 ref 'Push agents-to-dev-2026-10-30.': none 'Push agents to dev 2026 1030.' (5), screen 'push agents-to-dev-2026-10-30' (0)
- s3u1 ref 'Where does spawn_session get the call_id?': none 'Where does Spawn Session get the call ID?' (4), screen 'Where does spawnsession get the call ID?' (3)
- s3u2 ref 'Add serde_json to ah-voice-core.': none 'Add Sergison to our voice core' (4), screen 'Add Sergison to our voice-core' (3)
- s3u3 ref 'VoiceCallResponder should hold the AcpSession.': none 'Voice call responder should hold the ACP session.' (5), screen 'VoiceCallResponder should hold the AcpSession.' (0)
- s3u4 ref 'Replace the ah_rest_client call with tokio.': none 'Replace the arrest client call with TOKYO.' (3), screen 'Replace the ah-rest client call with tokio' (2)
- s5u1 ref 'LeadingSilenceTrimmer drops too much.': none 'Leading silence trimmer drops too much.' (3), screen 'leadingSilenceTrimmer drops too much' (0)
- s5u3 ref 'Set x_prefill to commit for this run.': none 'set x pre-fill to commit for this run' (2), screen 'set xprefill to commit for this run' (1)
- s6u3 ref 'BenchLock is held by another session.': none 'Bench lock is held by another session.' (2), screen 'BenchLock is held by another session' (0)
- s7u2 ref 'Is reprobuild-pm on latest?': none 'Is Reproboiled PM on Latest?' (2), screen 'is reprobuild-pm on latest.' (0)
- s7u3 ref 'Sync reprobuild-llm-agent-packages.': none 'Sync Reprobooled LLM Agent Packages' (4), screen 'sync-reprobuild-llm-agent-packages' (2)
- s7u4 ref 'Check the profiles in repro-workspace.toml.': none 'Check the profiles in ReproWorkspace.com' (1), screen 'check the profiles in repro-workspace.toml' (0)
- s8u2 ref 'Where is DomainErrorCorrector used?': none 'Where is domain error corrector used?' (3), screen 'Where is DomainErrorCorrector used?' (0)
- s8u4 ref 'Link Milestones-Files.md from User-Onboarding.md.': none 'Link milestonesfiles.md from useronboarding.md' (2), screen 'LinkMilestonesFiles.md from UserOnboarding.md' (3)
- s9u1 ref 'VoiceCallPanel should take the callId.': none 'Voice call panel should take the call ID.' (5), screen 'VoiceCallPanel should take the call ID' (2)
- s9u2 ref 'Does useVoiceSession reconnect?': none 'Does use voice session reconnect?' (3), screen 'Does useVoiceSession reconnect?' (0)
- s9u3 ref 'Handle a refused getUserMedia.': none 'Handle a refused get user media.' (3), screen 'handle or refuse to get user media.' (6)
- s9u4 ref 'onPartialTranscript fires too often.': none 'Unpartial transcript fires too often' (2), screen 'onPartialTranscript fires too often.' (0)
- s10u1 ref 'Restart voice-stt on gpu-server-002.': none 'Restart voice STT on GPU server 002' (5), screen 'restart voice-stt on gpu server 002' (3)
- s10u2 ref 'Leave llm-serve stopped for now.': none 'Leave LLM serve stopped for now.' (2), screen 'Leave llm-serve stopped for now.' (0)
- s10u3 ref 'Is llm-api-proxy up on macbook-2012?': none 'Is LLM Appy proxy up on MacBook 2012?' (5), screen 'is llm-api-proxy up on macbook 2012.' (2)
- s10u4 ref 'Pull the new kokoro-fastapi image.': none 'Pull the new Kokoro Fasta P image' (3), screen 'pull the new kokoro-fastapi image' (0)
