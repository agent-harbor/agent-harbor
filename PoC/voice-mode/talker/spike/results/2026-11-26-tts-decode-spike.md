# MiniCPM-o speech-decoder (TTS) serving spike: results

<!-- cspell:ignore prereg cudagraph cudnn -->

Pre-registration: `PoC/voice-mode/talker/spike/prereg.json` at commit `86c6d15f6cca4b50bcda94c85d8da06d09d685cd` (sha256 `90f41015339b3333`). Host: gpu-server-002; started 2026-11-26T16:02:51+0000, finished 2026-11-26T16:15:45+0000.

Verdict: invalid

The p90 is judged on loaded replies.

| criterion            | value     | limit     | holds |
| -------------------- | --------- | --------- | ----- |
| median_step_ms       | 29.4761   | 3.0       | no    |
| p90_step_ms          | 58.8711   | 5.0       | no    |
| greedy_equal_prompts | 6         | 20        | no    |
| extra_peak_bytes     | 819986432 | 500000000 | no    |
| warm_compile_s       | 110.199   | 120.0     | yes   |

Fallback: variant 1 median 13.06 ms per step (limit 6.0): not reached.

Validity problems:

- variant 2 replayed 0.0 CUDA graphs per profiled decode step (needs >= 1)

| run     | median ms | p10   | p90   | decode median | prefill median | ms/token | tokens | loaded replies | load1 median | kernels/step | launches/step | graphs/step | peak alloc GB | peak reserved GB | warm-up s |
| ------- | --------- | ----- | ----- | ------------- | -------------- | -------- | ------ | -------------- | ------------ | ------------ | ------------- | ----------- | ------------- | ---------------- | --------- |
| v0      | 11.98     | 11.15 | 29.60 | 11.96         | 12.54          | 16.66    | 1640   | 0              | 17.02        | 977.94       | 977.94        | 0.0         | 21.95         | 21.99            | 0.77      |
| v1_cold | 13.11     | 12.82 | 14.57 | 13.10         | 13.88          | 14.49    | 1640   | 0              | 15.29        | 977.94       | 977.94        | 0.0         | 21.95         | 21.99            | 62.54     |
| v2_cold | 11.23     | 10.95 | 15.72 | 11.23         | 11.75          | 13.51    | 1671   | 0              | 18.81        | 981.19       | 981.19        | 0.0         | 22.21         | 22.81            | 50.89     |
| v1_warm | 13.06     | 12.83 | 13.94 | 13.05         | 13.55          | 14.03    | 1640   | 0              | 19.25        | 977.94       | 977.94        | 0.0         | 21.95         | 21.99            | 77.53     |
| v2_warm | 29.48     | 23.24 | 58.87 | 29.48         | 29.02          | 39.77    | 1671   | 20             | 44.84        | 981.19       | 981.19        | 0.0         | 22.20         | 22.81            | 110.20    |

Greedy tokens equal to variant 0: {'1': 20, '2': 6}; variant 0 equal to the remote loop: 20. Extra peak memory of variant 2: 0.82 GB.

## What this run shows

The run did not measure variants 1 and 2 as defined, so the verdict is
invalid. The voice-talker image is built on `pytorch/pytorch:2.8.0-cuda12.8-cudnn9-runtime`,
which has no C compiler. TorchInductor stopped on every graph with
"Failed to find C compiler" (36 times in the v2_warm log), and
torch.compile fell back to eager in both variants. There were no Triton
kernels and no CUDA graphs: about 980 kernel launches per step in every run,
and 0 cudaGraphLaunch. So none of the figures above for v1 and v2 belong to
a compiled decoder. The "warm-up s" column is time spent trying and failing
to compile.

What still holds:

- **Eager baseline (v0):** median 11.98 ms per step, p90 29.6 ms, at load1
  16-18. That is about 980 GPU kernels per step, all launched one at a time.
  The serving review estimated 400-600 launches per token; the measured
  figure is about twice that.
- **The eager replay is faithful:** v0's tokens equal the remote loop's own
  greedy tokens on 20 of 20 prompts.
- **Load sensitivity:** v2_warm also ran eager, with load1 at 39.6-53.5 from
  a CI burst during it. Its median rose to 29.5 ms and its p90 to 58.9 ms,
  against 11.2 ms for the same code in v2_cold at load1 about 18.
- **The StaticCache path changes greedy tokens even without a graph:** v2's
  eager StaticCache replay (masked attention over 4096 slots) matches eager
  DynamicCache on only 6 of 20 prompts. v1, which fell back to the plain
  eager path, matches 20 of 20. The token-equality bar is therefore at risk
  for variant 2 regardless of graphs.
- **Memory:** the StaticCache costs about 0.26 GB allocated, and the peak
  reserved is 0.82 GB above v0's. That is already more than the 0.5 GB bar,
  before any graph pool. It is measured with eager fallback, so it is
  indicative only.

## To measure it

A rerun needs a compiler in the container: an image with gcc, or the talker
image plus `build-essential`. That changes the deployed image, so it is the
driver's and operator's decision. The bar, the prompts and the
pre-registration commit can stay as they are.
