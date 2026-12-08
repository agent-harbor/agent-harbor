# MiniCPM-o TTS decode integration study: results

<!-- cspell:ignore prereg cudagraph minicpm integ fittin -->

Pre-registration: `PoC/voice-mode/talker/integ/prereg.json` at commit `ab3d3ffbadf` (sha256 `3065812d8b944971`). Run 2026-11-27T14:45:22Z to 2026-11-27T14:51:46Z, client m4, talker host gpu-server-002, GPU 0 (RTX 3090, 25 298 141 184 bytes by cudaMemGetInfo).

Verdict: **fail** (automated bars; the listening check: pending: the operator's blind listening check (listening.py)).

| group | criterion | value | limit | holds |
| --- | --- | --- | --- | --- |
| perceptual | cer_graph_minus_eager | 0.0016 | 0.0300 | yes |
| perceptual | garbled_graph_minus_eager | 0 | 1 | yes |
| memory | install_extra_bytes | 127926272 | 150000000 | yes |
| memory | context_4000_answered | 2 of 3 | 3 | no |
| speed | graph_completed | 40 of 40 | 40 | yes |
| speed | rtf_median_graph_minus_eager | 0.2216 | 0.0000 | yes |
| speed | rtf_p10_graph_minus_eager | 0.2122 | 0.0000 | yes |
| speed | stalls_graph_minus_eager | -41 | 0 | yes |
| speed | first_audio_median_graph_minus_eager | 0.1400 | 0.0500 | no |
| ab_bar (reported) | graph_rtf_p10 | 1.1824 | 1.0000 | yes |
| ab_bar (reported) | graph_stalls | 15 | 0 | no |

The CPU-weight A/B's bar on the graph arm (p10 rtf and stalls): does not hold.

Graph arm load1 median 32.6 (registered at least 30 for a loaded pass).

## The arms

| | eager (the talker's loop) | graph (variant 2) |
| --- | --- | --- |
| rtf median (p10, p90) | 1.79 (p10 0.97, p90 3.34) | 2.01 (p10 1.18, p90 4.81) |
| client rtf | 1.79 (p10 0.97, p90 3.35) | 2.02 (p10 1.18, p90 5.00) |
| first audio, talker log, s | 1.14 (p10 0.77, p90 2.04) | 1.27 (p10 0.81, p90 2.07) |
| first delta, client, s | 1.15 (p10 0.79, p90 2.05) | 1.30 (p10 0.82, p90 2.09) |
| reply audio, s | 2.33 (p10 1.33, p90 6.70) | 2.45 (p10 1.26, p90 6.28) |
| tts ms per audio token | 18.7 (p10 13.2, p90 30.1) | 3.5 (p10 2.9, p90 4.2) |
| reply CER | 0.000 (p10 0.000, p90 0.000) | 0.000 (p10 0.000, p90 0.000) |
| load1 | 29.5 (p10 27.9, p90 34.5) | 32.6 (p10 28.7, p90 47.4) |
| replies completed | 40 | 40 |
| stalls | 56 | 15 |
| corpus CER | 0.0061 | 0.0077 |
| garbled replies | 0 | 0 |
| graph steps | 0 | 3022 |
| eager steps | 0 | 0 |
| overflows | 0 | 0 |

## Graph against eager (graph - eager, 95 % bootstrap CI)

- median rtf: 0.2216 [-0.4598, 0.8184]
- p10 rtf: 0.2122 [-0.1031, 0.4381]
- corpus CER (prompts resampled): 0.0016 [-0.0064, 0.0073]
- prompts whose replies had one text in both arms: 10 of 10

## Memory

- install, after empty_cache before and after: allocated 76807168 bytes, reserved 127926272 bytes; max_cache_len 1024
- graph self-check: {'first_warmup_s': 9.499, 'graph_steps': 102, 'graph_launches': 102, 'graph_launches_per_step': 1.0, 'ok': True}
- context 4000 tokens: 2 of 3 answered, 1 out of memory, KV tokens [4825, 4825, 4825]
- context 6000 tokens: 3 of 3 answered, 0 out of memory, KV tokens [6908, 6908, 6908]

### The memory stage (reported, not judged)

- warm-up peak allocated: first 24891090944, second 24200191488 bytes (cuDNN benchmark: True)
- the first warm-up's peak, 587846291 bytes over its start; largest blocks live at it: 843055104 at token2wav.py:193 stream, minicpm.py:575 wrapped; 609353728 at conv.py:366 _conv_forward, conv.py:371 forward; 16465920 at token2wav.py:201 stream, minicpm.py:575 wrapped
- after_warmups: allocated 21923878912, reserved 21946695680, segments 392
- spike_order: allocated 22175537152, reserved 22636658688, segments 396
- study_order: allocated 22175537152, reserved 22240296960, segments 406
- final: allocated 22000587776, reserved 22062039040, segments 402

## Replies

| block | arm | prompt | first audio s | rtf | stalls | CER | text |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | eager | 0 | 1.03 | 1.54 | 0 | 0.000 | I'm doing well, thank you! How about you |
| 1 | eager | 1 | 0.92 | 3.13 | 0 | 0.000 | Sure, let me check. |
| 1 | eager | 2 | 0.75 | 2.41 | 0 | 0.000 | Sure, let me check. |
| 1 | eager | 3 | 0.89 | 2.21 | 0 | 0.000 | Hello team! How's it going? |
| 1 | eager | 4 | 1.07 | 2.08 | 0 | 0.000 | How about Whiskers? It's cute and fittin |
| 1 | eager | 5 | 2.02 | 1.51 | 2 | 0.000 | You're welcome! Have a great day. |
| 1 | eager | 6 | 0.93 | 1.01 | 2 | 0.000 | To undo your last git commit, you can us |
| 1 | eager | 7 | 2.35 | 0.98 | 2 | 0.000 | Sure, taking a short break can help you  |
| 1 | eager | 8 | 0.78 | 2.60 | 0 | 0.000 | Sure, let me check. |
| 1 | eager | 9 | 1.40 | 1.17 | 4 | 0.000 | Sofia is in the Eastern European Time zo |
| 2 | graph | 0 | 1.80 | 1.23 | 1 | 0.000 | I'm doing well, thank you! How about you |
| 2 | graph | 1 | 1.71 | 1.96 | 0 | 0.000 | Sure, let me check. |
| 2 | graph | 2 | 1.17 | 1.51 | 1 | 0.000 | Sure, let me check. |
| 2 | graph | 3 | 2.41 | 1.51 | 0 | 0.000 | Hello team! How's it going? |
| 2 | graph | 4 | 2.19 | 1.17 | 1 | 0.000 | How about Whiskers? It's cute and fittin |
| 2 | graph | 5 | 1.71 | 2.52 | 0 | 0.000 | You're welcome! Have a great day. |
| 2 | graph | 6 | 1.88 | 1.07 | 3 | 0.000 | To undo your last git commit, you can us |
| 2 | graph | 7 | 1.32 | 1.18 | 1 | 0.000 | Sure, taking a short break can help you  |
| 2 | graph | 8 | 1.49 | 1.59 | 1 | 0.000 | Sure, let me check. |
| 2 | graph | 9 | 2.06 | 1.41 | 0 | 0.000 | Sofia is in the Eastern European Time zo |
| 3 | graph | 0 | 1.23 | 2.10 | 0 | 0.000 | I'm doing well, thank you! How about you |
| 3 | graph | 1 | 1.11 | 4.74 | 0 | 0.000 | Sure, let me check. |
| 3 | graph | 2 | 1.11 | 4.04 | 0 | 0.000 | Sure, let me check. |
| 3 | graph | 3 | 0.75 | 3.26 | 0 | 0.000 | Hello team! How's it going? |
| 3 | graph | 4 | 1.04 | 1.36 | 0 | 0.000 | How about Whiskers? It's cute and fittin |
| 3 | graph | 5 | 2.66 | 1.28 | 0 | 0.000 | You're welcome! Have a great day. |
| 3 | graph | 6 | 2.88 | 1.45 | 1 | 0.053 | To undo your last git commit, you can us |
| 3 | graph | 7 | 1.55 | 1.98 | 0 | 0.000 | Sure, taking a short break can help you  |
| 3 | graph | 8 | 0.69 | 6.94 | 0 | 0.000 | Sure, let me check. |
| 3 | graph | 9 | 0.79 | 2.35 | 0 | 0.000 | Sofia is in the Eastern European Time zo |
| 4 | eager | 0 | 0.85 | 2.02 | 0 | 0.000 | I'm doing well, thank you! How about you |
| 4 | eager | 1 | 0.71 | 3.46 | 0 | 0.000 | Sure, let me check. |
| 4 | eager | 2 | 0.70 | 3.60 | 0 | 0.000 | Sure, let me check. |
| 4 | eager | 3 | 0.75 | 3.33 | 0 | 0.000 | Hello team! How's it going? |
| 4 | eager | 4 | 1.17 | 2.21 | 0 | 0.000 | How about Whiskers? It's cute and fittin |
| 4 | eager | 5 | 0.77 | 2.92 | 0 | 0.000 | You're welcome! Have a great day. |
| 4 | eager | 6 | 0.93 | 1.79 | 0 | 0.009 | To undo your last git commit, you can us |
| 4 | eager | 7 | 2.27 | 0.84 | 6 | 0.000 | Sure, taking a short break can help you  |
| 4 | eager | 8 | 1.77 | 1.55 | 0 | 0.000 | Sure, let me check. |
| 4 | eager | 9 | 2.20 | 1.37 | 0 | 0.000 | Sofia is in the Eastern European Time zo |
| 5 | eager | 0 | 1.63 | 1.50 | 1 | 0.000 | I'm doing well, thank you! How about you |
| 5 | eager | 1 | 1.07 | 4.14 | 0 | 0.000 | Sure, let me check. |
| 5 | eager | 2 | 1.32 | 2.29 | 0 | 0.176 | Sure, let me check. |
| 5 | eager | 3 | 1.10 | 1.79 | 0 | 0.000 | Hello team! How's it going? |
| 5 | eager | 4 | 1.34 | 1.41 | 0 | 0.000 | How about Whiskers? It's cute and fittin |
| 5 | eager | 5 | 2.51 | 1.35 | 2 | 0.000 | You're welcome! Have a great day. |
| 5 | eager | 6 | 1.97 | 0.51 | 16 | 0.062 | To undo your last git commit, you can us |
| 5 | eager | 7 | 1.76 | 0.82 | 10 | 0.000 | Sure, taking a short break can help you  |
| 5 | eager | 8 | 1.42 | 3.25 | 0 | 0.000 | Sure, let me check. |
| 5 | eager | 9 | 1.66 | 1.13 | 3 | 0.000 | Sofia is in the Eastern European Time zo |
| 6 | graph | 0 | 1.25 | 2.37 | 0 | 0.000 | I'm doing well, thank you! How about you |
| 6 | graph | 1 | 0.86 | 1.97 | 0 | 0.000 | Sure, let me check. |
| 6 | graph | 2 | 1.01 | 2.81 | 0 | 0.000 | Sure, let me check. |
| 6 | graph | 3 | 1.26 | 3.36 | 0 | 0.000 | Hello team! How's it going? |
| 6 | graph | 4 | 1.77 | 1.62 | 0 | 0.000 | How about Whiskers? It's cute and fittin |
| 6 | graph | 5 | 1.66 | 2.04 | 0 | 0.000 | You're welcome! Have a great day. |
| 6 | graph | 6 | 1.85 | 1.06 | 2 | 0.062 | To undo your last git commit, you can us |
| 6 | graph | 7 | 1.26 | 1.24 | 1 | 0.000 | Sure, taking a short break can help you  |
| 6 | graph | 8 | 1.41 | 5.73 | 0 | 0.000 | Sure, let me check. |
| 6 | graph | 9 | 0.92 | 2.77 | 0 | 0.000 | Sofia is in the Eastern European Time zo |
| 7 | graph | 0 | 1.05 | 2.38 | 0 | 0.000 | I'm doing well, thank you! How about you |
| 7 | graph | 1 | 0.81 | 7.44 | 0 | 0.000 | Sure, let me check. |
| 7 | graph | 2 | 0.67 | 4.45 | 0 | 0.000 | Sure, let me check. |
| 7 | graph | 3 | 1.18 | 2.12 | 0 | 0.000 | Hello team! How's it going? |
| 7 | graph | 4 | 1.24 | 1.50 | 0 | 0.000 | How about Whiskers? It's cute and fittin |
| 7 | graph | 5 | 1.47 | 3.05 | 0 | 0.000 | You're welcome! Have a great day. |
| 7 | graph | 6 | 1.29 | 0.89 | 2 | 0.009 | To undo your last git commit, you can us |
| 7 | graph | 7 | 1.75 | 1.22 | 1 | 0.000 | Sure, taking a short break can help you  |
| 7 | graph | 8 | 1.07 | 5.42 | 0 | 0.000 | Sure, let me check. |
| 7 | graph | 9 | 1.36 | 2.68 | 0 | 0.000 | Sofia is in the Eastern European Time zo |
| 8 | eager | 0 | 1.06 | 1.74 | 0 | 0.000 | I'm doing well, thank you! How about you |
| 8 | eager | 1 | 0.94 | 2.72 | 0 | 0.000 | Sure, let me check. |
| 8 | eager | 2 | 1.12 | 4.43 | 0 | 0.000 | Sure, let me check. |
| 8 | eager | 3 | 1.05 | 1.94 | 0 | 0.000 | Hello team! How's it going? |
| 8 | eager | 4 | 1.14 | 1.55 | 0 | 0.000 | How about Whiskers? It's cute and fittin |
| 8 | eager | 5 | 1.25 | 2.08 | 0 | 0.000 | You're welcome! Have a great day. |
| 8 | eager | 6 | 1.13 | 1.11 | 2 | 0.000 | To undo your last git commit, you can us |
| 8 | eager | 7 | 1.40 | 0.83 | 6 | 0.000 | Sure, taking a short break can help you  |
| 8 | eager | 8 | 1.42 | 2.64 | 0 | 0.000 | Sure, let me check. |
| 8 | eager | 9 | 1.48 | 1.28 | 0 | 0.000 | Sofia is in the Eastern European Time zo |

<!-- end of the generated part: check_integ_results.py compares everything above -->
