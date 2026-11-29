<!-- cspell:disable -->

# Bulgarian voice test (2026-11-26-bulgarian)

Pre-registration commit `20306c2cbcb`; corpus sha256 `591ed0e483f44da0e90cac5fa2d70e05a25942c00614cb9707c408a11fcfd232`; macOS 26.5.1 (25F80). 95 % percentile bootstrap intervals over utterances (10000 draws). No pass/fail threshold was set.

**Best condition:** `large-v3|bg|ids+bg`: CER 0.075 on the 70 Bulgarian sentences, identifier recall 0.265 on B-mix. Rule: the lowest pooled CER over the 70 Bulgarian sentences (B-mono + B-mix); a tie goes to the higher B-mix identifier recall, then to the earlier condition in bench.CONDITIONS (turbo first).

## STT conditions

| condition                | CER B-mono          | CER B-mix           | WER B-mono          | WER B-mix           | id recall           | ids in Cyrillic     | E-ctl WER (Daria)   | E-ctl WER (Samantha) | p50 / p95 s     | errors |
| ------------------------ | ------------------- | ------------------- | ------------------- | ------------------- | ------------------- | ------------------- | ------------------- | -------------------- | --------------- | ------ |
| `turbo\|bg\|none`        | 0.005 (0.001–0.010) | 0.309 (0.247–0.375) | 0.020 (0.005–0.040) | 0.528 (0.443–0.615) | 0.020 (0.000–0.062) | 0.449 (0.294–0.609) | 0.899 (0.742–1.027) | 0.580 (0.290–0.844)  | 0.3449 / 0.6734 | 0      |
| `turbo\|bg\|ids`         | 0.006 (0.001–0.014) | 0.282 (0.114–0.590) | 0.020 (0.005–0.039) | 0.366 (0.281–0.458) | 0.388 (0.245–0.529) | 0.184 (0.083–0.298) | 0.493 (0.309–0.683) | 0.072 (0.000–0.167)  | 0.3469 / 0.6766 | 0      |
| `turbo\|bg\|ids+bg`      | 0.002 (0.000–0.006) | 0.162 (0.113–0.219) | 0.010 (0.000–0.025) | 0.363 (0.281–0.452) | 0.347 (0.208–0.490) | 0.245 (0.122–0.383) | 0.913 (0.672–1.149) | 0.435 (0.151–0.735)  | 0.3435 / 0.6404 | 0      |
| `turbo\|auto\|none`      | 0.005 (0.001–0.010) | 0.309 (0.247–0.373) | 0.020 (0.005–0.040) | 0.528 (0.443–0.616) | 0.020 (0.000–0.062) | 0.449 (0.294–0.609) | 0.768 (0.591–0.944) | 0.174 (0.056–0.319)  | 0.4391 / 0.7031 | 0      |
| `turbo\|auto\|ids`       | 0.006 (0.001–0.014) | 0.282 (0.114–0.590) | 0.020 (0.005–0.039) | 0.366 (0.281–0.458) | 0.388 (0.245–0.529) | 0.184 (0.083–0.298) | 0.507 (0.370–0.667) | 0.072 (0.000–0.200)  | 0.4465 / 0.7156 | 0      |
| `turbo\|auto\|ids+bg`    | 0.002 (0.000–0.006) | 0.161 (0.113–0.216) | 0.010 (0.000–0.025) | 0.359 (0.280–0.446) | 0.347 (0.208–0.490) | 0.245 (0.122–0.383) | 0.623 (0.456–0.800) | 0.072 (0.000–0.167)  | 0.4469 / 0.7304 | 0      |
| `large-v3\|bg\|none`     | 0.005 (0.001–0.010) | 0.320 (0.249–0.395) | 0.030 (0.005–0.061) | 0.560 (0.479–0.643) | 0.000 (0.000–0.000) | 0.510 (0.353–0.660) | 1.116 (0.847–1.547) | 0.986 (0.774–1.156)  | 0.5222 / 0.9729 | 0      |
| `large-v3\|bg\|ids`      | 0.006 (0.001–0.012) | 0.155 (0.099–0.219) | 0.025 (0.005–0.052) | 0.317 (0.244–0.389) | 0.286 (0.167–0.407) | 0.265 (0.143–0.400) | 0.696 (0.379–1.227) | 0.130 (0.000–0.312)  | 0.4832 / 0.8349 | 0      |
| `large-v3\|bg\|ids+bg`   | 0.006 (0.002–0.013) | 0.128 (0.081–0.182) | 0.030 (0.005–0.058) | 0.299 (0.220–0.386) | 0.265 (0.146–0.388) | 0.327 (0.191–0.469) | 0.783 (0.456–1.308) | 0.130 (0.000–0.312)  | 0.503 / 0.8958  | 0      |
| `large-v3\|auto\|none`   | 0.005 (0.001–0.010) | 0.317 (0.245–0.392) | 0.030 (0.005–0.061) | 0.574 (0.485–0.665) | 0.000 (0.000–0.000) | 0.429 (0.275–0.580) | 0.971 (0.697–1.312) | 0.174 (0.076–0.274)  | 0.6157 / 1.0341 | 0      |
| `large-v3\|auto\|ids`    | 0.006 (0.001–0.012) | 0.206 (0.141–0.278) | 0.025 (0.005–0.052) | 0.391 (0.304–0.479) | 0.286 (0.163–0.412) | 0.265 (0.152–0.391) | 0.493 (0.362–0.645) | 0.043 (0.000–0.139)  | 0.625 / 1.0421  | 0      |
| `large-v3\|auto\|ids+bg` | 0.006 (0.002–0.013) | 0.202 (0.132–0.280) | 0.030 (0.005–0.058) | 0.408 (0.302–0.523) | 0.245 (0.128–0.365) | 0.327 (0.192–0.471) | 0.797 (0.422–1.355) | 0.043 (0.000–0.139)  | 0.6255 / 1.0223 | 0      |

