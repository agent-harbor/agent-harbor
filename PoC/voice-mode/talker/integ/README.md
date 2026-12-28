# MiniCPM-o TTS decode integration study

<!-- cspell:ignore prereg minicpm cudagraph cudnn jsonl inductor integ INTEG prerun replayer argmax -->

This study puts the spike's variant 2 (a StaticCache and the whole TTS decode step under CUDA
graphs) into the talker. It runs in a study-only image, against the talker's own eager loop, in
the same server process. It measures three things:

- the audio, by round-trip STT CER and by the operator's blind listening check;
- the GPU memory, against a budget that fits GPU 0;
- RTF, stalls and first audio, in the CPU-weight A/B's terms.

The pre-registration is [`preregistration.md`](preregistration.md) and
[`prereg.json`](prereg.json). Its bars are approved 2026-11-27 by Zahary Karadjov (relayed by
voice-mgr; vuc-integ-study-answers-2026-11-27.md), as proposed.

Nothing here changes `../minicpm.py`. Integrating the decode step into it is a separate approval
after the study.

## Files

- [`integ_decode.py`](integ_decode.py): the study module, which the image runs.
  - `serve` runs the image's `server.py` with the study installed.
  - `memory` is the memory attribution stage.
  - It also holds the graph decoder, its loop and the arm switch. Its docstring says what the
    loop reproduces.
- [`prerun_check.py`](prerun_check.py): the validity rule, checked inside the exact image before
  the talker is stopped. Standard library only.
- [`integ_runner.py`](integ_runner.py): the client on Mac M4. `run` does the blocks, the audio and
  the context checks. `stt` transcribes the audio after the run.
- [`integ_analysis.py`](integ_analysis.py): CER, the summary, the verdict, the validity
  conditions and the markdown. Standard library only.
  - `spike-memory` decomposes the spike's memory figure.
- [`check_integ_results.py`](check_integ_results.py): checks an export. Standard library only.
- [`listening.py`](listening.py): the blind sheet and its key, and the scoring of a filled
  sheet.
- [`Dockerfile`](Dockerfile): the study image, `voice-talker:latest` plus build-essential plus
  three files.
- [`tests/`](tests): `python -m pytest -q -c tests/pytest.ini tests`.
  - `test_integ_decode.py` needs torch, transformers 4.51 and the model's remote code. It skips
    without them.
  - The rest need pytest only.
  - On Mac M4: `~/vuc-work.noindex/integ/venv/bin/python -m pytest -q -c tests/pytest.ini tests`.

## Where variant 2's memory went

### The spike's +0.85 GB, split into its parts

`integ_analysis.py spike-memory` splits the spike's extra peak (v2_warm − v0) into parts, from
the runs' own `memory` records. It uses the TTS config: 20 layers, 12 KV heads, head dim 64, 6562
codes, hidden 768.

| part                                                                 | 2026-11-27 rerun | 2026-11-26 run (no compiler, no graphs) |
| -------------------------------------------------------------------- | ---------------- | --------------------------------------- |
| StaticCache KV, 4096 positions (computed)                            | 251 658 240      | 251 658 240                             |
| materialized weight-normed head (computed)                           | 10 079 232       | 10 079 232                              |
| replayer buffers (4 × 512-byte blocks)                               | 2 048            | 2 048                                   |
| fragmentation: growth of reserved − allocated at the baseline        | **598 092 800**  | **598 092 800**                         |
| peak growth during the replays, v2 − v0 (compile, graph pool, eager) | −14 680 064      | −39 845 888                             |
| **sum = the spike's extra_peak_bytes**                               | **845 152 256**  | **819 986 432**                         |

The allocated part at the baseline is exactly the cache, the head and the buffers: 261 739 520
bytes in both runs, the first three rows. Tests check that the parts sum to the spike's figure
(`tests/test_integ_analysis.py`).

### Fragmentation: 0.60 GB, 71 % of the spike's figure

