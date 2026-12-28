# Talker: a speech-to-speech model behind the OpenAI Realtime subset

<!-- cspell:ignore resampler logits minicpm minicpmo vocoder dBFS stepaudio preroll Zofia hift topup cpushares vocodes vocoded prereg -->

The talker of [../conductor-design.md](../conductor-design.md): it hears the
user's audio, answers small talk at once, says "let me check" for real work,
speaks the brain's findings when they are inserted as text, reports the text
of everything it says (`response.audio_transcript.delta`) and streams PCM16
24 kHz audio (`response.audio.delta`). The conductor does turn detection and
sends `input_audio_buffer.commit` + `response.create`; `response.cancel`
stops a reply at once (barge-in).

Both deployments are true speech-to-speech models (audio in, interleaved
text + audio out, no separate STT/TTS), running the same `server.py`:

| Target                          | Model                                                                                                  | Why                                                                                                                                                                                                                                                                                                                                                                                                                  |
| ------------------------------- | ------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| local (M1 Pro)                  | **LFM2.5-Audio-1.5B**, 8-bit MLX (`mlx-community/LFM2.5-Audio-1.5B-8bit`, mlx-audio 0.6.0)             | 1.5 GB of weights, about 1.2 GB RSS; text system prompt, text turns and an interleaved text+audio reply (6 text tokens, then 12 × 80 ms audio frames), so the side channel comes free. English only, and limited at following instructions (see below).                                                                                                                                                              |
| gpu (GPU server 2, RTX 3090 #0) | **MiniCPM-o 4.5** (Qwen3-8B thinker + streaming CosyVoice2-style speech decoder), bf16, HF remote code | Best English conversational quality that fits one 24 GB card and streams: system prompt + voice reference, text turns, and a session KV cache that prefills each 1 s of user audio. It follows the "let me check" rule and speaks findings naturally. Qwen3-Omni-30B-A3B needs about 20 GB even at int4 and still has to run its talker and code2wav, too tight. Qwen2.5-Omni's transformers talker does not stream. |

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

GPU server 2 (container `voice-talker`, `--restart unless-stopped`, GPU 0
only, port 8770 on 0.0.0.0, models in `~/voice-poc/hf` on the host):

```sh
gpu/deploy.sh download  # once: weights into ~/voice-poc/hf (about 20 GB)
gpu/deploy.sh           # copy sources, build the image, (re)start, wait until ready
gpu/deploy.sh status | logs | stop
./run.sh test ws://gpu-server-002.home.arpa:8770/v1/realtime --whisper
```

URL: `ws://gpu-server-002.home.arpa:8770/v1/realtime` (NetBird:
`ws://100.83.55.181:8770/v1/realtime`). Any path works.

`./run.sh test` is a test, not only a demo: after the scenario
(`test_client.py`'s docstring) it checks that the server sent no error, that
every reply has audio and a transcript, that the injected finding is spoken
(it mentions the lint step), that the cancelled reply was still speaking when
cancelled, ended `cancelled` within 1 s and sent at most 0.25 s of audio after
the server received the cancel (its `cancel_received` timing event, below;
audio already in flight when the cancel arrived is reported but not
counted, and the conductor drops it), and that the follow-up answers the new
question. It exits 1 when
a check fails. Against `../conductor/fake_talker.py --hear none` (canned
replies) five of the checks fail, as they should.

Settings (environment; `gpu/deploy.sh` passes each one through when set, and
`GET /health` reports what the talker runs with):

- MiniCPM generation ("First audio" below): `TALKER_FLOW_STEPS` (token2wav
  flow-matching steps, default 5), `TALKER_TTS_CHUNK` (audio tokens the TTS
  hands to the token2wav loop at a time, default 1; the model's own is 25),
  `TALKER_FIRST_CHUNK` and `TALKER_WAV_CHUNK` (speech tokens in the first and
  in every later audio chunk, defaults 14 and 12, 40 ms each; the model's own
  is 25 for both), `TALKER_TTS_FP16` (default 0: fp16 breaks MiniCPM's
  prompt-cache setup), `TALKER_PROFILE=1` (per-reply time split, and the split
  up to the first chunk).
- Leading-silence trim ("Leading silence" below), every backend:
  `TALKER_TRIM_RMS` (default 100, int16 RMS; 0 disables the trim),
  `TALKER_TRIM_LOOKBACK` (default 0.06 s), `TALKER_TRIM_MAX` (default 2 s),
  also `--trim-rms`, `--trim-lookback`, `--trim-max`.
- The first delta after the trim ("The first delta after the trim" below),
  every backend: `TALKER_FIRST_DELTA_MIN` (seconds of audio the first audio
  delta carries at least, after the trim; default the backend's
  `first_chunk_secs`, 0.56 s for MiniCPM with the default first chunk of 14
  tokens, and off for LFM, which names no first chunk; 0 disables it), also
  `--first-delta-min`. `GET /health` reports the effective value as
  `settings.first_delta_min_secs` and where it came from as
  `settings.first_delta_min_source` (`first_chunk_secs`, `option` or `off`),
  and MiniCPM's smallest top-up chunk as `settings.min_topup_chunk`.
- `TALKER_NICE` (default -20 in the container), `TALKER_TURN_HINT` (LFM, see
  below; empty disables it), `TALKER_KEEP_WARM` (seconds, LFM, 0 disables
  it), `TALKER_PREFILL` (`incremental` or `commit`: the default of
  `session.x_prefill`, also `--prefill`).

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

### Extension: incremental prefill (`session.x_prefill`)

`session.update` takes `"x_prefill": "incremental"` (default) or `"commit"`,
echoed in `session.created/updated`. In `commit` mode the user's audio is
prefilled into the model only at `input_audio_buffer.commit`. In
`incremental` mode every complete 1 s chunk is prefilled on the model thread
while the user is still speaking (`is_last_chunk=False`), and the commit
only prefills the tail (`is_last_chunk=True`). The item keeps its full PCM
for conversation replay.

- MiniCPM-o: `streaming_prefill` keeps all its streaming state between
  calls (mel processor buffer, Whisper KV cache, LLM KV cache, chunk index),
  so spreading the calls over time makes the same calls as the old
  back-to-back loop. Checked on the GPU: the LLM KV cache after a 10.9 s
  utterance fed in 20 ms appends is identical (max abs diff 0.0) to the
  back-to-back prefill. Rollback and a mid-utterance swap to another
  connection are identical too. Chunks become final 10 ms (160 samples at
  16 kHz) after their end, so that the 24→16 kHz resampler sees real
  samples. Parking a connection now also saves the mel processor's state,
  which the old code missed.
- LFM2.5-Audio (MLX): its FastConformer audio encoder isn't streamable. Mel
  features are normalized per utterance, attention is bidirectional over the
  whole clip, and the convolutions aren't causal, so early pieces would get
  different embeddings. Nothing is prefilled before the commit. Prefilling
  the 4-token `<|im_start|>user` header early would save a few ms, but
  undoing it after a clear would need a deep copy of the LFM caches or a
  full replay. `incremental` behaves like `commit` there.
- `input_audio_buffer.clear` after chunks were prefilled restores the
  model's speculative snapshot taken before the first chunk (KV truncation,
  plus clones of the small state). If the text sliding window dropped rounds
  in between, the conversation is replayed instead.
- `response.create` while the user's audio is partly prefilled (not
  committed) rolls those chunks back. The reply is generated without that
  audio, as in commit mode, and the chunks are prefilled again afterwards.
- Jobs run one at a time on the model thread. Chunk jobs that arrive during
  a reply (barge-in) wait behind it, one job per utterance at a time, and
  each one catches up on all complete chunks. `session.items` is appended
  on the model thread, so its order is always the order the model saw. A
  replay after a change of instructions reproduces it.
- **Text items during the user's speech:** a `conversation.item.create` that
  arrives while the user's audio is partly prefilled waits. It goes into the
  conversation right after that audio item at the commit, or after the
  clear, or before a reply that a `response.create` asks for. MiniCPM has no
  mid-turn system role: a note spliced between audio chunks would land
  inside the user's sentence. The model now reads the whole utterance, then
  the note. In `commit` mode the note comes before the audio item, as
  before.

### Extension: text decoding (`session.x_text_decoding`)

`session.update` takes `"x_text_decoding": "sample"` (default) or
`"greedy"`, echoed in `session.created/updated`. It is per session: it
applies to that connection's next reply and to no other connection. Any
other value is an `error` event, and the update changes nothing (an
`x_prefill` in the same update is not applied either). `GET /health`
reports `"text_decoding": {"default": "sample", "supported": [...],
"sessions": {"sample": N, "greedy": M}}`, the open sessions per value.

- `sample` is the behaviour from before the setting existed: a session that
  never sets it calls the model with exactly the same arguments
  (`../latency/tests/test_talker_decoding.py` checks this).
- `greedy` picks the most likely text token at every step. MiniCPM-o:
  `streaming_generate(do_sample=False)`. Read in the remote code at the
  pinned revision (`modeling_minicpmo.py` `MiniCPMO.streaming_generate`,
  `utils.py`): `do_sample` reaches **only the text LLM**. It goes to
  `ChunkPrefillChunkGenerate.chunk_generate`, which then takes the
  highest-scoring token instead of top-k 100 / top-p 0.8 sampling. The forbidden tokens,
  repetition penalty 1.02, `length_penalty` 1.1 and temperature 0.7 are
  applied before the choice in both modes; the temperature cannot change
  which token scores highest. The speech tokens are drawn by
  `TTSStreamingGenerator.generate_with_buffer`, which never sees
  `do_sample`. It always draws them at random with
  `streaming_generate`'s separate `tts_sampling_params` (`TTSSamplingParams`:
  temperature 0.8, top-p 0.85, top-k 25, repetition penalty 1.05), which the
  talker does not pass in either mode. So `greedy` means greedy text and
  unchanged audio decoding. The speech still differs from a sampled reply's,
  because it is conditioned on different text tokens and their hidden
  states, and because the text loop no longer draws from the CUDA random
  generator the TTS draws from.
