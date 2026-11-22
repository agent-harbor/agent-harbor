# vuc_c1_brief_coverage, 2026-11-22

Host m4; model `/var/lib/llm-models/qwen3.6-35b-a3b-q4_k_m.gguf` (llama.cpp b8983-80afa33) at `http://gpu-server-001.home.arpa:8080`, temperature 0, seed 1234. Export: `2026-11-22-gpu-server-001-brief-coverage.json`; check: `python3 check_coverage.py results/2026-11-22-gpu-server-001-brief-coverage.json`.

| situation | kind         | answered (of 5) | grader correct | summary tokens | brief tokens | answered from summary |
| --------- | ------------ | --------------- | -------------- | -------------- | ------------ | --------------------- |
| S01       | call_request | 4               | 4              | 842            | 1289         | 3                     |
| S02       | call_request | 4               | 4              | 781            | 958          | 4                     |
| S03       | call_request | 5               | 5              | 741            | 808          | 4                     |
| S04       | urgent       | 2               | 2              | 638            | 964          | 2                     |
| S05       | call_request | 5               | 5              | 418            | 709          | 5                     |
| S06       | urgent       | 4               | 4              | 408            | 840          | 3                     |
| S07       | call_request | 4               | 4              | 596            | 836          | 3                     |
| S08       | call_request | 4               | 4              | 790            | 919          | 4                     |
| S09       | call_request | 4               | 4              | 430            | 555          | 4                     |
| S10       | urgent       | 2               | 2              | 521            | 1118         | 2                     |
| S11       | call_request | 4               | 4              | 669            | 771          | 4                     |
| S12       | call_request | 3               | 3              | 595            | 637          | 4                     |

- **Answered from the brief alone: 45 of 60** (75.0 %; Wilson 95 % CI 62.8 % to 84.2 %; cluster bootstrap over situations 63.3 % to 85.0 %). Threshold: at least 48 of 60.
- **Talker summary within 4000 tokens: 12 of 12** (median 596, p10 418, p90 790, max 842; MiniCPM-o 4.5 tokenizer, the talker's system item).
- Brief size: median 836 tokens (p10 637, p90 1118, max 1289).
- Grader and exact check: grader correct 45 of 60; exact check passed 52 of the 56 where it applies; agreement 45 of 56 (80.4 %), Cohen's kappa 0.35; grader replies unparsed: 0.
- Secondary (no threshold): answered from the talker summary alone: 42 of 60 (70.0 %).
- **Verdict: FAIL** against the pre-registered threshold.