Auto-detect language flips (Bulgarian items not detected as `bg`; English items not `en`):

- `turbo|auto|none`: 2 of 70 Bulgarian; 6 of 20 English
- `turbo|auto|ids`: 2 of 70 Bulgarian; 6 of 20 English
- `turbo|auto|ids+bg`: 2 of 70 Bulgarian; 6 of 20 English
- `large-v3|auto|none`: 10 of 70 Bulgarian; 4 of 20 English
- `large-v3|auto|ids`: 10 of 70 Bulgarian; 4 of 20 English
- `large-v3|auto|ids+bg`: 10 of 70 Bulgarian; 4 of 20 English

## Factor contrasts (a − b, paired)

| contrast                                                     | Δ CER (70 bg)          | Δ id recall (B-mix)    |
| ------------------------------------------------------------ | ---------------------- | ---------------------- |
| model: large-v3\|bg\|none − turbo\|bg\|none                  | 0.006 (-0.019–0.034)   | -0.020 (-0.062–0.000)  |
| model: large-v3\|bg\|ids − turbo\|bg\|ids                    | -0.073 (-0.235–0.022)  | -0.102 (-0.192–-0.021) |
| model: large-v3\|bg\|ids+bg − turbo\|bg\|ids+bg              | -0.018 (-0.047–0.009)  | -0.082 (-0.176–0.000)  |
| model: large-v3\|auto\|none − turbo\|auto\|none              | 0.005 (-0.019–0.029)   | -0.020 (-0.062–0.000)  |
| model: large-v3\|auto\|ids − turbo\|auto\|ids                | -0.043 (-0.223–0.063)  | -0.102 (-0.189–-0.022) |
| model: large-v3\|auto\|ids+bg − turbo\|auto\|ids+bg          | 0.025 (-0.012–0.068)   | -0.102 (-0.200–0.000)  |
| language: turbo\|auto\|none − turbo\|bg\|none                | -0.000 (-0.002–0.001)  | 0.000 (0.000–0.000)    |
| language: turbo\|auto\|ids − turbo\|bg\|ids                  | 0.000 (0.000–0.000)    | 0.000 (0.000–0.000)    |
| language: turbo\|auto\|ids+bg − turbo\|bg\|ids+bg            | -0.001 (-0.002–0.000)  | 0.000 (0.000–0.000)    |
| language: large-v3\|auto\|none − large-v3\|bg\|none          | -0.002 (-0.010–0.006)  | 0.000 (0.000–0.000)    |
| language: large-v3\|auto\|ids − large-v3\|bg\|ids            | 0.029 (-0.001–0.064)   | 0.000 (-0.058–0.061)   |
| language: large-v3\|auto\|ids+bg − large-v3\|bg\|ids+bg      | 0.043 (0.010–0.084)    | -0.020 (-0.067–0.000)  |
| prompt ids: turbo\|bg\|ids − turbo\|bg\|none                 | -0.015 (-0.109–0.148)  | 0.367 (0.234–0.500)    |
| prompt ids: turbo\|auto\|ids − turbo\|auto\|none             | -0.015 (-0.110–0.150)  | 0.367 (0.234–0.500)    |
| prompt ids: large-v3\|bg\|ids − large-v3\|bg\|none           | -0.094 (-0.140–-0.049) | 0.286 (0.167–0.407)    |
| prompt ids: large-v3\|auto\|ids − large-v3\|auto\|none       | -0.063 (-0.106–-0.019) | 0.286 (0.163–0.412)    |
| prompt ids+bg: turbo\|bg\|ids+bg − turbo\|bg\|none           | -0.085 (-0.119–-0.054) | 0.327 (0.196–0.460)    |
| prompt ids+bg: turbo\|auto\|ids+bg − turbo\|auto\|none       | -0.085 (-0.119–-0.054) | 0.327 (0.196–0.460)    |
| prompt ids+bg: large-v3\|bg\|ids+bg − large-v3\|bg\|none     | -0.109 (-0.151–-0.069) | 0.265 (0.146–0.388)    |
| prompt ids+bg: large-v3\|auto\|ids+bg − large-v3\|auto\|none | -0.065 (-0.107–-0.022) | 0.245 (0.128–0.365)    |
| hint: turbo\|bg\|ids+bg − turbo\|bg\|ids                     | -0.070 (-0.219–0.008)  | -0.041 (-0.106–0.000)  |
| hint: turbo\|auto\|ids+bg − turbo\|auto\|ids                 | -0.071 (-0.221–0.008)  | -0.041 (-0.106–0.000)  |
| hint: large-v3\|bg\|ids+bg − large-v3\|bg\|ids               | -0.015 (-0.046–0.013)  | -0.020 (-0.062–0.000)  |
| hint: large-v3\|auto\|ids+bg − large-v3\|auto\|ids           | -0.002 (-0.033–0.030)  | -0.041 (-0.106–0.000)  |

