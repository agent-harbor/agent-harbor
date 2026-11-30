# MiniCPM-o TTS decode integration study: pre-registration

<!-- cspell:ignore prereg minicpm cudagraph multinomial logits integ INTEG prerun replayer argmax selfcheck -->

> **Status:** approved 2026-11-27 by Zahary Karadjov (relayed by voice-mgr; vuc-integ-study-answers-2026-11-27.md). The bars below are the ones
> proposed, unchanged. The approval is recorded in [`prereg.json`](prereg.json) too (its top-level
> `status`, `bars.status` and `listening.status`), and `prerun_check.py` refuses to pass unless all
> three read approved.

## Attempts

- **2026-11-27 14:18Z: stopped at the self-check, before any measured block.** The image built,
  and `prerun_check.py` passed in it. The memory stage's `install()` then raised: "the graph
  self-check failed: graph_steps 0, graph_launches 93".
  - The graph had run. The self-check reply's own record shows 93 graph steps against the 93
    `cudaGraphLaunch` calls the profiler counted, 1.0 per step.
  - The cause: the self-check read the decoder's step counter after the reply wrapper had
    already zeroed it.
  - The fix: `graph_selfcheck` now reads the reply's own counters, with a test, and there is a
    GPU smoke stage (`integ_decode.py smoke`).
  - Only the study sources' sha256 moved in `prereg.json`; every bar stays as approved.
  - Evidence: `~/vuc-work.noindex/integ/run1-failed/`.

## Why this study

The spike rerun (2026-11-27, `../spike/results/2026-11-27-tts-decode-spike-rerun.md`) showed that
variant 2 (a StaticCache and CUDA graphs over the whole decode step) takes the TTS decode step
from 47 ms to 2.9 ms per token at load about 100. It also failed two bars:

- exact greedy token equality, 2 of 20;
- extra peak memory, +0.85 GB against 0.5 GB.