- **What it is.** At the baseline, after `empty_cache` and before any compile or graph, v2 held
  620 530 688 bytes reserved but not allocated. v0 held 22 437 888.
- **Not graphs or compile.** The run without a compiler shows exactly the same 598 092 800
  bytes, so neither the graphs nor the compile caused it.
- **Where it comes from.** The spike built its StaticCache after the talker's warm-up reply,
  while the allocator still cached that reply's large freed blocks.
  - Each layer's 6 MiB K and V tensor was best-fit into one of those blocks, splitting it.
  - `empty_cache` returns only whole free segments, so every segment that now held a KV tensor
    stayed reserved.
  - Source: the caching allocator,
    <https://pytorch.org/docs/stable/notes/cuda.html#memory-management>.
- **The cut.** `GraphDecoder` calls `gc.collect()` and `torch.cuda.empty_cache()` right before
  it allocates the cache, so the tensors take fresh segments. Expected saving: about 0.6 GB.
- **To be measured.** The memory stage measures both orders side by side: `spike_order` against
  `study_order` in `memory-attribution.json`.

### max_cache_len 4096 → 1024: 0.19 GB

- **What it costs now.** The spike sized the cache at the TTS config's max_position_embeddings, 4096.
- **What replies need.**
  - The spike's longest reply used 250 positions for 218 tokens (8.7 s).
  - The longest replies recorded so far are 9.79 s (context-limit run) and 8.71 s (the A/B).
  - 1024 positions hold about 35 s of speech, 3.5 times the longest.
- **What it saves.** 1024 positions are 62 914 560 bytes of KV instead of 251 658 240.
- **A longer reply** continues on the remote's eager path, with its KV in a DynamicCache. It is
  counted as an overflow in the reply's record and tested on the CPU. The bound costs speed,
  never correctness.

### What is left: about 0.1 GB, budget 150 MB

- **Expected install cost.**
  - KV: 40 tensors of 1.5 MiB, about 80 MiB of allocator segments.
  - The head: 10 MB.
  - The graph pool and compile: the rerun's replay growth with graphs against the first run's
    without them, about 25 MB.
  - In total, about 73 MB allocated and 110-120 MB reserved.
- **Budget.** The pre-registered budget is **150 000 000 bytes**. It is the larger of the
  allocated and reserved growth across `install`, both measured after `empty_cache`, in the
  serving process.
- **Graph pools.** A second CUDA graph pool would be another ~25 MB. It is avoided because
  `install` records the graph on the server's own model thread, the thread every reply runs on.

### The `/health` peak of 24.9 GB is not the talker's need

- **When it was set.** `/health` reports `peak_allocated` 24 891 090 944 since the talker
  restarted at 07:43Z. The container log shows no reply since then, only the load and the
  warm-up. So the load or the warm-up set that peak.
- **How close it is to the ceiling.**
  - The allocator's ceiling on GPU 0 is the device total (25 298 141 184, `cudaMemGetInfo`) minus
    what the process holds outside the allocator. That is 373 686 272 in the spike's v0 (total −
    free − reserved), so the ceiling is 24 924 454 912.
  - The peak is 33.4 MB below that ceiling. A real need landing that close to the ceiling by
    chance is unlikely.
- **Why cuDNN fits this.** `minicpm.py` sets `torch.backends.cudnn.benchmark = True`. In
  benchmark mode, PyTorch sizes cuDNN's trial workspaces by the free memory and skips a trial
  that does not fit, and the warm-up's token2wav convolutions are the first to run there. This
  is a hypothesis.
- **How the memory stage tests it.**
  - The first warm-up's peak against the second's: the second runs with the cuDNN choices
    cached.
  - The largest blocks live at the first warm-up's peak, with their Python frames.
