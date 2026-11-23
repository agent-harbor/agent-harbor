# vuc_c1_brief_coverage, 2026-11-23, run 2

Run 2 (`preregistration/run2.md`): run 1's briefs, summaries and answers (`2026-11-22-gpu-server-001-brief-coverage.json`), graded again with `prompts/grader_run2.txt`.

Host m4; model `/var/lib/llm-models/qwen3.6-35b-a3b-q4_k_m.gguf` (llama.cpp b8983-80afa33) at `http://gpu-server-001.home.arpa:8080`, temperature 0, seed 1234. Export: `2026-11-23-gpu-server-001-brief-coverage-run2.json`; check: `python3 check_coverage.py results/2026-11-23-gpu-server-001-brief-coverage-run2.json`.

| situation | kind         | answered (of 5) | grader correct | summary tokens | brief tokens | answered from summary |
| --------- | ------------ | --------------- | -------------- | -------------- | ------------ | --------------------- |
| S01       | call_request | 4               | 4              | 842            | 1289         | 4                     |
| S02       | call_request | 5               | 5              | 781            | 958          | 4                     |
| S03       | call_request | 5               | 5              | 741            | 808          | 4                     |
| S04       | urgent       | 3               | 3              | 638            | 964          | 3                     |
| S05       | call_request | 5               | 5              | 418            | 709          | 5                     |
| S06       | urgent       | 5               | 5              | 408            | 840          | 3                     |
| S07       | call_request | 5               | 5              | 596            | 836          | 5                     |
| S08       | call_request | 5               | 5              | 790            | 919          | 5                     |
| S09       | call_request | 4               | 4              | 430            | 555          | 4                     |
| S10       | urgent       | 4               | 4              | 521            | 1118         | 3                     |
| S11       | call_request | 4               | 4              | 669            | 771          | 5                     |
| S12       | call_request | 4               | 4              | 595            | 637          | 4                     |

- **Answered from the brief alone: 53 of 60** (88.3 %; Wilson 95 % CI 77.8 % to 94.2 %; cluster bootstrap over situations 80.0 % to 95.0 %). Threshold: at least 48 of 60.
- **Talker summary within 4000 tokens: 12 of 12** (median 596, p10 418, p90 790, max 842; MiniCPM-o 4.5 tokenizer, the talker's system item).
- Brief size: median 836 tokens (p10 637, p90 1118, max 1289).
- Grader and exact check: grader correct 53 of 60; exact check passed 52 of the 56 where it applies; agreement 53 of 56 (94.6 %), Cohen's kappa 0.70; grader replies unparsed: 0.
- Secondary (no threshold): answered from the talker summary alone: 49 of 60 (81.7 %).
- **Verdict: PASS** against the pre-registered threshold.