## TTS on m4's CPU

| voice                         | licence                                                                                                                                                                                                                          | commercial                                                                                 | download | RTF p10 / p50 / p90      | m4 load (median) | round-trip CER B-mono | CER B-mix (written) | id recall (written) | id recall (spoken form) |
| ----------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ | -------- | ------------------------ | ---------------- | --------------------- | ------------------- | ------------------- | ----------------------- |
| Piper bg_BG-dimitar (medium)  | voice: dataset CC0 (MODEL_CARD: OHF-Voice/voice-datasets); fine-tuned from the rdh base voice (CC0); the piper-voices repository is MIT; engine: piper-tts 1.8.0, GPL-3.0-or-later (PyPI), with espeak-ng (GPL-3.0) for phonemes | yes for the voice; the engine is GPL-3.0, so a product links it only as a separate process | 60 MiB   | 0.0237 / 0.0255 / 0.0278 | 35.51            | 0.007 (0.001–0.017)   | 0.327 (0.252–0.404) | 0.225 (0.109–0.346) | 0.143 (0.042–0.261)     |
| BgTTS-38M-V2                  | model: Apache-2.0 (model card; self-reported, community upload; the card's author is beleata74, whose repo beleata74/BgTTS-38M-V2 is an older revision); codec: MIT                                                              | yes by the stated licences; the training data is not documented on the card                | 1005 MiB | 0.1069 / 0.1294 / 0.1597 | 32.89            | 0.024 (0.008–0.044)   | 0.227 (0.171–0.288) | 0.225 (0.120–0.341) | 0.225 (0.115–0.349)     |
| MMS-TTS bul (comparison only) | model: CC-BY-NC-4.0; engine: transformers 4.57.3 (Apache-2.0)                                                                                                                                                                    | no (non-commercial licence): comparison only, never a product option                       | 139 MiB  | 0.1252 / 0.1651 / 0.3704 | 54.39            | 0.046 (0.024–0.073)   | 0.553 (0.498–0.610) | 0.000 (0.000–0.000) | 0.000 (0.000–0.000)     |
| Daria (macOS say), baseline   | macOS system voice                                                                                                                                                                                                               | –                                                                                          | –        | 0.1494 / 0.2127 / 0.3054 | 42.12            | 0.006 (0.002–0.013)   | 0.161 (0.105–0.225) | 0.327 (0.196–0.458) | 0.265 (0.146–0.388)     |

## Notes (written after the run)

- **Run**: m4 → gpu-server-002 voice-stt, 2026-11-26 18:36-18:52 EET, under the gpu2 lock (owner `bg`). 1,080
  STT and 440 round-trip requests, 0 errors. m4 1-minute load 9.9-30.4 over the STT run; gpu-server-002
  1-minute load 18.2-48.8, GPU 1 utilisation 0-97 % at the probes. `check_bulgarian_results.py` exit 0.
- **Bulgarian alone is solved**: B-mono CER 0.002-0.006 under every condition.
- **Mixed speech is not**: the best identifier recall is 0.388 (turbo, identifier prompt), and 18-51 % of
  identifiers come back in Cyrillic. The identifier prompt is the one factor that clearly helps (recall
  +0.27 to +0.37); the Bulgarian hint lowers CER for turbo but not recall; `language=bg` against auto
  changes almost nothing for turbo, and large-v3's auto-detect flips 10 of 70 Bulgarian utterances.
- **turbo|bg|ids and turbo|auto|ids**: one transcript of mx08 is a repetition loop ("ррр…", 224 character
  edits), which is why their B-mix CER interval is so wide (0.114-0.590). It is scored as returned.
- **Round trip** (through `large-v3|bg|ids+bg`): on Bulgarian-only text Piper (CER 0.007) is as
  intelligible as Daria (0.006); BgTTS 0.024; MMS-TTS 0.046. On mixed text as written, BgTTS has the
  lowest CER of the candidates (0.227), Piper 0.327, MMS-TTS 0.553 (it drops every Latin letter: recall 0).
- **Daria is synthetic** and reads Latin with Bulgarian letter rules, so the B-mix figures are for that
  accent, not for a developer's voice. The stress check (`../stress/rating-sheet.md`) still needs a
  native speaker.
- No threshold was set: whether this is good enough for a Bulgarian cascade is the operator's call.