- **The real limit.** It is the context the talker can hold:
  - On 2026-11-03, 4000 tokens of context (4824 KV tokens) answered 3 of 3 times.
  - 6000 tokens (6966 KV tokens) failed 1 of 3.
  - The KV between those two points is 2142 × 147 456 bytes (Qwen3-8B: 36 layers, 8 KV heads,
    head dim 128, bf16) = 316 MB.
  - That is headroom known to exist at the 4000-token limit. The 150 MB budget leaves about
    half of it.
- **What the study checks.** It runs the 4000-token context 3 times in the graph arm (a gate)
  and 6000 tokens 3 times (reported).

### What needs the GPU (measured steps of the study)

- the install's allocated and reserved growth: the budget;
- `spike_order` against `study_order`, which confirms the fragmentation cut;
- the two warm-up peaks and the attribution of the first, which confirm the cuDNN reading;
- the context checks.

## Running it (phase 2, by the driver, after the operator approves the bars)

Everything below runs from the worktree on Mac M4, with `~/vuc-work.noindex/gpu2-lock` held by the
driver (owner line `voice-campaign … driver holds`). `<sha>` is the commit that registers
`prereg.json`. Long commands go under `nohup … & disown`, with a log.

1. Copy the build context and build the study image. The talker keeps running.

   ```sh
   ssh gpu-server-002 'mkdir -p ~/vuc-integ/build ~/vuc-integ/work && printf eager > ~/vuc-integ/work/arm'
   scp PoC/voice-mode/talker/integ/{Dockerfile,integ_decode.py,prerun_check.py,prereg.json} \
     gpu-server-002:vuc-integ/build/
   ssh gpu-server-002 'cd ~/vuc-integ/build && docker build -t vuc-integ:2026-11-27 .'
   ```

2. Run the pre-run check inside the exact image. The talker is still running; the check needs no
   GPU. It must print `"ok": true` and exit 0. Otherwise stop here and report.

   ```sh
   ssh gpu-server-002 'docker run --rm --entrypoint python -v $HOME/voice-poc/hf:/hf:ro -e INTEG_IMAGE_LAYERS="$(docker image inspect -f '"'"'{{json .RootFS.Layers}}'"'"' vuc-integ:2026-11-27)" -e INTEG_BASE_ID="$(docker image inspect -f '"'"'{{.Id}}'"'"' voice-talker:latest)" -e INTEG_BASE_LAYERS="$(docker image inspect -f '"'"'{{json .RootFS.Layers}}'"'"' voice-talker:latest)" vuc-integ:2026-11-27 /integ/prerun_check.py; echo "exit $?"'
   ```

   `integ_runner.prerun_command()` builds the same line, and the runner runs it again before
   the first block.

   **Smoke check (optional, its own short window).** This verifies the graph decoder on the GPU
   before the full run's downtime. The talker is down for about 3 minutes: the load (about 55 s),
   the talker's warm-up, then install with its compile, graph recording and self-check. The
   check prints `smoke: OK` and exits 0, or `smoke: FAILED: …` and exits 1, and the talker
   restarts either way:

   ```sh
   ssh gpu-server-002 'docker stop voice-talker; docker run --rm --name vuc-integ-smoke --device nvidia.com/gpu=0 --cap-add SYS_NICE -e TALKER_NICE=-20 -e TALKER_PROFILE=1 --cpu-shares 8192 -e INTEG_OWNER="$(id -u):$(id -g)" -v $HOME/voice-poc/hf:/hf -v $HOME/vuc-integ/work:/integ/work vuc-integ:2026-11-27 smoke --work /integ/work; echo "smoke exit $?"; docker start voice-talker'
   ```

   Its records go to `~/vuc-integ/work/smoke-events.jsonl`.

3. Stop the talker, then run the memory stage, about 5 minutes.

   ```sh
   ssh gpu-server-002 'docker stop voice-talker'
   nohup ssh gpu-server-002 'docker run --rm --name vuc-integ-mem --device nvidia.com/gpu=0 --cap-add SYS_NICE -e TALKER_NICE=-20 -e TALKER_PROFILE=1 --cpu-shares 8192 -e INTEG_OWNER="$(id -u):$(id -g)" -v $HOME/voice-poc/hf:/hf -v $HOME/vuc-integ/work:/integ/work vuc-integ:2026-11-27 memory --work /integ/work' \
     > ~/vuc-work.noindex/integ/memory-stage.log 2>&1 & disown
   ```

