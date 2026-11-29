# gpu-server-002 talker with the first-delta fix: --cpu-shares 1024 (A) against 8192 (B), re-run with a high-load block

- **Verdict: FAIL** against the pre-registered bar: B has a p10 real-time factor (rtf) of at least 1.0 and zero stalls over its 20 replies, at the load the run records; every one of B's 20 replies completed.
  - B has 10 stalls (max 0)
- **High-load block: FAIL** by the same bar, judged separately; load1 reached 48 before it (waited 714 s).
  - high-load p10 rtf 0.5133 < 1.0
  - the high-load block has 45 stalls (max 0)
- D (the chunk schedule) indicated: yes (B's p10 rtf 1.00, the registered trigger is below 1.2); reported, not built.
- Valid: yes
- Pre-registration: `PoC/voice-mode/latency/talker_first_delta_ab_prereg.json`, commit 58daf30cf7d183d642db2225ee104f1eb97c4690, sha256 18f181c17613.
- Run: 2026-11-26T16:17:41Z to 2026-11-26T16:33:18Z, client m4, talker gpu-server-002 (sources server.py 556a208c9460, onset.py ea0ec5c6e8c1, minicpm.py da129b44f8a7, TALKER_PROFILE=1), container 1f6525afadd5 started 2026-11-26T16:16:36.044652332Z.
- gpu-server-002 load1 over the run: 28.2 (p10 26.5, p90 30.4), 31 samples every 5 s.
- Final `--cpu-shares`: 8192 (cpu.weight 532).

## The arms

|                               | A (1024)                  | B (8192)                  |
| ----------------------------- | ------------------------- | ------------------------- |
| replies completed             | 20 of 20                  | 20 of 20                  |
| rtf median (p10, p90)         | 1.95 (p10 0.67, p90 3.77) | 2.32 (p10 1.00, p90 4.46) |
| rtf min                       | 0.52                      | 0.80                      |
| client rtf median (p10, p90)  | 1.96 (p10 0.67, p90 3.86) | 2.35 (p10 1.01, p90 4.67) |
| first audio, talker log, s    | 0.91 (p10 0.69, p90 2.24) | 0.94 (p10 0.66, p90 1.63) |
| first audio delta, client, s  | 0.92 (p10 0.70, p90 2.26) | 0.96 (p10 0.67, p90 1.67) |
| reply audio, s                | 1.50 (p10 1.13, p90 4.46) | 1.58 (p10 1.22, p90 4.01) |
| first delta audio, s          | 0.59 (p10 0.58, p90 0.59) | 0.58 (p10 0.57, p90 0.59) |
| stalls (s)                    | 27 (11.95)                | 10 (4.18)                 |
| load1 during the arm's blocks | 28.4 (p10 26.5, p90 30.4) | 28.0 (p10 26.7, p90 30.3) |
| talker CPU, s                 | 88.7                      | 78.9                      |
| cpu.pressure some, s          | 6.5                       | 1.3                       |
| cpu.pressure full, s          | 4.1                       | 0.5                       |
| some / CPU used               | 0.07                      | 0.02                      |

## A against B (B - A, 95 % bootstrap CI)

- median rtf: 0.37 [-0.66, 2.06]
- p10 rtf: 0.33 [-0.36, 0.89]
- block-pair differences of mean rtf: 1.92, 0.01, -0.29, 0.97

## Stage split (TALKER_PROFILE=1, seconds per reply, CUDA-synchronized)

| stage                  | A whole reply | B whole reply | A to first chunk | B to first chunk |
| ---------------------- | ------------- | ------------- | ---------------- | ---------------- |
| llm                    | -             | -             | -                | -                |
| tts                    | -             | -             | -                | -                |
| token2wav              | -             | -             | -                | -                |
| tts ms per audio token | -             | -             |                  |                  |

## Blocks

| block | arm | cpu.weight | wall s | load1 median (min-max) | CPU s | some s | full s | some/CPU |
| ----- | --- | ---------- | ------ | ---------------------- | ----- | ------ | ------ | -------- |
| 1     | A   | 100        | 29.3   | 28.1 (26.5-29.7)       | 32.2  | 2.5    | 1.6    | 0.08     |
| 2     | B   | 532        | 16.5   | 29.1 (27.1-30.4)       | 21.2  | 0.4    | 0.0    | 0.02     |
| 3     | A   | 100        | 8.2    | 29.8 (29.3-30.2)       | 12.1  | 0.1    | 0.1    | 0.01     |
| 4     | B   | 532        | 12.1   | 28.2 (27.1-28.4)       | 16.1  | 0.3    | 0.1    | 0.02     |
| 5     | A   | 100        | 13.3   | 27.9 (26.7-28.9)       | 18.7  | 0.0    | 0.0    | 0.00     |
| 6     | B   | 532        | 18.1   | 26.7 (26.4-27.2)       | 24.3  | 0.5    | 0.4    | 0.02     |
| 7     | A   | 100        | 25.4   | 27.7 (26.2-32.4)       | 25.7  | 3.8    | 2.4    | 0.15     |
| 8     | B   | 532        | 12.9   | 30.2 (28.8-31.6)       | 17.3  | 0.0    | 0.0    | 0.00     |

## Replies

| block | arm | prompt | first audio s | done s | audio s | rtf  | client rtf | stalls |
| ----- | --- | ------ | ------------- | ------ | ------- | ---- | ---------- | ------ |
| 1     | A   | 0      | 2.23          | 5.51   | 3.16    | 0.96 | 0.96       | 3      |
| 1     | A   | 1      | 0.86          | 2.43   | 1.91    | 1.22 | 1.22       | 0      |
| 1     | A   | 2      | 0.84          | 1.59   | 1.43    | 1.91 | 1.92       | 0      |
| 1     | A   | 3      | 0.70          | 3.94   | 1.69    | 0.52 | 0.53       | 2      |
| 1     | A   | 4      | 1.50          | 11.89  | 7.14    | 0.69 | 0.69       | 12     |
| 2     | B   | 0      | 0.83          | 1.95   | 2.46    | 2.20 | 2.21       | 0      |
| 2     | B   | 1      | 0.60          | 0.96   | 1.39    | 3.86 | 3.93       | 0      |
| 2     | B   | 2      | 0.63          | 0.81   | 1.22    | 6.78 | 6.55       | 0      |
| 2     | B   | 3      | 0.81          | 6.41   | 4.49    | 0.80 | 0.80       | 3      |
| 2     | B   | 4      | 1.06          | 3.26   | 2.80    | 1.27 | 1.28       | 0      |
| 3     | A   | 5      | 0.96          | 1.70   | 1.87    | 2.53 | 2.58       | 0      |
| 3     | A   | 6      | 0.69          | 1.11   | 1.19    | 2.83 | 2.85       | 0      |
| 3     | A   | 7      | 0.73          | 1.00   | 1.03    | 3.81 | 3.90       | 0      |
| 3     | A   | 8      | 0.67          | 1.37   | 1.54    | 2.20 | 2.23       | 0      |
| 3     | A   | 9      | 0.61          | 1.00   | 1.30    | 3.33 | 3.41       | 0      |
| 4     | B   | 5      | 0.93          | 2.24   | 2.98    | 2.27 | 2.28       | 0      |
| 4     | B   | 6      | 1.98          | 3.35   | 1.27    | 0.93 | 0.93       | 1      |
| 4     | B   | 7      | 2.09          | 2.56   | 1.55    | 3.30 | 3.45       | 0      |
| 4     | B   | 8      | 0.66          | 1.04   | 1.46    | 3.84 | 3.87       | 0      |
| 4     | B   | 9      | 0.80          | 1.04   | 1.06    | 4.42 | 4.58       | 0      |
| 5     | A   | 0      | 1.01          | 4.05   | 4.43    | 1.46 | 1.46       | 0      |
| 5     | A   | 1      | 0.69          | 1.08   | 1.47    | 3.77 | 3.81       | 0      |
| 5     | A   | 2      | 0.82          | 1.21   | 1.46    | 3.74 | 3.86       | 0      |
| 5     | A   | 3      | 0.74          | 2.53   | 3.58    | 2.00 | 2.01       | 0      |
| 5     | A   | 4      | 0.98          | 2.61   | 2.90    | 1.78 | 1.78       | 0      |
| 6     | B   | 0      | 0.77          | 3.09   | 3.96    | 1.71 | 1.71       | 1      |
| 6     | B   | 1      | 1.03          | 1.44   | 1.39    | 3.39 | 3.44       | 0      |
| 6     | B   | 2      | 0.95          | 1.30   | 1.31    | 3.74 | 3.81       | 0      |
| 6     | B   | 3      | 1.40          | 4.07   | 3.80    | 1.42 | 1.42       | 1      |
| 6     | B   | 4      | 1.14          | 6.44   | 5.37    | 1.01 | 1.02       | 4      |
| 7     | A   | 5      | 1.56          | 10.50  | 4.76    | 0.53 | 0.53       | 8      |
| 7     | A   | 6      | 2.36          | 3.21   | 1.14    | 1.34 | 1.33       | 1      |
| 7     | A   | 7      | 2.42          | 3.25   | 1.03    | 1.24 | 1.27       | 1      |
| 7     | A   | 8      | 2.17          | 2.83   | 1.35    | 2.05 | 2.03       | 0      |
| 7     | A   | 9      | 0.96          | 1.23   | 1.14    | 4.22 | 4.32       | 0      |
| 8     | B   | 5      | 0.99          | 3.64   | 3.65    | 1.38 | 1.38       | 0      |
| 8     | B   | 6      | 0.74          | 1.51   | 1.82    | 2.36 | 2.41       | 0      |
| 8     | B   | 7      | 0.98          | 2.01   | 1.62    | 1.57 | 1.56       | 0      |
| 8     | B   | 8      | 0.81          | 1.11   | 1.22    | 4.07 | 4.11       | 0      |
| 8     | B   | 9      | 1.59          | 1.85   | 1.26    | 4.85 | 5.43       | 0      |
| 9     | B   | 0      | 3.19          | 9.95   | 3.47    | 0.51 | 0.51       | 6      |
| 9     | B   | 1      | 2.86          | 4.47   | 1.44    | 0.89 | 0.89       | 2      |
| 9     | B   | 2      | 2.82          | 4.51   | 1.51    | 0.89 | 0.89       | 2      |
| 9     | B   | 3      | 3.38          | 12.58  | 4.72    | 0.51 | 0.51       | 8      |
| 9     | B   | 4      | 1.99          | 6.22   | 3.55    | 0.84 | 0.84       | 6      |
| 9     | B   | 5      | 1.38          | 7.07   | 3.69    | 0.65 | 0.65       | 6      |
| 9     | B   | 6      | 3.35          | 8.85   | 3.94    | 0.72 | 0.72       | 5      |
| 9     | B   | 7      | 2.12          | 7.90   | 3.30    | 0.57 | 0.57       | 5      |
| 9     | B   | 8      | 1.78          | 2.45   | 1.42    | 2.12 | 2.16       | 0      |
| 9     | B   | 9      | 1.79          | 5.00   | 3.02    | 0.94 | 0.94       | 5      |

## The high-load block

- Registered: after block 8, read gpu-server-002's load1 (/proc/loadavg, read-only) every 15 s until it is at least 48 or 1800 s have passed, then run one more block of arm B (--cpu-shares 8192) with all ten prompts in order (0-9), either way, and record whether the load was reached. The bench creates no load. The block is judged separately by the same bar (p10 rtf at least 1.0, zero stalls, all 10 replies completed); the main verdict is B's 20 replies in blocks 1-8
- load1 while waiting: 23.2 (p10 17.0, p90 34.0); reached 48: yes; waited 714 s.
- load1 during the block: 56.7 (p10 50.6, p90 61.7).
- replies completed 10 of 10; rtf 0.78 (p10 0.51, p90 1.06); client rtf 0.78 (p10 0.51, p90 1.06); first audio 2.47 (p10 1.74, p90 3.35) s; first delta audio 0.58 (p10 0.57, p90 0.59) s; stalls 45 (19.40 s).

<!-- end of the generated part: check_talker_ab_results.py compares everything above -->

## Discussion (hand-written, not checked)

**Command:** `~/vuc-work.noindex/chunk/venv/bin/python talker_cpushares_ab.py --prereg
PoC/voice-mode/latency/talker_first_delta_ab_prereg.json --export
results/2026-11-26-gpu2-talker-first-delta-ab --prereg-commit 58daf30cf7d1` from m4, under the
driver's gpu2 lock. Checked with `python3 check_talker_ab_results.py
results/2026-11-26-gpu2-talker-first-delta-ab.json` (exit 0).

**The fix did what it was built to do.** Every first delta carried 0.57-0.59 s of audio in both
arms and in the high-load block, against 0.32-0.36 s before. Stalls at the first chunk boundary
fell, as a share of all stalls, from 16 of 19 in the first A/B to 9 of 37 in blocks 1-8. B
still had 3 there.

**The bar still fails, now on throughput.** Most stalls now fall later in the reply (7 of B's 10,
17 of A's 27). That is where the real-time factor, not the first chunk, decides. B's p10 rtf was
1.00 against 1.87 in the first A/B. The load was about the same (load1 26-32 against 20-38), but
the talker's cpu.pressure was higher (A some/CPU 0.07 against 0.01). So this host was more
contended at the same load1. In the high-load block (load1 50-62), B ran at 0.78x real time
(p10 0.51). It stalled 45 times in 10 replies, mostly mid-reply, and first audio was 2.47 s.
**D (the chunk schedule) is now indicated** by its registered trigger (B's p10 rtf 1.00 < 1.2).
It is reported, not built.

**First audio.** B's median first audio was 0.94 s, against 0.52 s in the first A/B. That is more
than the expected cost of the top-up (about 0.15 s). This run cannot split it into the top-up and
the host's state. The stage split is empty because the deploy ran without `TALKER_PROFILE=1`,
which the pre-registration's `talker.env` names. The validity checks do not cover the
environment, so the run is still valid by its registered conditions. A run on a quieter host, or
with the profile on, would separate the two.

**CPU weight.** B again had less CPU pressure than A (some/CPU 0.02 against 0.07) and fewer
stalls (10 against 27). The whole-run CIs of the rtf differences include 0 (median +0.37
[-0.66, 2.06], p10 +0.33 [-0.36, 0.89]).

<!-- cspell:ignore cpushares prereg minicpm playout loadavg -->