- LFM2.5-Audio (MLX) implements `sample` only. `greedy` is an `error` there,
  as is any value a backend does not list in its `text_decodings`.

### Extension: `x.talker.timing` events

Durations only (seconds, server clock): the conductor runs on another host.

```json
{
  "type": "x.talker.timing",
  "stage": "commit_prefill",
  "secs": 0.071,
  "audio_secs": 0.94,
  "chunks": 1,
  "model_secs": 0.04,
  "item_id": "item_…",
  "utterance_secs": 10.94,
  "prefill": "incremental"
}
```

| stage                       | secs is                                                      | extra fields                                                                                              |
| --------------------------- | ------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------- |
| `prefill_chunk`             | one chunk prefilled while the user speaks                    | `audio_secs`, `item_id`                                                                                   |
| `commit_prefill`            | commit received → item fully prefilled (includes queue wait) | `audio_secs` (prefilled after the commit), `chunks`, `model_secs`, `utterance_secs`, `prefill`, `item_id` |
| `queue_wait`                | a job waited for the model thread                            | `job` (`prefill_chunk`, `commit`, `text_item`, `clear`, `generate`), `item_id`                            |
| `response_wait_pending`     | the response waited for queued item prefills                 | `jobs`, `response_id`                                                                                     |
| `first_text`, `first_audio` | `response.create` → first transcript / audio delta           | `response_id`                                                                                             |
| `context_prefill`           | system prompt prefill at a (re)build                         | `tokens`                                                                                                  |
| `text_item_prefill`         | a text item prefilled                                        | `tokens`, `item_id`                                                                                       |
| `replay`                    | rebuilding a conversation's items after a reset              | `items`                                                                                                   |
| `rollback`                  | undoing a partly prefilled user turn                         | `item_id`                                                                                                 |
| `oom_recovery`              | GPU out of memory: parked model states dropped (`secs` 0)    | `dropped`                                                                                                 |
| `gpu_state_released`        | a job ran out of GPU memory: its conversation's state freed  | `job`, `allocated_before`, `allocated_after` (bytes, torch.cuda.memory_allocated)                         |
| `cancel_received`           | `response.create` → the server handled `response.cancel`     | `response_id`                                                                                             |
| `leading_silence_trimmed`   | seconds of leading silence dropped from the reply (onset.py) | `onset_secs` (where the first sound was, into the model's audio), `sound` (false: the reply was silent)   |

`cancel_received` is written in order with the reply's deltas: the server
sends no delta of that reply after it, and every delta the client received
between sending `response.cancel` and this event was already in flight
(MiniCPM-o sends each 1 s chunk as one delta, so one in-flight chunk is 1 s
of audio). Before it existed, a chunk sent a few milliseconds before the
cancel arrived could not be told from audio sent after it, and
`run.sh test` failed 1 run in 4 with "1.00 s of audio after the cancel"
(2026-11-02).

### Extension: the client count (`x_clients`, `x.talker.clients`, `GET /health`)

The model serves every connection one job at a time, so a second client
delays every stage of the first one's reply. A latency measurement needs to
know whether it had the talker to itself:

- `session.created` and `session.updated` carry `"x_clients": N`, the number
  of open connections including this one.
- Each open connection gets `{"type": "x.talker.clients", "clients": N}`
  whenever another client connects or leaves.
- `GET /health` on the same port (plain HTTP, answered before any WebSocket
  handshake, so it opens no session and does not touch the model) returns
  `{"status": "ok", "model": "minicpm-o-4.5", "clients": N, "started": …,
"sources": {…}, "settings": {…}, "gpu_memory": {…}, "conversations": {…},
"text_decoding": {…}}`:
  besides the client count, the deploy (when the server started, the sha256
  of its sources, first 12 digits) and the settings it runs with, so a
  measurement records which deploy it used (the latency bench keeps it with
  every run). `gpu_memory` is the CUDA caching allocator's `allocated`,
  `reserved` and `peak_allocated` bytes (null for a backend without one);
  `conversations` says whether the model holds a conversation's state
  (`held`) and how many are parked. `text_decoding` is described under
  "Extension: text decoding". Reading them does not touch the model.

The conductor records the most clients it saw (`meta.talker_clients_max` in
its report), and the latency bench rejects a run that was not alone
(`../latency/README.md`, "Measurement validity"). Probing the port with a
bare TCP connection instead logs a failed WebSocket handshake with a
traceback; use `/health`.

### Several connections on the shared GPU

Each connection parks its KV cache in VRAM while another one uses the model.
GPU 0 has about 1 GB to spare, and other clients (the conductor's tests)
connect several times a minute with long prompts. Three fixes:

- MiniCPM's `streaming_prefill` computed logits for every position: 2.6 GB
  for a long system prompt, and they were never used. Prefill now keeps the
  last position only (`logits_to_keep=1`).
- On CUDA OOM the server drops every parked model state and the current
  one, then retries the job once. Each conversation is rebuilt from its
  items (audio PCM kept) the next time it is used.
- A job that still runs out of memory releases its conversation's GPU state
  at once (`gpu_state_released`), and a client that leaves releases its
  own (see "GPU state after out of memory" below).
- A failed reset/replay in `_sync` used to leave `owner` pointing at the
  previous connection. That connection then generated from a half-reset
  model (one reply came out as "嗨嗨嗨…"). The owner is now cleared until
  the swap succeeds.

## Measured (2026-10-20)

`test_client.py`: small talk → work request → inserted `[brain] The CI
failed on the lint step in agent-harbor.` → long story cancelled 1 s into
its audio → follow-up. Times are from `input_audio_buffer.commit` (or
`response.create` for the inserted note). "Stalls" are gaps a player
started at the first delta would hit.

|                                            | first text               | first audio | stalls                    | cancel → `response.done` | memory                   |
| ------------------------------------------ | ------------------------ | ----------- | ------------------------- | ------------------------ | ------------------------ |
| gpu, before the fixes                      | 3–8 s                    | 3–8 s       | up to 8 per reply (4.7 s) | 1–10 s                   | 23.7 GB VRAM             |
| gpu, after (host load 20)                  | 0.7–2.1 s                | 0.7–2.1 s   | 0–1 (≤ 0.2 s)             | 0.01–0.06 s              | 22.9 GB VRAM, 2.3 GB RAM |
| local, memory-starved Mac, warm            | 0.13–0.46 s (2.4 s once) | 0.35–0.75 s | 0                         | 0.07 s                   | 1.2 GB RSS               |
| local, same, while the system paged it out | 2–21 s                   | 2–21 s      | up to 16 (1.9 s)          | 0.1–1.1 s                | 1.2 GB RSS               |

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

## Measured: incremental vs commit prefill (2026-11-02)

`test_client.py --bench 7` against GPU server 2 (MiniCPM-o 4.5, host load
5). Each utterance is macOS `say` speech, streamed in real time in 20 ms
appends. One connection per mode is used alternately, and each reply is
cancelled at its first audio. The table shows medians. "Prefill after
commit" is the server's `commit_prefill`, and "model" is the model's part
of it.

| utterance     | mode        | commit → first audio (client) | prefill after commit | model   |
| ------------- | ----------- | ----------------------------- | -------------------- | ------- |
| short, 1.3 s  | commit      | 0.84 s                        | 0.107 s              | 0.099 s |
|               | incremental | **0.71 s**                    | 0.052 s              | 0.047 s |
| medium, 3.7 s | commit      | 0.83 s                        | 0.194 s              | 0.175 s |
|               | incremental | **0.61 s**                    | 0.053 s              | 0.044 s |
| long, 10.9 s  | commit      | 1.04 s                        | 0.494 s              | 0.489 s |
|               | incremental | **0.63 s**                    | 0.068 s              | 0.044 s |

- A 1 s chunk costs about 40–45 ms on the 3090 (Whisper encoder plus LLM
  prefill). In commit mode all of it waited for the commit. In incremental
  mode only the tail chunk does, so the post-commit prefill stays flat at
  about 45 ms whatever the utterance length. The 10.9 s utterance gains
  0.42 s.
- What remains is MiniCPM producing its first 1 s of speech: about 0.55 s
  from `response.create` to the first audio. The remaining wait is
  generation, not prefill.
- The same pattern holds in a second run under heavier contention (model
  time 0.09 / 0.18 / 0.49 s vs 0.045 s flat). Its outliers, 0.9–7 s in both
  modes, are `queue_wait`: another client's replies, and two OOM recoveries
  that replayed the bench's 42-item conversations in about 5.7 s.
- `incremental` is the default (`TALKER_PREFILL=commit` restores the old
  behavior). The end-to-end scenario (`./run.sh test … --whisper`) gives the
  same quality of replies in both modes, and Whisper agrees with the side
  channel.
- Local LFM (Mac): not measured. The Mac sat at load average 17–190 the
  whole time, and one prefill took 90 s. Functionally both modes work, and
  for LFM they are the same by design (see above).

## Leading silence (VMP-M3, 2026-11-02)

Every MiniCPM-o reply started with about 0.3 s of silence: 30 replies on
GPU server 2 had 0.26–0.56 s (median 0.32 s) before their first 20 ms
window above RMS 300, the conductor's "audible". It is made in two places.
The token2wav vocoder pads the first chunk with 160 ms of digital zeros
(`stepaudio2/token2wav.py`, `Token2wav.stream`). `streaming_generate` puts
three silence tokens (40 ms each) before the speech tokens, and they come
out as a noise floor. Speech then starts at 0.26–0.31 s.

The server now drops it before sending (`onset.py`, `LeadingSilenceTrimmer`,
applied in `Talker.generate` to every backend). It is an energy onset
detector: a 10 ms window moves over the reply in 2.5 ms steps, and the first
window whose RMS reaches 100 (−50 dBFS) is the onset. The reply is sent from
60 ms before it. A chunk that is still silent is held back, keeping only
those 60 ms. The chunk with the first sound is sent as soon as the model
yields it: at a chunk's end the windows shrink, down to 2.5 ms, so sound in
its last milliseconds is found in that chunk. After 2 s without a sound
(`TALKER_TRIM_MAX`) trimming stops, so a reply spoken too quietly loses at
most that. A reply that never makes a sound sends no audio. The talker
reports what it dropped in an `x.talker.timing` `leading_silence_trimmed`
event.

The parameters, measured on 30 real replies (`../latency/first_audio.py`,
the untrimmed VMP-M2 deploy):

- in the silence tokens' stretch (0.16–0.26 s) the 10 ms RMS peaked at 21–84,
  so 100 is above the floor. Every onset reached 100 at 0.26–0.31 s.
- soft onsets ramp up slowly. The "s" of "Sure" stays between 100 and 300 for
  about 0.1 s. In macOS `say` speech the "h" of "hello" and the fricatives
  of "fine" and "thanks" take 10–40 ms from their first sample to reach 100.
  The 60 ms lookback keeps that ramp with room to spare.
- trimming the 30 replies offline dropped 0.20–0.25 s (median 0.215) and left
  0.06–0.34 s (median 0.08) before the first window above 300, the soft
  start of the first sound. voice-stt heard the reply's own first word
  (its side-channel text) in all 50 replies tried after trimming (30 at 5 flow
  steps, 20 at 3), against 49 of 50 untrimmed (it missed one "Hello"), and in
  all 50 again with 0.3 s of zeros put back in front: no speech was dropped.
  In live replies on the chosen deploy the first sound starts 0.0625–0.0675 s
  into the first audio delta, in every reply (`preroll` in the sweep below).
  In a few replies of other settings it starts as early as 0.02 s: a brief
  sound inside the 60 ms kept before the onset, too short to lift a 10 ms
  window to 100 (the first 10 ms window at 100 was still at 0.057–0.059 s).

Tests (`../latency/tests/test_talker_trim.py`, fixtures in
`../latency/tests/fixtures/`: the first 0.5 s of two real replies and four
`say` words): the leading silence of real replies is trimmed, and only
silence is dropped. "hello", "sure", "fine" and "thanks" spliced after a
real silence prefix keep every sample, and a careless detector (threshold
300, no lookback) clips each of them. A silent chunk is held, not sent,
and a silent reply sends nothing. The chunk with the first sound is sent
when the model yields it, wherever the sound starts in it. Through the real
server, the first audio delta is on the wire while the model is still busy
with the next chunk.

On Mac mini M1, the operator's desktop, under its everyday load (everyday-use
figures, not comparable in absolute terms with the Mac M4 VMP-M2 baseline;
2026-11-06), 180 bench runs on this talker against 200 on the VMP-M2
talker, alternated repeat by repeat: the leading silence the conductor
measures fell from a median 0.31 s to 0.15 s over 36 cases (shorter in 35),
and end of speech → first audible reply from 1.78 to 1.45 s.
[../latency/results/2026-11-05-m1-mini-gpu-server-002-m3.md](../latency/results/2026-11-05-m1-mini-gpu-server-002-m3.md),
and ../latency/README.md "Talker reply on Mac mini M1 (VMP-M3)".

## The first delta after the trim (VUC, 2026-11-26)

The trim shortened the first audio delta. MiniCPM's first chunk is 14
speech tokens, 0.56 s (`first_chunk_secs`), but the trim takes its leading
0.20–0.25 s, so the first delta carried only 0.32–0.36 s. The second chunk
then had about 0.34 s to arrive before a player that starts at the first
delta ran dry. Under CI load it often did not: in the CPU-weight A/B of
2026-11-26, all 4 of arm B's stalls and 13 of arm A's 15 fell at the first
or second chunk boundary
([../latency/results/2026-11-26-gpu2-talker-cpushares-ab.md](../latency/results/2026-11-26-gpu2-talker-cpushares-ab.md)).
The operator's decision (2026-11-26): keep the zero-stall bar, and make the
first delta carry at least 0.5 s of sound.

The trimmed silence now counts toward the first chunk, instead of a longer
first chunk for every reply:

- **The server holds the first delta** until it carries at least
  `first_delta_min_secs` of audio after the trim (`onset.py`,
  `FirstDeltaBuffer`, applied in `Talker.generate` after the trimmer). By
  default that is the backend's own `first_chunk_secs`, so the first delta
  is as long after the trim as the setting says it is before: 0.56 s,
  including the 0.06 s kept before the onset. A reply shorter than that is
  sent whole when it ends. Later chunks are sent as they come. An
  `x.talker.timing` `first_delta_audio` event gives the first delta's length
  (`secs`), the minimum (`min_secs`) and how many model chunks it holds
  (`chunks`).
- **MiniCPM makes a short top-up chunk** while the server is still holding
  the first delta (`minicpm.py`, `ChunkSchedule`). The server tells the
  backend how much audio is missing (`first_delta_missing`). The next
  token2wav chunk is then ceil(missing × 25) tokens, at least 5 and at most
  the later chunk's 12, instead of a whole 12-token chunk. 5 is the smallest
  chunk the model's own duplex streaming code vocodes. After the usual trim
  the top-up is 6 tokens, so the first delta is 20 tokens less the trim:
  about 0.59 s. Each chunk's size is fixed when the token2wav loop first asks
  for it. The loop asks again after the server has consumed the chunk, and a
  size read afresh then would skip tokens.
- **The first chunk itself is unchanged** (`TALKER_FIRST_CHUNK`, 14). The
  trim takes a different amount from each reply, and the amount is known
  only once the first chunk is vocoded.

**The expected cost** is the top-up: about 6 TTS steps (10.7 ms each at the
A/B's arm-B median, 16.8 ms in arm A) and one more token2wav call (0.08 s
for the first chunk in arm B). That puts about 0.15 s (0.10–0.20 s) on the
first audio, against the 0.21 s of waiting for a whole 12-token second
chunk. In return the second chunk has about 0.59 s to arrive instead of
0.34 s. The re-run of the A/B measures both
(`../latency/talker_first_delta_ab_prereg.json`).

`TALKER_PROFILE`'s "first chunk" split still ends at the first token2wav
call, so with the top-up it covers only the first of the first delta's two
chunks.

Tests (`../latency/tests/test_talker_first_delta.py`): through the real
server, `MiniCpmTalker.generate` and the `chunked_generate` patch, on a fake
model whose token2wav loop is the remote code's and whose vocoder cuts a
real MiniCPM reply start into chunks. The trim leaves the 14-token first
chunk 0.35 s long. The first delta is the 14-token chunk and a 6-token
top-up, 0.59 s, with every sample from just before the first sound sent
once, in order. It goes out before the next chunk is made. GET /health
reports the minimum. Negative controls: with `--first-delta-min 0` the
first delta is the 0.35 s chunk, and a schedule that re-reads a chunk's size
after it was yielded loses speech. A backend that cannot size its chunks is
passed nothing extra. It keeps sending each chunk as it comes, unless
`--first-delta-min` is set.

## First audio (VMP-M3, 2026-11-02)

Where the time from `response.create` to the first audio goes, with the model's
own settings (`TALKER_PROFILE=1`, CUDA-synchronised, 20 replies):

- the LLM generates its first text chunk, 11 tokens: 0.29–0.32 s (0.19 s when
  the reply is shorter than a chunk);
- the TTS generates 25 audio tokens, about 10 ms each: 0.24–0.27 s;
- token2wav (flow matching, 5 steps, and the HiFT vocoder) turns them into the
  first 1 s chunk: 0.07–0.09 s.

`streaming_generate` sends nothing until it has a whole 1 s chunk. Its
token2wav loop makes chunks of 25 speech tokens (`CHUNK_SIZE`, a constant
in the model's code), and the TTS hands it tokens in batches of
`audio_token_chunk_size` (25). The backend now sets both: the TTS chunk is
a parameter, and the chunk sizes are set by recompiling
`streaming_generate` from its own source with that constant routed through
`TALKER_FIRST_CHUNK` / `TALKER_WAV_CHUNK` (`minicpm.chunked_generate`; it
refuses to start if the source no longer matches).

That patch is written against one model revision, so the backend runs only
that one: `snapshot_download` fetches `MODEL_REVISION`
(`d59117d19ddb8a28a62f1b5f4e3b34ac48d510a4`, the snapshot cached on
GPU server 2; `gpu/deploy.sh download` pins it too), and
`chunked_generate` refuses to patch unless the loaded
`modeling_minicpmo.py` has that revision's sha256 (`MODELING_SHA256`,
`check_source`). The three edits alone are exact-count checks on single
lines; a new revision that kept them but changed the loop around them would
otherwise run unnoticed. To move to a new revision, re-read its
`streaming_generate` against the edits, then update both constants
(`../latency/tests/test_minicpm_pin.py`).

The sweep, one deploy per setting, 20 or 30 replies each with the same
prompts (`../latency/first_audio.py`; every result, with its deploy, its
settings and the load of both hosts, in
[`../latency/results/2026-11-02-gpu-server-002-first-audio-sweep.json`](../latency/results/2026-11-02-gpu-server-002-first-audio-sweep.json)).
The first five rows ran while Mac M4's load average was 27–42, and the next
three at 5.7–9.3; the client received the first delta 4–20 ms after the talker
sent it at every load, so Mac M4's load did not move these numbers.
Medians in seconds from `response.create`. "First audible" is the first 20 ms
window above RMS 300. "2nd chunk late" is the worst arrival of the second
chunk after the first had played (positive: a stall). WER is voice-stt's
transcript of the reply audio against the talker's own text:

| flow steps | TTS chunk | first / later chunk (tokens) | trim | first audio | first audible | leading silence | stalls (s) | 2nd chunk late (max) | WER mean |
| ---------- | --------- | ---------------------------- | ---- | ----------- | ------------- | --------------- | ---------- | -------------------- | -------- |
| 5          | 25        | 25 / 25 (model)              | off  | 0.66        | 1.01          | 0.32            | 0          | −0.32                | 0.011    |
| 5          | 25        | 25 / 25                      | on   | 0.67        | 0.76          | 0.08            | 0          | −0.15                | 0.008    |
| 3          | 25        | 25 / 25                      | on   | 0.65        | 0.74          | 0.08            | 1 (0.03)   | +0.03                | 0.035    |
| 3          | 25        | 25 / 25                      | off  | 0.65        | 1.00          | 0.37            | 0          | −0.39                | 0.010    |
| 10         | 25        | 25 / 25                      | on   | 0.72        | 0.85          | 0.18            | 0          | −0.21                | 0.006    |
| 5          | 10        | 25 / 25                      | on   | 0.65        | 0.74          | 0.08            | 0          | −0.04                | 0.037    |
| 5          | 1         | 25 / 25                      | on   | 0.66        | 0.76          | 0.06            | 0          | −0.02                | 0.001    |
| 5          | 25        | 12 / 25                      | on   | 0.67        | 0.82          | 0.08            | 18 (2.98)  | +0.45                | 0.048    |
| 5          | 1         | 12 / 25                      | on   | 0.53        | 0.61          | 0.09            | 18 (1.83)  | +0.23                | 0.006    |
| 5          | 1         | 16 / 25                      | on   | 0.48        | 0.63          | 0.11            | 4 (0.18)   | +0.06                | 0.000    |
| 5          | 1         | 8 / 12                       | on   | 0.50        | 0.60          | 0.08            | 20 (2.07)  | +0.17                | 0.019    |
| 5          | 1         | 8 / 8                        | on   | 0.49        | 0.59          | 0.10            | 19 (1.33)  | +0.13                | 0.029    |
| 5          | 1         | 12 / 12                      | on   | 0.53        | 0.62          | 0.11            | 0          | −0.06                | 0.006    |
| 5          | 1         | 12 / 12 (30 replies)         | on   | 0.53        | 0.64          | 0.09            | 1 (0.13)   | +0.13                | 0.000    |
| 5          | 1         | 14 / 12 (30 replies)         | on   | 0.56        | 0.65          | 0.08            | 0          | −0.07                | 0.017    |
| **5**      | **1**     | **14 / 12** (30, final)      | on   | **0.50**    | **0.61**      | **0.08**        | **0**      | **−0.07**            | 0.000    |

- **The leading-silence trim is the biggest gain**: first audible 1.01 → 0.76 s
  at the same settings, a quarter of a second off every reply.
- **Flow steps** only change token2wav's 0.07 s. 3 steps saved 0.02 s and
  garbled more words ("Sure" heard as "Err", "Sofia" as "Zofia"), 10 cost
  0.05 s. 5 stays.
- **The TTS chunk alone** changes nothing: the token2wav loop still waits for
  25 tokens. **A shorter first chunk alone** changes nothing either, because
  the TTS still hands over 25 tokens at once, and it stalls. Together (TTS
  chunk 1) a first chunk of 12–16 tokens saves 0.1–0.15 s of TTS time.
- **The later chunks must be short too.** After the trim a 12-token first
  chunk holds about 0.27 s of audio. A 25-token second chunk needs about
  0.33 s to make, so it arrives after the first has played, and nearly every
  reply stalls. With 12-token later chunks it arrives in time. 8-token first
  chunks are too short whatever follows.
- **Chosen: TTS chunk 1, first chunk 14, later chunks 12, flow steps 5.** A
  12-token first chunk was 0.02 s faster but stalled once in 30 replies (its
  second chunk 0.13 s late). With 14 the second chunk came at least 0.07 s
  early in all 60 replies. The two 30-reply runs of the chosen setting
  differ by 0.06 s (0.56 and 0.50): treat differences below that as noise.
  The first audible audio is 0.61–0.65 s after `response.create`, against
  1.01 s before VMP-M3, with WER unchanged (0.00–0.02). In the end-to-end
  scenario (`./run.sh test`, 3 runs) every check passed, with no stalls and no
  audio after a cancel.
- **What remains** is the LLM's first text chunk (0.3 s, 11 tokens:
  `generate_chunk_size`, another constant in the model's code). It is the
  next lever. It also changes how the TTS is conditioned, so it needs its own
  quality check and is not changed here.

## GPU state after out of memory (VMP-M6a, 2026-11-03)

The defect: after a reply failed with CUDA OOM (VMP-M2's 8000-token
context), the talker kept that conversation's GPU memory once its client had
left, and the next conversation ran out of memory itself, recovered and
replayed (`oom_recovery`, `replay`) before it answered: 15 VMP-M2 bench runs.
Reproduced on the old deploy on 2026-11-03 (04:35Z): an 8000-token session
failed with "Tried to allocate 214.00 MiB … 106.25 MiB is free", and the
next normal session showed `oom_recovery`, `context_prefill` and `replay`.

What held the memory:

- The failed job's exception. Its traceback keeps every frame the OOM
  unwound through, and the model's forward pass had the half-built KV cache
  and its activations in those frames' locals. The exception lives on in
  reference cycles (the futures that carried it to the event loop, the
  failed reply's coroutine frame, whose `pending` list holds the failed
  prefill's task), which only a full garbage collection frees, and in this
  process (torch, transformers) full collections are rare. The next
  session's own OOM triggered one (`_recover_oom` → `free_memory` →
  `gc.collect()`), which is why it then recovered. The stub test
  (`latency/tests/test_talker_oom.py`) shows the same thing: the pinned
  memory survives the client and is freed only by `gc.collect()`.
- The model's conversation state: the last conversation's LLM and Whisper
  KV caches stayed in the model until the next session reset it.
- The last reply's token2wav streaming state
  (`tts.audio_tokenizer.stream_cache`, `hift_cache_dict`): about 804 MiB
  after some replies, and what decided whether an 8000-token prefill fits
  (with it absent, an 8000-token session answered on the first fix's
  deploy; with it present, the next one ran out of memory).

The fix (`server.py`, `minicpm.py`):

- `drop_frames()`: a failed job clears its traceback's finished frames
  (`traceback.clear_frames`) before the exception leaves the model thread,
  and `_recover_oom` does the same before it frees memory for the retry.
- `Talker.job`: a job that still runs out of memory releases its
  conversation (`_release`: the model's state via `MiniCpmTalker.release()`,
  its parked state, its rollback snapshot), collects garbage and empties the
  allocator's cache (`free_memory`), and reports `gpu_state_released` with
  the allocated bytes before and after, before the failed reply's
  `response.done`.
- `Talker.forget`: a client that leaves releases its conversation the same
  way. After a normal session the allocator's cache is kept (no
  `free_memory`), so the next session starts as it did before: it resets the
  model either way, and the token2wav streaming state is cloned afresh from
  the voice's prompt cache before every reply's first audio chunk.
