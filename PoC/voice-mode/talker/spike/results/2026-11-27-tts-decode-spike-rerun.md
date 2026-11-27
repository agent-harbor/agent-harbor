# MiniCPM-o speech-decoder (TTS) serving spike: results

<!-- cspell:ignore minicpm prereg cudagraph -->

Pre-registration: `PoC/voice-mode/talker/spike/prereg.json` at commit `86c6d15f6cc` (sha256 `90f41015339b3333`). Host: gpu-server-002; started 2026-11-27T07:14:11+0000, finished 2026-11-27T07:41:27+0000.

Verdict: invalid

The p90 is judged on loaded replies.

| criterion            | value     | limit     | holds |
| -------------------- | --------- | --------- | ----- |
| median_step_ms       | 2.8683    | 3.0       | yes   |
| p90_step_ms          | 4.9831    | 5.0       | yes   |
| greedy_equal_prompts | 2         | 20        | no    |
| extra_peak_bytes     | 845152256 | 500000000 | no    |
| warm_compile_s       | 10.763    | 120.0     | yes   |

Fallback: variant 1 median 23.25 ms per step (limit 6.0): not reached.

Validity problems:

- run v0: minicpm_py_sha256 da129b44f8a7 is not the pre-registered f959b4a9962c
- run v1_cold: minicpm_py_sha256 da129b44f8a7 is not the pre-registered f959b4a9962c
- run v2_cold: minicpm_py_sha256 da129b44f8a7 is not the pre-registered f959b4a9962c
- run v1_warm: minicpm_py_sha256 da129b44f8a7 is not the pre-registered f959b4a9962c
- run v2_warm: minicpm_py_sha256 da129b44f8a7 is not the pre-registered f959b4a9962c

| run     | median ms | p10   | p90   | decode median | prefill median | ms/token | tokens | loaded replies | load1 median | kernels/step | launches/step | graphs/step | peak alloc GB | peak reserved GB | warm-up s |
| ------- | --------- | ----- | ----- | ------------- | -------------- | -------- | ------ | -------------- | ------------ | ------------ | ------------- | ----------- | ------------- | ---------------- | --------- |
| v0      | 46.97     | 24.38 | 64.38 | 46.87         | 50.68          | 49.27    | 1640   | 20             | 87.96        | 977.94       | 977.94        | 0.0         | 21.95         | 21.99            | 2.31      |
| v1_cold | 17.83     | 11.75 | 43.50 | 17.83         | 18.13          | 24.78    | 1620   | 20             | 117.16       | 358.94       | 358.94        | 0.0         | 21.96         | 22.01            | 397.77    |
| v2_cold | 2.88      | 2.73  | 3.51  | 2.88          | 25.50          | 3.62     | 1581   | 20             | 138.80       | 363.19       | 2.19          | 1.0         | 22.21         | 22.85            | 74.09     |
| v1_warm | 23.25     | 12.02 | 37.81 | 23.27         | 22.04          | 27.02    | 1620   | 20             | 101.05       | 358.94       | 358.94        | 0.0         | 21.95         | 22.00            | 69.64     |
| v2_warm | 2.87      | 2.77  | 4.98  | 2.87          | 57.61          | 4.77     | 1581   | 20             | 100.36       | 363.19       | 2.19          | 1.0         | 22.20         | 22.83            | 10.76     |

Greedy tokens equal to variant 0: {'1': 1, '2': 2}; variant 0 equal to the remote loop: 20. Extra peak memory of variant 2: 0.85 GB.