The operator chose option (a) (`vuc-first-wave-answers-2026-11-25-addendum.md`, "The spike rerun
results"). This study replaces token equality with a perceptual bar. It also sets a memory budget
that fits GPU 0 and re-measures RTF and stalls. The decode step stays in this study's own module
(`integ_decode.py`), loaded by a study-only image. Integrating it into `../minicpm.py` is a
separate approval after the study.

## What runs

- **One server process, two arms.** The study image is `voice-talker:latest` plus
  build-essential plus this directory's files. It runs the image's own `server.py`, with
  `integ_decode.install` run on the model thread after the backend's load and warm-up.
  - **eager:** the remote code's `generate_with_buffer`, unchanged. This is the talker's loop.
  - **graph:** variant 2. It uses the same eager prefill and token choice per text chunk. Each
    decode step is one CUDA graph replay, and it samples with `torch.multinomial`'s own
    one-sample algorithm (`argmax(p / q)`, where `q ~ Exp(1)` is drawn eagerly from the default
    generator).
  - The arm is read from `<work>/arm` once at the start of every reply, and the study records the
    arm each reply ran.
- **Equivalence, tested.** On the CPU, with the model's own remote loop, a float64 stand-in TTS
  and one seed, the graph arm's loop gives the remote loop's tokens, chunks and generator state.
  The overflow path is included (`tests/test_integ_decode.py`). On the GPU in bf16 the tokens
  diverge, as the spike showed, because the kernels round differently. That divergence is why
  the bar is perceptual.
- **The blocks.** There are eight blocks in the order eager, graph, graph, eager, eager, graph,
  graph, eager (ABBA ABBA). Each block opens one connection and sends first_audio.py's
  instructions with greedy text decoding. Then it asks the "Hello!" warm-up (not measured) and
  prompts 0-9, giving 40 replies per arm. With greedy text, both arms speak the same sentences.
  The speech tokens are sampled in both arms, as the talker samples them.
- **The context checks.** These run after the blocks, in the graph arm: three sessions with the
  conductor's instructions plus a 4000-token screen context, and three with 6000 tokens
  (`latency/context_limit.py`'s `instructions()`). Each session asks one text prompt.
- **The memory stage** runs in its own container before the server
  (`integ_decode.py memory`). It is described in [README.md](README.md).

## The bars and why

All bars were proposed and are **approved 2026-11-27 by Zahary Karadjov (relayed by voice-mgr; vuc-integ-study-answers-2026-11-27.md)**.

### 1. Perceptual: round-trip CER

- **What is measured.** Each measured reply's WAV, as the client received it, is transcribed
  once by voice-stt (`deepdml/faster-whisper-large-v3-turbo-ct2`, `en`). Its CER is computed
  against the reply's own text after normalization (`integ_analysis.normalize`). Each arm's
  corpus CER is the sum of its edits over the sum of its reference characters.
- **Bar.** Corpus CER (graph) − corpus CER (eager) ≤ **0.03**, and replies with CER > 0.25 in
  the graph arm ≤ the eager arm's + **1**.
- **Why 0.03.**
  - Both arms draw from the same distribution with the same algorithm and random stream; only
    the rounding differs. So the expected difference is zero, and the margin only has to cover
    sampling noise.
  - 40 short replies are about 1,800 normalized characters per arm. Whisper's errors on clean
    TTS English come as whole-word events of about 6 characters. At a CER near 3 %, that is
    about 9 events per arm.
  - The difference of two such counts has a standard deviation of about √18 × 6 / 1800 ≈ 1.4
    points. A 3-point margin is about 2 SD, so a sound decoder fails it about 2-3 % of the time.
  - A broken decode step makes the CER jump by tens of points: wrong positions, a stale cache or
    frozen noise give garbled or looping speech.
- **Why the garbled count.** One catastrophic reply would be diluted in the corpus average, so
  the count catches it; one more than eager is allowed as noise.
- **Reported, not judged:** the difference with a 95 % CI that resamples prompts.

### 2. Perceptual: the operator's listening check

- **What is rated.** There are 10 pairs, one per prompt: the first eager and the first graph
  reply (blocks 1 and 2), which say the same sentence. The 20 clips have opaque codes in one
  seeded shuffle, with a seeded X/Y order per pair. `rating-sheet.md` and `key.json` are written
  separately (`listening.py`), as for the Bulgarian stress check.
- **Who rates.** The operator, off the agent hosts. No automated run plays audio.
- **Bar.** Every pair rated, and **0** pairs with a defect noted only in the graph clip.
- **Why 0.** CER only sees what Whisper understands. Clicks, cut-offs at chunk joins, a robotic
  voice or broken prosody need an ear, and a defect heard only in the graph clip is a finding to
  explain before integrating.
- **Reported, not judged:** which clip is better. Two samples of one distribution should be a
  coin toss.

### 3. Memory: a budget that fits GPU 0

- **Bar.** The serving process's install record must show max(allocated delta, reserved delta)
  ≤ **150 000 000 bytes**. Each delta is measured after `gc.collect()` and `empty_cache()`,
  before and after the graph decoder is built, compiled, recorded and self-checked. In
  addition, the 4000-token context must answer in **3 of 3** sessions in the graph arm, with no
  `oom_recovery` and no `gpu_state_released`.
- **Why 150 MB** ([README.md](README.md), "Where variant 2's memory went"):
  - The spike's +0.85 GB is mostly not need. 0.60 GB is allocator fragmentation from the
    allocation order, and 0.19 GB is the cache length.
  - At max_cache_len 1024, allocated after empty_cache, the estimate is about 73 MB allocated
    and 110-120 MB reserved.
  - The talker's real limit is not the `/health` peak; that peak is set by the cuDNN benchmark's
    workspace search, which takes whatever is free. The real limit is the context it can hold.
    On 2026-11-03, 4824 KV tokens (4000 of context) answered 3 of 3 times, and 6966 KV tokens
    (6000) failed 1 of 3.
  - The KV between those two points is 2142 × 147 456 bytes = 316 MB. That is headroom known to
    exist at the 4000-token limit. A 150 MB addition leaves about half of it, and the context
    check confirms it on the current talker.

### 4. Speed: RTF, stalls and first audio, against the current talker

The terms are the CPU-weight A/B's: rtf from the talker log (audio / (done − first audio)), the
client's stall count, and first audio from the talker log.

- **Gates:**
  - all 40 graph replies completed;
  - graph median rtf ≥ eager median rtf;
  - graph p10 rtf ≥ eager p10 rtf;
  - graph stalls ≤ eager stalls;
  - graph median first audio ≤ eager median + **0.05 s**.
- **Why these gates.** The question is whether the integrated decode step makes the talker worse
  anywhere. It is expected to make it better: TTS time is 10.7-17 ms per audio token today, and
  should be about 3-5 ms with graphs. The 0.05 s first-audio allowance covers the noise of the
  first chunk's eager prefill, which is unchanged.
- **Reported, not a gate:** the CPU-weight A/B's own bar on the graph arm (p10 rtf ≥ 1.0 and 0
  stalls). It measures the whole talker (LLM, token2wav, the first-delta schedule), not the
  decode step.
- **Load.** The verdict is `pass` only if the graph arm's median load1 is ≥ 30, the spike's
  loaded threshold. Otherwise it is `pass_load_not_reached`. The run creates no load and does
  not wait for it.

## Validity

The image's validity rule:

- `prerun_check.py` runs inside the exact image before the talker is stopped, and the runner runs
  it again before the first block.
- It checks the sha256 of `/app/minicpm.py` (`da129b44f8a7`), `server.py` (`556a208c9460`) and
  `onset.py` (`ea0ec5c6e8c1`), and of the study's `integ_decode.py` and `prerun_check.py`.
- It checks the base image id (`sha256:3b29b98f9556…`) and that the study image is that base plus
  exactly 2 layers.
- It also checks for a C compiler, for torch 2.8.0+cu128 and transformers 4.51.0, and for the
  remote code's sha256.
- It prints every hash and exits non-zero on any mismatch.

The other conditions are in `prereg.json` "validity":

- the lock was held;
- /health reported 0 clients and the registered sources;
- the blocks ran in the registered order;
- every reply ran its block's arm;
- the graph replies replayed CUDA graphs;
- every reply was logged and transcribed.

`check_integ_results.py` recomputes everything and refuses an export whose recorded hashes or
figures differ.
