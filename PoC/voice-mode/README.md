# Voice Mode Prototypes

Throwaway prototypes for choosing the technology behind Agent Harbor's
conversational voice mode (specs/Voice-Channel.md, "Persistent Voice Call
Contract"; specs/Slint-Tier1-Launcher-PRD.md, "Always-On Leader Keyword").
Each one is a voice conversation you can try on a Mac, so the candidates can
be compared by ear rather than on paper. None of this ships.

| Directory            | Candidate                                                                                        | Brain             |
| -------------------- | ------------------------------------------------------------------------------------------------ | ----------------- |
| `brain/`             | Shared adapter: one warm third-party agent session over ACP, exposed as an OpenAI-compatible API | —                 |
| `rust-call-core/`    | Agent Harbor's own `ah_voice::VoiceCallSession` with sherpa-onnx models                          | `brain/`          |
| `pipecat/`           | Pipecat, local audio, Smart Turn end-of-turn model                                               | `brain/`          |
| `livekit/`           | LiveKit Agents with a local LiveKit dev server and the browser playground                        | `brain/`          |
| `moshi/`             | Kyutai Moshi (MLX), full-duplex speech-to-speech                                                 | Moshi's own model |
| `wake-and-voice-id/` | Wake word ("{name}, …") and speaker verification, measured on your own recordings                | —                 |

Results so far on which names work as the Manager's wake word (including the
developer's own voice) are in
[wake-and-voice-id/name-selection.md](wake-and-voice-id/name-selection.md).

## The brain contract

Every prototype except Moshi talks to the same brain so the comparison is
about the voice layer, not the model:

- `POST http://127.0.0.1:8787/v1/chat/completions`, OpenAI chat-completions
  shape, `"stream": true` returns server-sent `chat.completion.chunk` events.
  The `model` field is ignored.
- Behind it is one long-lived agent session (Claude Code, Codex, … presented
  as an ACP server by Agent Harbor). Only the **user messages after the last
  assistant reply** are sent to the agent (joined); the session itself holds the conversation, so
  earlier messages in the request are context the agent already has.
- Replies are meant to be spoken: the adapter asks the agent for short,
  conversational answers without Markdown.

Start it with `brain/run.sh` before any of the conversational prototypes.

## Conventions

- Every prototype has a Nix dev shell: `flake.nix` here, and its own
  `flake.nix` + `.envrc` (`source_up`, `use flake .`) in `livekit/`,
  `rust-call-core/`, `screen-context/` and `wake-and-voice-id/`. Run
  `direnv allow` here and in those directories once. Each entry script
  (`run.sh`, and the wake-and-voice-id scripts) enters its shell through
  `dev-shell.sh`: by `direnv exec`, which also layers the repository's shell
  (ACP adapters, the pinned Rust toolchain and Apple SDK), or, when the
  `.envrc` is not allowed, by `nix develop --profile` with only the
  prototype's flake. Both keep the shell alive across Nix garbage
  collection (nix-direnv's root in `.direnv/`, or the profile in
  `~/.cache/agent-harbor/voice-poc/gcroots/`), so the venvs built on its
  Python keep working.
- Python prototypes use [uv](https://docs.astral.sh/uv/) from that shell,
  with the shell's Python; each has a `run.sh` that sets everything up.
- Hosts are named `<host>.home.arpa`, never `<host>.local` (about 1 s per
  connection, `speech/README.md`). `check_fleet.py` checks that no `.local`
  default or old proxy host is left and that every dev shell enters.
- API keys are never kept in the repository. The Gemini key for the cloud
  talker is read from
  `~/.config/metacraft/dev-credentials/agent-harbor-voice/gemini-api-key`
  (`$AGENT_HARBOR_VOICE_CREDENTIALS_DIR` replaces the directory) and handed
  to a run by `keys/with-gemini-key`. The team's copy is sealed in infra's
  dev-credentials and deployed there by home-switch; a third-party developer
  writes their own (`keys/README.md`, which also covers
  `just voice-gemini-key-setup`).
- Models and virtual environments live under
  `~/.cache/agent-harbor/voice-poc/`, never in the repository.
- Each prototype's README says what to listen for and reports what was
  measured (time from end of speech to first reply audio, memory, CPU).

## Trying them

Use headphones: none of the local-audio prototypes has echo cancellation,
so on speakers the assistant hears itself. Start the brain first
(`brain/run.sh`) for everything except Moshi, and run one prototype at a
time (they all compete for the GPU).

| Prototype            | Start                                                       | Talk to it                                |
| -------------------- | ----------------------------------------------------------- | ----------------------------------------- |
| Pipecat              | `pipecat/run.sh` (`--list-devices` to pick mic/speakers)    | Terminal; mic permission for the terminal |
| LiveKit Agents       | `livekit/run.sh`, wait for `registered worker`              | <http://localhost:8790> → Connect         |
| LiveKit (console)    | `livekit/run.sh console`                                    | Terminal                                  |
| Rust call core       | `rust-call-core/run.sh --headphones` (or `--wake Harbor`)   | Terminal                                  |
| Moshi                | `moshi/run.sh bench`, then `moshi/run.sh`                   | <http://localhost:8998> → Connect         |
| Wake word + voice ID | `wake-and-voice-id/record.sh`, then `evaluate.sh <session>` | Guided recording, then a report           |

What to listen for: how soon it answers after you stop; whether it waits
when you pause mid-sentence; how fast it stops when you interrupt; how
natural the voice is; whether it understood you.

Measured end of speech → first reply audio (machine heavily loaded by the
other prototypes during measurement, so pessimistic):

| Prototype      | Fake brain                                                  | Real brain (Claude Code) | Barge-in stops after | Peak RSS    |
| -------------- | ----------------------------------------------------------- | ------------------------ | -------------------- | ----------- |
| Pipecat        | 0.8–1.25 s                                                  | 2.9–6.0 s                | 0.32–0.34 s          | 1.0–1.7 GiB |
| LiveKit Agents | 1.3–2.3 s                                                   | 2.7–4.9 s                | 0.5–0.6 s            | 1.4–2.8 GB  |
| Rust call core | 4.1–7.1 s                                                   | 3.9–9.5 s                | playback only        | 0.8–1.0 GiB |
| Moshi          | own model; ~0.5× real time under load (re-run `bench` idle) | —                        | full duplex          | 5.3 GB      |
