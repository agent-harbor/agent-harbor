# Talker: a speech-to-speech model behind the OpenAI Realtime subset

The talker of [../conductor-design.md](../conductor-design.md): it hears the
user's audio, answers small talk at once, says "let me check" for real work,
speaks the brain's findings when they are inserted as text, reports the text
of everything it says (`response.audio_transcript.delta`) and streams PCM16
24 kHz audio (`response.audio.delta`). The conductor does turn detection and
sends `input_audio_buffer.commit` + `response.create`; `response.cancel`
stops a reply at once (barge-in).

Both deployments are true speech-to-speech models (audio in, interleaved
text + audio out, no separate STT/TTS), running the same `server.py`:

| Target | Model | Why |
| --- | --- | --- |
| local (M1 Pro) | **LFM2.5-Audio-1.5B**, 8-bit MLX (`mlx-community/LFM2.5-Audio-1.5B-8bit`, mlx-audio 0.6.0) | 1.5 GB of weights, about 1.2 GB RSS; text system prompt, text turns and an interleaved text+audio reply (6 text tokens, then 12 × 80 ms audio frames), so the side channel comes free. English only, and limited at following instructions (see below). |
| gpu (gpu-server-002, RTX 3090 #0) | **MiniCPM-o 4.5** (Qwen3-8B thinker + streaming CosyVoice2-style speech decoder), bf16, HF remote code | Best English conversational quality that fits one 24 GB card and streams: system prompt + voice reference, text turns, and a session KV cache that prefills each 1 s of user audio. It follows the "let me check" rule and speaks findings naturally. Qwen3-Omni-30B-A3B needs about 20 GB even at int4 and still has to run its talker and code2wav, too tight. Qwen2.5-Omni's transformers talker does not stream. |

Other candidates checked (October 2026): Moshi and PersonaPlex can't take
text inserted mid-conversation; Kimi-Audio, GLM-4-Voice and Step-Audio 2 mini
are older and weaker in English. LFM2.5-Audio is the only one small enough
for the Mac that does real interleaved speech-to-speech.

## Run

Local (Mac):

```sh
./run.sh setup          # venv + model under ~/.cache/agent-harbor/voice-poc/talker/
./run.sh                # ws://127.0.0.1:8770/v1/realtime  (--port N, --host 0.0.0.0)
./run.sh test           # silent end-to-end check against it (add --whisper)
```

gpu-server-002 (container `voice-talker`, `--restart unless-stopped`, GPU 0
only, port 8770 on 0.0.0.0, models in `~/voice-poc/hf` on the host):

```sh
gpu/deploy.sh download  # once: weights into ~/voice-poc/hf (about 20 GB)
gpu/deploy.sh           # copy sources, build the image, (re)start, wait until ready
gpu/deploy.sh status | logs | stop
./run.sh test ws://gpu-server-002.local:8770/v1/realtime --whisper
```

URL: `ws://gpu-server-002.local:8770/v1/realtime` (NetBird:
`ws://100.83.55.181:8770/v1/realtime`). Any path works.

Settings (environment): `TALKER_FLOW_STEPS` (MiniCPM token2wav flow steps,
default 5), `TALKER_TTS_FP16` (default 0: fp16 breaks MiniCPM's prompt-cache
setup), `TALKER_PROFILE=1` (per-reply time split), `TALKER_NICE` (default -20
in the container), `TALKER_TURN_HINT` (LFM, see below; empty disables it),
`TALKER_KEEP_WARM` (seconds, LFM, 0 disables it).

## Protocol notes

- Implements the subset in the design doc, plus the usual framing events
  (`response.output_item.added/done`, `response.content_part.added/done`,
  `input_audio_buffer.cleared`). `turn_detection` is ignored (always null).
- `conversation.item.create` takes `user`, `system` or `assistant` messages
  with `input_text`. `response.create` with `response.instructions` adds
  them as a system note.
- Each connection is its own conversation. The model serves one request at a
  time, and switching connections swaps their KV caches in and out.
- After a cancel, the reply's text so far stays in the conversation as the
  assistant's turn, and the next user turn closes it.

## Measured (2026-10-20)

`test_client.py`: small talk → work request → inserted `[brain] The CI
failed on the lint step in agent-harbor.` → long story cancelled 1 s into
its audio → follow-up. Times are from `input_audio_buffer.commit` (or
`response.create` for the inserted note). "Stalls" are gaps a player
started at the first delta would hit.

| | first text | first audio | stalls | cancel → `response.done` | memory |
| --- | --- | --- | --- | --- | --- |
| gpu, before the fixes | 3–8 s | 3–8 s | up to 8 per reply (4.7 s) | 1–10 s | 23.7 GB VRAM |
| gpu, after (host load 20) | 0.7–2.1 s | 0.7–2.1 s | 0–1 (≤ 0.2 s) | 0.01–0.06 s | 22.9 GB VRAM, 2.3 GB RAM |
| local, memory-starved Mac, warm | 0.13–0.46 s (2.4 s once) | 0.35–0.75 s | 0 | 0.07 s | 1.2 GB RSS |
| local, same, while the system paged it out | 2–21 s | 2–21 s | up to 16 (1.9 s) | 0.1–1.1 s | 1.2 GB RSS |

Whisper transcripts of the reply WAVs match the side channel on gpu. On
local they are close, with a few mangled words ("doing little", "Monthly
know"), so LFM's audio is a little less clear.

Conductor end to end (`../conductor/run.sh --test`, gpu talker, gpu STT):
talker first audio 1.2–1.4 s after end of speech, barge-in stopped 201 ms
after the user began speaking, no playback stalls, no leftovers after a
cancel. Before the fixes: 2.3–2.6 s, and 13–14 stalls (≈ 10 s) per long
reply.

What fixed the gpu streaming: TF32 for the fp32 token2wav flow/vocoder,
5 flow steps instead of 10, and nice -20 (the host runs CI and nix builds at
load average 40–100, and HF's Python decoding loop is CPU/launch-bound).
What fixed cancel: a forward pre-hook on the LLM and the speech decoder
raises as soon as cancel is set. Before, the generator only yielded once per
second of audio. The leaked "…you? How's your day going?" came from the old
replace-the-previous-connection logic and is gone.

## Known limits

- **gpu speed depends on the host's CPU load.** At load average 50+ the reply
  falls back to about 1.5× real time and playback stalls. Fix: reserve cores,
  or a CUDA-graph or vLLM-Omni serving path.
- **gpu VRAM**: about 23 GB of GPU 0's 24 GB.
- **LFM2.5-Audio follows rules poorly.** With only the system prompt it
  explains how to check CI instead of saying "let me check". A short hint
  appended to every user audio turn (`DEFAULT_TURN_HINT` in `lfm_mlx.py`)
  fixes this (measured), at the cost of persona rules living in the server.
  It sometimes adds "Let me know if you'd like…" tails.
- **Local memory**: on this Mac (swap full, the user's other work) the
  model's pages get evicted between turns. The idle keep-warm pass helps only
  while some memory is free. Measure again on an idle machine.
- MiniCPM-o has no mid-conversation system turn: inserted `system` text goes
  into the user turn as "(System note: …)". Its voice is the bundled English
  reference (`--voice-ref` changes it).
- MiniCPM's first chunk is about 1 s of audio, so time to first audio can't
  drop much below about 0.7 s.
