# Moshi (Kyutai, MLX): full-duplex speech-to-speech

Moshi is a single 7B speech-to-speech model. It hears you and talks at the
same time, so you get overlap, backchannels ("mm-hm", "yeah") and
interruptions in both directions, with no turn detector. It does **not** use
the shared `brain/`. It answers from its own small language model, which is
the point of including it: you can hear what natively full-duplex audio feels
like compared with the cascaded STT → brain → TTS pipelines (`pipecat/`,
`livekit/`, `rust-call-core/`).

Stack: `moshi_mlx` 0.3.0 (Kyutai's MLX port, latest on PyPI), `mlx` 0.26.5,
`rustymimi` 0.4.1 (Mimi audio codec, runs on the CPU), Python 3.12 from uv,
weights `kyutai/moshiko-mlx-q4` (male voice) or `kyutai/moshika-mlx-q4`
(female voice).

## Run it

```bash
cd PoC/voice-mode/moshi
./run.sh                         # first run downloads ~5.2 GB, then serves the UI
```

Open **<http://localhost:8998>**, click Connect and allow microphone access in
the browser. **Use headphones.** Moshi has no echo cancellation of its own,
so on speakers it hears itself and talks to itself. Stop it with Ctrl-C.

Other modes and settings:

```bash
MOSHI_VOICE=moshika ./run.sh     # female voice (another 5.2 GB download)
MOSHI_QUANT=8 ./run.sh           # 8-bit weights (8.2 GB, see below)
./run.sh file in.wav out.wav     # offline: feed a WAV, write Moshi's side to out.wav
./run.sh bench                   # is this machine fast enough for real time right now?
./run.sh setup                   # only create the venv and download the weights
```

The venv, uv's Python, and the Hugging Face cache are stored in
`~/.cache/agent-harbor/voice-poc/moshi/`.

### Why `-q 4`

| Weights | Download | Resident while serving   |
| ------- | -------- | ------------------------ |
| bf16    | 15.4 GB  | does not fit in 16 GiB   |
| q8      | 8.2 GB   | about 8.7 GB (estimated) |
| q4      | 4.8 GB   | about 5.3 GB (measured)  |

On a 16 GiB M1 Pro that also runs a browser, an IDE and agents, q8 leaves too
little headroom, and memory pressure makes each step slower. Each frame is
bandwidth-bound, so q4 is also the fastest option. Kyutai's own README uses
`-q 4` in its Mac examples. The cost is slightly lower audio and text quality, which
is hard to hear next to the model's own limits.

## What to listen for

- **Latency/overlap:** Kyutai quotes about 200 ms of practical latency.
  When it runs in real time, Moshi often starts replying almost immediately, and sometimes before you finish.
  Compare this with the end-of-turn pause in the cascaded prototypes.
- **Backchannels:** while you speak, it sometimes says "yeah" or "right".
  A cascaded pipeline cannot do this.
- **Interruptions:** talk over it. It usually stops or yields within a word
  or two. There is no explicit barge-in logic.
- **Content quality:** this is the weak side. It is a chatty 7B model from 2024. Expect shallow, sometimes confused answers that drift over long
  sessions.
- **Lag:** if the replies sound choppy or come later and later, the machine
  is not keeping up (see "Measured"). The UI shows the server lag.

## Measured (M1 Pro, 16 GiB, 2026-10-12)

Caveat: these numbers were taken while five other voice prototypes were
running benchmarks on the same machine (load average 10–30, 11 GB of swap
in use). The memory and startup figures are reliable. The real-time figures
are a pessimistic lower bound. Run `./run.sh bench` on a quiet machine before
judging.

| What                                                                   | Value                                                                                                                                 |
| ---------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| venv (uv sync, packages cached)                                        | 17 s, 167 MB (+70 MB Python)                                                                                                          |
| Weight download, q4 + Mimi + tokenizer + web UI                        | 5.2 GB, 3 min 39 s                                                                                                                    |
| Server startup, warm disk cache, to "listening"                        | 21 s (LM warm-up done at 9 s, Mimi warm-up the rest)                                                                                  |
| Memory while serving (phys footprint)                                  | LM process 4.8 GB, web/Mimi process 0.43 GB, parent 0.05 GB, about 5.3 GB in total                                                    |
| LM step, q4, GPU (`bench`)                                             | median 58 ms, p90 83 ms (budget 80 ms per frame)                                                                                      |
| Mimi encode / decode, CPU (`bench`)                                    | median 104 / 90 ms, p90 188 / 155 ms under load. **Over budget**: CPU contention was the bottleneck                                   |
| Headless WebSocket session (15 s of `say` audio streamed in real time) | coherent reply ("Hi, I'm doing great, how about you?"), but only about 0.5x real time under that load. The reply came about 11 s late |
| Offline `file` mode (1.6 s prompt + 12 s silence, 169 frames)          | 90 s wall clock, peak RSS 1.5 GB plus GPU buffers. Reply: "Hi, how is it going? I'm doing great. How about yourself? …"               |

The WebSocket test above opened `/api/chat` directly from a script, which
is the same path the browser uses. No human-judged browser session has been
run yet.

## Limitations

- English only. The model is small (7B) and from 2024, its knowledge is shallow, and it cannot
  call tools, agents or the shared brain. It cannot be steered by a system
  prompt either. Treat it as an interaction-feel demo, not as a candidate
  brain.
- One conversation per server run. Moshi's state is not reset when the
  browser reconnects. Restart `run.sh` for a fresh conversation. A run
  allows `MOSHI_STEPS` frames (default 7500, about 10 min); after that the
  model process stops.
- No echo cancellation, so use headphones.
- Real time needs the GPU (LM) **and** the CPU (Mimi codec) each to finish a
  frame in under 80 ms. Heavy CPU load from other processes breaks real time
  even when the GPU has room.
- Ctrl-C in the terminal stops all three processes. If the server is killed
  any other way, check for leftover `multiprocessing` children
  (`pgrep -fl voice-poc/moshi`).

## Newer Kyutai releases (checked 2026-10-12)

- `moshi_mlx` 0.3.0 (Aug 2025) is still the newest MLX package, and
  `moshiko/moshika-mlx-q4/q8` are the only ready-made MLX Moshi
  conversation weights.
- `kyutai/moshika-rl-seamless` and `kyutai/personaplex-rl-seamless`
  (June 2026, arXiv 2606.11167) are Moshi checkpoints fine-tuned with RL on
  Meta's Seamless Interaction data for better turn-taking. PersonaPlex is
  based on NVIDIA's persona/voice-prompted Moshi. Both are the most relevant
  upgrade for this comparison, but they ship only as gated (CC-BY-NC)
  PyTorch bf16 weights (15–17 GB) with no MLX build. Using them here would
  need an MLX conversion and q4 quantization first, which this PoC does not
  attempt.
- Kyutai's STT/TTS models ("Unmute", `stt-*-mlx`, `pocket-tts`) are
  cascade components, not full duplex. Hibiki is speech translation, and
  `moshika-vis` is a vision variant. None of them fit this slot better.
