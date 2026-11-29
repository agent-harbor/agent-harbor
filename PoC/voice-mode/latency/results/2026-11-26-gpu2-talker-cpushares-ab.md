# gpu-server-002 talker: --cpu-shares 1024 (A) against 8192 (B), under CI load

- **Verdict: FAIL** against the pre-registered bar: B has a p10 real-time factor (rtf) of at least 1.0 and zero stalls over its 20 replies, at the load the run records; every one of B's 20 replies completed.
  - B has 4 stalls (max 0)
- D (the chunk schedule) indicated: no (B's p10 rtf 1.87, the registered trigger is below 1.2); reported, not built.
- Valid: yes
- Pre-registration: `PoC/voice-mode/latency/talker_cpushares_ab_prereg.json`, commit d3abcc867fa4cf53f1e2f7b43bc53d6457e3d470, sha256 62b2054c855b.
- Run: 2026-11-26T15:32:37Z to 2026-11-26T15:34:24Z, client m4, talker gpu-server-002 (sources server.py c7db7e8a3247, onset.py 6f1693215755, minicpm.py f959b4a9962c, TALKER_PROFILE=1), container 574e8b0efa9b started 2026-11-26T15:25:05.64399714Z.
- gpu-server-002 load1 over the run: 26.4 (p10 21.1, p90 36.2), 24 samples every 5 s.
- Final `--cpu-shares`: 8192 (cpu.weight 532).

## The arms

|                               | A (1024)                  | B (8192)                  |
| ----------------------------- | ------------------------- | ------------------------- |
| replies completed             | 20 of 20                  | 20 of 20                  |
| rtf median (p10, p90)         | 1.87 (p10 1.26, p90 3.16) | 2.54 (p10 1.87, p90 3.71) |
| rtf min                       | 1.07                      | 1.17                      |
| client rtf median (p10, p90)  | 1.94 (p10 1.26, p90 3.24) | 2.52 (p10 1.87, p90 3.73) |
| first audio, talker log, s    | 0.70 (p10 0.51, p90 1.32) | 0.52 (p10 0.45, p90 0.79) |
| first audio delta, client, s  | 0.73 (p10 0.56, p90 1.35) | 0.54 (p10 0.47, p90 0.82) |
| reply audio, s                | 1.67 (p10 1.23, p90 4.05) | 1.59 (p10 1.24, p90 3.07) |
| stalls (s)                    | 15 (2.75)                 | 4 (0.74)                  |
| load1 during the arm's blocks | 29.1 (p10 21.6, p90 37.3) | 24.8 (p10 20.2, p90 32.5) |
| talker CPU, s                 | 66.7                      | 53.3                      |
| cpu.pressure some, s          | 1.0                       | 0.2                       |
| cpu.pressure full, s          | 0.9                       | 0.1                       |
| some / CPU used               | 0.01                      | 0.00                      |

## A against B (B - A, 95 % bootstrap CI)

- median rtf: 0.67 [-0.39, 1.23]
- p10 rtf: 0.61 [-0.10, 0.92]
- block-pair differences of mean rtf: 1.19, 0.69, -0.05, 0.07

## Stage split (TALKER_PROFILE=1, seconds per reply, CUDA-synchronized)

| stage                  | A whole reply             | B whole reply             | A to first chunk             | B to first chunk             |
| ---------------------- | ------------------------- | ------------------------- | ---------------------------- | ---------------------------- |
| llm                    | 0.35 (p10 0.21, p90 1.01) | 0.20 (p10 0.19, p90 0.51) | 0.344 (p10 0.207, p90 0.594) | 0.202 (p10 0.192, p90 0.422) |
| tts                    | 0.75 (p10 0.37, p90 2.02) | 0.58 (p10 0.32, p90 1.06) | 0.193 (p10 0.148, p90 0.425) | 0.147 (p10 0.144, p90 0.258) |
| token2wav              | 0.53 (p10 0.30, p90 1.69) | 0.48 (p10 0.27, p90 0.88) | 0.135 (p10 0.081, p90 0.255) | 0.083 (p10 0.078, p90 0.179) |
| tts ms per audio token | 16.8 (p10 10.9, p90 24.7) | 10.7 (p10 10.0, p90 17.9) |                              |                              |

## Blocks

| block | arm | cpu.weight | wall s | load1 median (min-max) | CPU s | some s | full s | some/CPU |
| ----- | --- | ---------- | ------ | ---------------------- | ----- | ------ | ------ | -------- |
| 1     | A   | 100        | 23.5   | 36.2 (35.4-38.2)       | 27.5  | 0.6    | 0.5    | 0.02     |
| 2     | B   | 532        | 10.5   | 32.5 (30.6-33.7)       | 13.1  | 0.1    | 0.0    | 0.01     |
| 3     | A   | 100        | 8.7    | 29.9 (29.1-30.6)       | 11.8  | 0.0    | 0.0    | 0.00     |
| 4     | B   | 532        | 7.3    | 27.4 (26.8-27.9)       | 10.0  | 0.0    | 0.0    | 0.00     |
| 5     | A   | 100        | 10.5   | 25.4 (24.8-25.9)       | 12.7  | 0.3    | 0.3    | 0.02     |
| 6     | B   | 532        | 13.5   | 23.9 (23.3-24.8)       | 17.5  | 0.0    | 0.0    | 0.00     |
| 7     | A   | 100        | 12.1   | 21.6 (21.4-22.0)       | 14.7  | 0.1    | 0.0    | 0.01     |
| 8     | B   | 532        | 10.4   | 20.2 (19.9-21.0)       | 12.7  | 0.1    | 0.0    | 0.01     |

## Replies

| block | arm | prompt | first audio s | done s | audio s | rtf  | client rtf | stalls |
| ----- | --- | ------ | ------------- | ------ | ------- | ---- | ---------- | ------ |
| 1     | A   | 0      | 1.16          | 4.90   | 4.02    | 1.07 | 1.07       | 2      |
| 1     | A   | 1      | 0.70          | 1.91   | 1.64    | 1.36 | 1.35       | 1      |
| 1     | A   | 2      | 0.93          | 2.15   | 1.67    | 1.37 | 1.36       | 1      |
| 1     | A   | 3      | 1.47          | 5.19   | 4.34    | 1.17 | 1.19       | 2      |
| 1     | A   | 4      | 0.84          | 5.15   | 5.48    | 1.27 | 1.27       | 2      |
| 2     | B   | 0      | 0.62          | 2.19   | 2.95    | 1.88 | 1.88       | 0      |
| 2     | B   | 1      | 0.46          | 0.90   | 1.10    | 2.50 | 2.46       | 0      |
| 2     | B   | 2      | 0.43          | 0.91   | 1.25    | 2.60 | 2.58       | 0      |
| 2     | B   | 3      | 0.56          | 1.71   | 2.99    | 2.60 | 2.63       | 0      |
| 2     | B   | 4      | 0.68          | 1.76   | 2.79    | 2.58 | 2.64       | 0      |
| 3     | A   | 5      | 0.51          | 1.43   | 2.15    | 2.34 | 2.33       | 0      |
| 3     | A   | 6      | 0.52          | 0.92   | 1.23    | 3.08 | 3.23       | 0      |
| 3     | A   | 7      | 0.90          | 2.47   | 1.99    | 1.27 | 1.28       | 2      |
| 3     | A   | 8      | 0.51          | 0.98   | 1.46    | 3.11 | 3.12       | 0      |
| 3     | A   | 9      | 0.63          | 1.00   | 1.27    | 3.43 | 3.39       | 0      |
| 4     | B   | 5      | 1.10          | 1.86   | 1.59    | 2.09 | 2.38       | 0      |
| 4     | B   | 6      | 0.45          | 0.90   | 1.55    | 3.44 | 3.32       | 0      |
| 4     | B   | 7      | 0.49          | 0.73   | 0.90    | 3.75 | 3.73       | 0      |
| 4     | B   | 8      | 0.50          | 0.84   | 1.25    | 3.68 | 3.85       | 0      |
| 4     | B   | 9      | 0.45          | 0.85   | 1.48    | 3.70 | 3.59       | 0      |
| 5     | A   | 0      | 1.41          | 3.09   | 3.11    | 1.85 | 1.87       | 1      |
| 5     | A   | 1      | 0.66          | 1.00   | 1.23    | 3.62 | 3.67       | 0      |
| 5     | A   | 2      | 0.46          | 1.02   | 1.75    | 3.12 | 3.21       | 0      |
| 5     | A   | 3      | 0.56          | 1.55   | 2.45    | 2.47 | 2.51       | 0      |
| 5     | A   | 4      | 0.58          | 1.21   | 1.66    | 2.63 | 2.74       | 0      |
| 6     | B   | 0      | 1.26          | 3.46   | 3.83    | 1.74 | 1.73       | 1      |
| 6     | B   | 1      | 0.45          | 1.02   | 1.83    | 3.21 | 3.52       | 0      |
| 6     | B   | 2      | 0.45          | 0.79   | 1.28    | 3.76 | 3.80       | 0      |
| 6     | B   | 3      | 0.56          | 1.60   | 2.81    | 2.70 | 2.72       | 0      |
| 6     | B   | 4      | 0.63          | 4.93   | 8.71    | 2.03 | 2.02       | 0      |
| 7     | A   | 5      | 0.70          | 2.88   | 3.67    | 1.68 | 1.68       | 0      |
| 7     | A   | 6      | 0.65          | 1.57   | 1.35    | 1.47 | 1.48       | 1      |
| 7     | A   | 7      | 0.86          | 1.33   | 1.31    | 2.79 | 2.91       | 0      |
| 7     | A   | 8      | 1.24          | 1.73   | 0.93    | 1.90 | 2.00       | 1      |
| 7     | A   | 9      | 1.31          | 2.32   | 1.50    | 1.49 | 1.50       | 2      |
| 8     | B   | 5      | 0.76          | 1.67   | 2.03    | 2.23 | 2.22       | 0      |
| 8     | B   | 6      | 0.52          | 1.33   | 1.59    | 1.96 | 1.97       | 0      |
| 8     | B   | 7      | 0.48          | 1.26   | 1.75    | 2.24 | 2.26       | 0      |
| 8     | B   | 8      | 0.51          | 1.14   | 1.29    | 2.05 | 2.07       | 1      |
| 8     | B   | 9      | 0.72          | 2.00   | 1.50    | 1.17 | 1.17       | 2      |

<!-- end of the generated part: check_talker_ab_results.py compares everything above -->

## Discussion (hand-written, not checked)

**Command:** `~/vuc-work.noindex/ab/venv/bin/python talker_cpushares_ab.py --export
results/2026-11-26-gpu2-talker-cpushares-ab --prereg-commit d3abcc867fa4` from m4; checked with
`python3 check_talker_ab_results.py results/2026-11-26-gpu2-talker-cpushares-ab.json` (exit 0).

**What failed.** B misses the bar on stalls alone. Its real-time factor clears the bar easily:
its p10 is 1.87 against a bar of 1.0. All 4 of B's stalls, and 13 of A's 15, fall at the first
chunk boundary or the one after it:

- The first audio delta carries only 0.32-0.36 s of audio, not the 0.56 s of 14 tokens. The onset
  trim (`trim.rms` 100, `max_trim` 2.0) removes the leading silence from it.
- So the second chunk (12 tokens, 0.48 s) has about 0.34 s to arrive, and a gap of 0.06-0.27 s
  past the playout is counted as a stall.
- The throughput afterwards is well above real time.

The stalls are therefore a first-chunk buffer effect, not a CPU-throughput effect. They are
measured at the client (m4, over the LAN), so network jitter adds to them.

**CPU weight.** B was faster than A in the two block pairs with the higher load:

| block pair | load1    | B - A, mean rtf |
| ---------- | -------- | --------------- |
| 1          | 32-36    | +1.19           |
| 2          | 27-30    | +0.69           |
| 3          | about 24 | -0.05           |
| 4          | about 21 | +0.07           |

B was also faster on the stage split:

- TTS 10.7 ms per audio token in B against 16.8 ms in A, at the median;
- first audio 0.52 s against 0.70 s.

Over the whole run, the 95 % bootstrap CIs of the differences include 0: median rtf +0.67
[-0.39, 1.23], p10 +0.61 [-0.10, 0.92].

**The load was low.** Load1 was 20-38 during the run, and it fell steadily (36 to 20). The talker's
cpu.pressure was small in both arms: some/CPU 0.01 or less, against about 1.0 since start in the
speed investigation. So this run did not see the heavy contention (load 48-104) that produced
0.33-0.8x. The A/B alternation controls for the trend, but not for the level.

<!-- cspell:ignore cpushares prereg minicpm playout -->
