<!-- cspell:disable -->

# VA-P1 pre-registration: detecting the Bulgarian trigger "пансион"

Plan: VA-P1 of
[2026-11-27-Voice-Apps](../../../milestones/2026-11-27-Voice-Apps.milestones.org).
Spec: [Voice-Apps.md](../../../specs/Voice-Apps.md) → Trigger kinds, The Trigger Pipeline.
The operator asked for this bench to start on 2026-11-27 (voice-apps answers to question 2,
"Next", relayed by voice-mgr). **The thresholds below are proposed, not approved:** no measured
run happens before he approves them, which voice-apps question 3 asks for.

## Question

Which detector can spot "пансион" (any inflection), spoken anywhere in a sentence, on an always-on
voice endpoint, with few enough false alarms that the verifier (VA-P2) sees a manageable number of
candidates, and cheaply enough to run on the endpoint?

## Corpus

`fixture.py` (frozen manifest `corpora/va-p1-manifest.json`; WAVs on m4 under
`~/.cache/agent-harbor/voice-poc/voice-apps/va-p1/`). All audio is macOS `say -o`, voice Daria
(stock bg_BG, synthetic), 16 kHz mono PCM16, never played. Rates 160/190/220 wpm.

| Set | Items | Word spoken | Starts the game now | Used for |
| --- | --- | --- | --- | --- |
| P | 40 | yes | yes | spotter recall; verifier positives (VA-P2) |
| I | 16 | yes | no (later, a question, the past, a negation) | spotter recall; verifier negatives |
| W | 20 | yes, as an ordinary noun (a guesthouse) | no | spotter recall; verifier negatives |
| S | 20 | no: sound-alikes (пенсия, пенсионер, пасианс, павилион, …) | no | spotter false accepts |
| U | 885, 49.4 min | no | no | false alarms per hour (normalised by U's measured duration) |

U is a seeded sample (seed 20261127) of Common Voice's CC0 Bulgarian sentences
(`server/data/bg/more-sentences.txt` at commit `0962d724d8b5179ea3067fa9cb2f81b41c49a56f`, its
sha256 in the manifest), with every sentence containing a sound-alike stem removed.

**Noise conditions,** made by the bench, not stored: each P, I, W and S item is also mixed with
"television" babble at SNR 10, 5 and 0 dB. The babble is U sentences concatenated in a seeded
order, never the item's own text. The mixing seed is 20261127.

**Limitation, pre-registered:** one synthetic voice. It is not the operator's voice, a child's, or
a room's acoustics. The result ranks candidates; it does not predict real use. A run with real
voices is a separate step that needs the operator's approval.

## Candidates

From the 2026-11-27 survey (no ready Bulgarian keyword spotter exists: Vosk, Porcupine,
Moonshine and SenseVoice have no Bulgarian, and sherpa-onnx's spotters are English or
Chinese/English):

| # | Candidate | Where it could run | Licence |
| --- | --- | --- | --- |
| C1 | sherpa-onnx KWS `kws-zipformer-zh-en-3M-2025-12-20`, "пансион" spelled in its English phones (`P AH N S IY OW N`, plus up to 3 variants fixed before the run) | the phone, a Pi | Apache-2.0 |
| C2 | VAD (Silero, as the PoC) + sherpa-onnx `nemo-parakeet-tdt-0.6b-v3-int8` (Bulgarian FLEURS WER 12.64) + a text match on the stem `панси` | m1-mini, a recent phone | CC-BY-4.0 (to recheck against NVIDIA's page) |
| C3 | VAD + whisper.cpp `small` (multilingual, `language=bg`) + the same text match | m1-mini | MIT |
| C4 | VAD + voice-stt large-v3 `language=bg` on gpu-server-002 (under the gpu2 lock) + the text match: the **privacy-cost baseline**, since every VAD segment leaves the device | the hub | – |
| C5 | openWakeWord, a custom model trained only on Piper `bg_BG-dimitar` synthetic clips (never Daria, so the test voice is unseen) | the phone, a Pi | Apache-2.0 code; the trained model is ours |

C5 needs a training run and fits fixed phrases only. It is measured only if C1 fails its
thresholds.

## Measures

- **Recall** on P ∪ I ∪ W: a hit within ±1.0 s of the word, counted per item; clean and per SNR.
- **False accepts** on S: any hit, per item.
- **False alarms per hour** on U, by U's total audio duration.
- **Latency:** from the word's end to the hit. The word's end is located by forced alignment of
  the item with voice-stt word timestamps, and the alignment is stored with the results.
- **Cost:** CPU (% of one core) and resident memory while streaming U in real time, on m4 (a
  stand-in for m1-mini; nothing runs on m1-mini) and, for C1 and C5, on the fleet's `rpi2`.
  The host's load is recorded and not gated.

Medians are reported with p10 and p90, and rates with 95 % Wilson intervals. Every figure is
recomputed by `check_p1_results.py` from the stored per-item results.

## Proposed thresholds (for the operator's approval)

A candidate is **viable for an endpoint** when all of these hold:

| Measure | Threshold |
| --- | --- |
| recall, clean | ≥ 0.90 |
| recall at SNR 5 dB | ≥ 0.80 |
| false accepts on S | ≤ 2 of 20 |
| false alarms on U | ≤ 2 per hour (the verifier removes the rest) |
| latency p90 | ≤ 1.5 s |
| CPU on its target device | ≤ 25 % of one core |

C4 is a baseline and is not judged viable or not. Its figures set the bar for what an on-device
detector loses against sending every segment to the hub.

## What is not done

No microphone is opened, nothing is played, and no device in the home is touched. m1-mini runs
nothing. The gpu2 lock is held for C4's calls only.
