# Bulgarian real-voice STT comparison: results

<!-- cspell:disable -->

Pre-registration `PoC/voice-mode/bulgarian/realvoice/prereg.json` at `2e26f73c0d4` (sha256 `43559a7bb607e926`); run 2026-11-28T01:32:53Z to 2026-11-28T01:37:10Z.

**Outcome:** replace the baseline with large-v3\|glossary.

| condition               | term recall (95 % CI)  | glossary | other | in Cyrillic | CER bg | CER mix | p50 s  | p95 s  | runaway | Δ recall vs baseline (95 % CI) | passes |
| ----------------------- | ---------------------- | -------- | ----- | ----------- | ------ | ------- | ------ | ------ | ------- | ------------------------------ | ------ |
| turbo\|none             | 0.286 (0.1569, 0.42)   | 0.278    | 0.308 | 27          | 0.096  | 0.370   | 0.4893 | 0.6291 | 0       | -0.020 (-0.146, +0.100)        | no     |
| turbo\|hint             | 0.245 (0.125, 0.3654)  | 0.250    | 0.231 | 31          | 0.104  | 0.395   | 0.4731 | 0.5804 | 0       | -0.061 (-0.184, +0.058)        | no     |
| turbo\|glossary         | 0.490 (0.3469, 0.625)  | 0.528    | 0.385 | 15          | 0.085  | 0.283   | 0.4635 | 0.7528 | 0       | +0.184 (+0.044, +0.308)        | yes    |
| large-v3\|none          | 0.286 (0.1778, 0.4)    | 0.250    | 0.385 | 30          | 0.070  | 0.365   | 0.7312 | 1.0471 | 0       | -0.020 (-0.065, +0.000)        | no     |
| large-v3\|hint          | 0.306 (0.2, 0.4182)    | 0.278    | 0.385 | 27          | 0.070  | 0.352   | 0.6976 | 0.9589 | 0       | baseline                       | —      |
| large-v3\|glossary      | 0.490 (0.3273, 0.6596) | 0.556    | 0.308 | 19          | 0.070  | 0.277   | 0.7727 | 1.0414 | 0       | +0.184 (+0.061, +0.314)        | yes    |
| buzzasr\|none           | 0.122 (0.0408, 0.2157) | 0.139    | 0.077 | 34          | 0.044  | 0.388   | 0.7369 | 1.0395 | 0       | -0.184 (-0.298, -0.082)        | no     |
| buzzasr\|hint           | 0.163 (0.0784, 0.2553) | 0.167    | 0.154 | 31          | 0.048  | 0.367   | 0.7408 | 1.0759 | 0       | -0.143 (-0.256, -0.044)        | no     |
| buzzasr\|glossary       | 0.286 (0.1628, 0.4167) | 0.278    | 0.308 | 24          | 0.067  | 0.323   | 0.7493 | 1.0953 | 0       | -0.020 (-0.160, +0.104)        | no     |
| sam8000-turbo\|none     | 0.204 (0.087, 0.3333)  | 0.250    | 0.077 | 32          | 0.067  | 0.355   | 0.5282 | 0.6684 | 0       | -0.102 (-0.208, +0.000)        | no     |
| sam8000-turbo\|hint     | 0.163 (0.0588, 0.2889) | 0.194    | 0.077 | 35          | 0.052  | 0.382   | 0.5667 | 0.7809 | 0       | -0.143 (-0.255, -0.039)        | no     |
| sam8000-turbo\|glossary | 0.245 (0.1304, 0.3725) | 0.278    | 0.154 | 28          | 0.063  | 0.342   | 0.5192 | 0.6837 | 0       | -0.061 (-0.170, +0.041)        | no     |

Failed bars per condition:

- `turbo|none`: term_recall_gain, cer_bg
- `turbo|hint`: term_recall_gain, cer_bg, cer_mix
- `turbo|glossary`: none
- `large-v3|none`: term_recall_gain
- `large-v3|glossary`: none
- `buzzasr|none`: term_recall_gain, cer_mix
- `buzzasr|hint`: term_recall_gain
- `buzzasr|glossary`: term_recall_gain
- `sam8000-turbo|none`: term_recall_gain
- `sam8000-turbo|hint`: term_recall_gain, cer_mix
- `sam8000-turbo|glossary`: term_recall_gain