- `MiniCpmTalker.release()`: `reset_session(reset_token2wav_cache=False)`
  (what `reset()` already did), the speculative snapshot, and the token2wav
  streaming state. The warm state (weights, the voice's token2wav prompt
  cache) stays. Warm-up ends with a release, so idle always means "no
  conversation in the model".
- `GET /health` reports `gpu_memory` and `conversations`.

Measured on GPU server 2 (deploy 2026-11-03T04:44:32Z): idle allocated
21 923 878 912 bytes (20 908 MiB) after start, after every one of 15
context-limit trials' sessions and after every follow-up, exactly;
before the fix it moved by about 804 MiB between sessions. After each OOM
the talker released 1.0-1.3 GB (`allocated_before` 22.98-23.29 GB →
`allocated_after` 21.92 GB) in 0.14-0.18 s, and every follow-up session
answered with no `oom_recovery` or `replay`. Context limit:
[latency/results/2026-11-03-gpu-server-002-context-limit.md](../latency/results/2026-11-03-gpu-server-002-context-limit.md)
(and `../latency/README.md`, "Context limit").

## Known limits

- **gpu speed depends on the host's CPU load.** At load average 50+ the reply
  falls back to about 1.5× real time and playback stalls. Fix: reserve cores,
  or a CUDA-graph or vLLM-Omni serving path.
- **gpu VRAM**: about 23 GB of GPU 0's 24 GB. Parked conversations live in
  VRAM; under memory pressure they are dropped and replayed (see above).
- **Context limit** (VMP-M6a): up to about 4000 tokens of screen context
  (4824 KV tokens with the instructions and the voice prompt) the talker
  answered every time; at 6000 (6966) and 8000 (9116) the prefill fits but
  a reply longer than about 1.75 s can run out of memory when the token2wav
  flow cache is truncated (an 804 MiB copy), 1 of 3 and 2 of 3 replies. The
  failure is clean: the conversation is released and the next one is not
  affected.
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
- MiniCPM's first text chunk (11 LLM tokens, about 0.3 s) comes before any
  audio, so time to first audio can't drop much below about 0.45–0.5 s after
  `response.create` with the current settings ("First audio" above).