4. Start the study server, on port 8779 so that no client of the real talker reaches it. Wait
   until its log says `listening on`. Its install (compile, graph recording, self-check) comes
   first.

   ```sh
   ssh gpu-server-002 'rm -f ~/vuc-integ/work/integ-events.jsonl && printf eager > ~/vuc-integ/work/arm && docker run -d --name vuc-integ --device nvidia.com/gpu=0 --cap-add SYS_NICE -e TALKER_NICE=-20 -e TALKER_PROFILE=1 --cpu-shares 8192 -e INTEG_OWNER="$(id -u):$(id -g)" -v $HOME/voice-poc/hf:/hf -v $HOME/vuc-integ/work:/integ/work -p 0.0.0.0:8779:8770 vuc-integ:2026-11-27 serve --work /integ/work -- --backend minicpm --host 0.0.0.0 --port 8770'
   ssh gpu-server-002 'docker logs vuc-integ 2>&1 | grep -E "listening on|Error|self-check" | tail -3'
   ```

5. Run the blocks and the context checks, about 15 minutes.

   ```sh
   nohup ~/vuc-work.noindex/integ/venv/bin/python PoC/voice-mode/talker/integ/integ_runner.py run \
     --prereg-commit <sha> --raw ~/vuc-work.noindex/integ/run/raw.json --audio ~/vuc-work.noindex/integ/run/audio \
     > ~/vuc-work.noindex/integ/run/run.log 2>&1 & disown
   ```

6. Stop the study server and give the talker back.

   ```sh
   ssh gpu-server-002 'docker stop vuc-integ && docker rm vuc-integ && docker start voice-talker'
   ```

   Wait for `/health` `status` ok on :8770. Then fix the ownership of the work directory: the
   server wrote its compile cache as root.

   ```sh
   ssh gpu-server-002 'docker run --rm --entrypoint chown -v $HOME/vuc-integ/work:/w vuc-integ:2026-11-27 -R "$(id -u):$(id -g)" /w'
   ```

7. Transcribe, export, check, and write the listening sheet. Then release the lock.

   ```sh
   ~/vuc-work.noindex/integ/venv/bin/python PoC/voice-mode/talker/integ/integ_runner.py stt \
     --raw ~/vuc-work.noindex/integ/run/raw.json --audio ~/vuc-work.noindex/integ/run/audio
   python3 PoC/voice-mode/talker/integ/integ_analysis.py export ~/vuc-work.noindex/integ/run/raw.json \
     --prereg-commit <sha> --out PoC/voice-mode/talker/integ/results/<date>-tts-decode-integ
   python3 PoC/voice-mode/talker/integ/check_integ_results.py \
     PoC/voice-mode/talker/integ/results/<date>-tts-decode-integ.json --audio ~/vuc-work.noindex/integ/run/audio
   python3 PoC/voice-mode/talker/integ/listening.py sheet --raw ~/vuc-work.noindex/integ/run/raw.json \
     --audio ~/vuc-work.noindex/integ/run/audio --out ~/vuc-work.noindex/integ/listening
   ```

   - **The listening check.** The operator gets `rating-sheet.md` and the `c*.wav` clips, never
     `key.json`. Once he returns the filled sheet, score it:
     `python3 PoC/voice-mode/talker/integ/listening.py score --sheet <filled> --key ~/vuc-work.noindex/integ/listening/key.json`.
   - **Size.** The run's audio is about 80 replies of 1-5 s at 48 kB/s, under 20 MB. It stays
     under `~/vuc-work.noindex/integ/run/` and is not committed.

Nothing is played aloud at any step.
