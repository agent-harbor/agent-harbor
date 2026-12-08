# Bulgarian STT prompt from the brief's own terms: results

<!-- cspell:disable -->

Pre-registration `PoC/voice-mode/bulgarian/realvoice/prereg-brief-terms.json` at `0e22a1fd0aa` (sha256 `150dd4658aafdaaf`); run 2026-11-28T03:18:47Z to 2026-11-28T03:20:23Z.

**Outcome:** replace the glossary prompt with BG.

| condition | term recall (95 % CI)  | glossary | other | in Cyrillic | CER bg | CER mix | p50 s  | p95 s  | runaway |
| --------- | ---------------------- | -------- | ----- | ----------- | ------ | ------- | ------ | ------ | ------- |
| G         | 0.490 (0.3273, 0.6596) | 0.556    | 0.308 | 19          | 0.070  | 0.277   | 0.6391 | 0.7804 | 0       |
| B-on      | 0.694 (0.5636, 0.8261) | 0.694    | 0.692 | 10          | 0.070  | 0.206   | 0.6105 | 0.756  | 0       |
| B-off     | 0.306 (0.1875, 0.4375) | 0.278    | 0.385 | 23          | 0.070  | 0.337   | 0.6057 | 0.7898 | 0       |
| BG-on     | 0.735 (0.617, 0.8478)  | 0.722    | 0.769 | 7           | 0.070  | 0.188   | 0.6241 | 0.7494 | 0       |
| BG-off    | 0.469 (0.3137, 0.6304) | 0.528    | 0.308 | 19          | 0.070  | 0.290   | 0.6265 | 0.752  | 0       |

| prompt | on-brief Δ recall vs G (95 % CI) | off-brief Δ recall vs G | passes | failed bars         |
| ------ | -------------------------------- | ----------------------- | ------ | ------------------- |
| B      | +0.204 (+0.041, +0.360)          | -0.184                  | no     | off_brief_loss, cer |
| BG     | +0.245 (+0.128, +0.365)          | -0.020                  | yes    | none                |
