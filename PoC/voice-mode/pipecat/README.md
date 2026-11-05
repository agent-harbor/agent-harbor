# Pipecat voice prototype

A local voice conversation built on [Pipecat](https://github.com/pipecat-ai/pipecat)
1.12.0: the Mac's microphone and speakers through PortAudio
(`LocalAudioTransport`), Silero VAD, Pipecat's Smart Turn v3.2 end-of-turn
model (CPU, ONNX) deciding when you have finished talking, MLX Whisper for
speech recognition on the Apple GPU, the shared brain
(`http://127.0.0.1:8787/v1`, see `../README.md`) as a streaming
OpenAI-compatible LLM, and Kyutai's Pocket TTS (or Kokoro) speaking the reply
sentence by sentence. Talking over the bot interrupts it (barge-in). Nothing
leaves the machine except the brain request.

## Running

```sh
./run.sh                          # talk to the brain at $BRAIN_URL (default http://127.0.0.1:8787/v1)
./run.sh --fake-brain             # canned replies from fake_brain.py instead (no brain needed)
./run.sh --input-device 2 --output-device 3   # pick devices; ./run.sh --list-devices shows them
./run.sh --tts kokoro             # Kokoro-82M instead of Pocket TTS
./run.sh --stt turbo              # whisper-large-v3-turbo instead of whisper-small (more accurate, slower)
./run.sh --half-duplex            # ignore the mic while the bot talks (speakers without headphones)
./run.sh --help-bot               # all bot.py options
./run.sh setup                    # only install and download the models
```

`./run.sh setup` (or the first run) downloads about 1 GB of models (Whisper
small, Pocket TTS, Kokoro) into `~/.cache/agent-harbor/voice-poc/pipecat/`, which also holds the
venv (on the dev shell's Python 3.12). `run.sh` enters `../flake.nix`'s shell
through `../dev-shell.sh`, builds PyAudio against Nix's PortAudio (and keeps
that PortAudio alive with a GC root), and needs nothing else installed.

**Use headphones.** `LocalAudioTransport` has no echo cancellation, so with the
MacBook speakers the bot hears itself and interrupts its own reply. Without
headphones, use `--half-duplex` (no barge-in then). Note that the system
default devices may be a webcam mic or a monitor; check `--list-devices`.

macOS asks for microphone access for your terminal app the first time; if it
was denied earlier, enable it under System Settings > Privacy & Security >
Microphone and restart the terminal.

### Silent test mode

```sh
./run.sh --fake-brain --test      # or without --fake-brain to use the real brain
./run.sh [--fake-brain] --file a.wav [--file b.wav ...] [--out reply.wav] [--barge-in-after 1.5]
```

`--file` replaces the microphone with WAV files fed in real time (one per user
turn, the next one after the bot finishes, or `--barge-in-after` seconds after
it starts talking) and the speakers with a WAV file, through the same pipeline
(VAD, Smart Turn, STT, LLM, TTS, interruption handling). Nothing is played.
Each answered turn prints milliseconds from the end of speech to the
transcript, the end-of-turn decision, the first LLM token, the first TTS audio
and the bot starting to speak; the run ends with peak RSS, MLX peak memory and
CPU time. `--test` generates its inputs with `say -v Samantha -o ...` (written to
files only) and runs two scenarios: a comma pause plus a 1 s mid-sentence
hesitation, and an interruption 1.5 s into a long reply. The live mode prints
the same per-turn line while you talk.

## What to listen for

- **Turn-taking.** Pause mid-sentence ("what was the name of the ... capital of
  Australia?") and the bot should wait; finish a sentence and it should answer
  within about a second (plus the brain's own thinking time). A lead-in that is
  itself a complete phrase ("Never mind." / "In one sentence,") followed by a
  pause may end the turn; the bot then starts answering and is interrupted when
  you go on.
- **Barge-in.** Start talking while it speaks; it should stop within a third of
  a second and answer what you just said.
- **Latency.** End of your speech to the bot's first sound, with the fake brain
  this is the voice layer alone.
- **Voices.** Pocket TTS (`alba`, also `marius`, `javert`, `jean`, `fantine`,
  `cosette`, `eponine`, `azelma`) against Kokoro (`af_heart`, `af_bella`,
  `am_michael`, `bf_emma`, ...): Kokoro is the smoother voice, Pocket TTS starts
  speaking much sooner.

## Measured

Apple M1 Pro, 16 GiB, macOS. The machine was shared with other prototypes
being benchmarked at the same time (load average 7 to 18, Moshi on the GPU),
so these numbers are pessimistic; single runs under contention were up to 1 s
slower than below.

Milliseconds from the end of the user's speech (VAD speech end), file mode,
default settings (whisper-small, Pocket TTS):

| Brain                                        | transcript / turn end | first LLM token | first TTS audio = bot speaking |
| -------------------------------------------- | --------------------- | --------------- | ------------------------------ |
| fake (250 ms to first token, 40 ms per word) | 390 to 530            | 650 to 900      | 800 to 1250                    |
| real brain (Claude Code over ACP)            | 390 to 530            | 1770 to 5300    | 2880 to 5970                   |

- The voice layer adds about 0.4 s before the brain is asked (0.2 s VAD silence,
  then Smart Turn and Whisper in parallel; Whisper small takes about 0.2 to
  0.3 s), and 0.15 to 0.35 s after the first token until audio (mostly waiting
  for the first full sentence).
- whisper-large-v3-turbo instead of small: transcript 0.8 to 1.5 s.
- Kokoro instead of Pocket TTS: first audio 0.6 to 1.2 s after the sentence is
  complete (Pocket TTS: about 60 ms to its first chunk).
- Barge-in: the interruption fires 320 to 340 ms after the user starts
  talking; the queued bot audio is dropped at once (file mode; real speakers add
  the PortAudio output buffer).
- Memory: peak RSS 1.0 to 1.7 GiB; MLX (GPU) peak 1.4 GiB with whisper-small,
  2.4 GiB with turbo. CPU: 40 to 50% of one core averaged over a test run
  including model loading.

## Known limitations

- No acoustic echo cancellation (see "Use headphones").
- Smart Turn judges prosody: with some macOS `say` voices (Karen, Daniel) it
  rated every finished sentence "incomplete", so turns ended only on its 3 s
  silence fallback. Samantha and real voices behave as expected.
- Whisper is segmented (it transcribes each pause-delimited chunk), so there are
  no interim transcripts. Stock Pipecat 1.12 could end a turn on the transcript
  of an earlier chunk while the last one was still being transcribed (a comma
  pause then split the question in two); `bot.py` replaces the stop strategy
  with one that waits for every chunk.
- Under the brain contract only the last user message reaches the agent. When a
  turn is split as described under Turn-taking, the request after the
  interruption carries both user messages, but the agent sees only the second.
  The brain adapter could join trailing consecutive user messages.
- English only; the system prompt asking for short spoken answers is ignored by
  the real brain (the adapter has its own).
