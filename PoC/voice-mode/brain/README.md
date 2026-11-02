# Voice brain

One warm third-party agent session, spoken to as if it were an LLM endpoint.
`brain.py` starts the agent's ACP adapter once (Claude Code by default; also
Codex, Gemini CLI, opencode, Goose), opens one session in your workspace and
keeps it, so each spoken turn is a single `session/prompt` on an agent that is
already loaded and already knows the conversation. It uses the agents' own
CLI logins (your subscription); no API keys.

```bash
./run.sh                    # Claude Code, read-only tools, cwd ~/ah/dev
./run.sh --agent codex      # or gemini, opencode, goose
./run.sh --model haiku      # Claude model override (ANTHROPIC_MODEL)
./run.sh --allow-all        # let it edit files and run commands
```

Endpoints on `http://127.0.0.1:8787/v1`:

- `POST /chat/completions`: OpenAI shape; with `"stream": true` the reply
  streams as `chat.completion.chunk` events. Used by Pipecat and LiveKit.
- `POST /messages`: Anthropic shape, non-streaming. Used by Agent Harbor's
  `LlmVoiceCallResponder` (the Rust call core).
- `POST /brain/events`: the talker + brain prototype's conductor
  (`../conductor/`). Takes what the user said and what the talker said,
  returns `{"note": "..." | null}`; the first call primes the session as the
  silent thinking partner (so restart the brain before using it from the
  other prototypes again). See `../conductor/README.md`.

Behaviour:

- At start it tells the agent it is being spoken to (short spoken answers, no
  Markdown) and waits for "Ready", so the first real turn is warm.
- Only the user messages after the last assistant reply go to the agent
  (joined, since turn detection can split one request in two); the session
  already holds the conversation.
- A request that arrives while the agent is still answering cancels that turn
  (`session/cancel`), and a client that hangs up mid-stream cancels it too:
  this is barge-in.
- Tool permissions: reading, searching and fetching are allowed; edits and
  commands are refused unless `--allow-all`, so a misheard sentence cannot
  change your files.

## Measured (M1 Pro, Claude Code default model, warm session)

| Turn                                                            | First words       | Whole reply |
| --------------------------------------------------------------- | ----------------- | ----------- |
| "What is seven times eight?"                                    | 1.5 s             | 2.4 s       |
| "Say hi to the team in one sentence."                           | 4.3 s             | 5.5 s       |
| "Which repositories are in this workspace?" (lists a directory) | 5.2 s             | 6.3 s       |
| Follow-up "And which one is the main product?"                  | — (non-streaming) | ~5 s        |

Startup: session ready in 2–9 s, warm-up turn 4–6 s. With `--model haiku`
first words were not meaningfully faster (1.7–4 s): about 1.5 s of every turn
is Claude Code's own overhead, so a dedicated fast "live responder" in front
of the agent (specs/Voice-Channel.md, "Real-Time Manager Call
Orchestration") is the way to cut latency further.

## Why not `ah acp server`

Agent Harbor's ACP gateway (`ah acp server`) currently launches Claude only,
needs a non-standard `session/new` with a prompt, takes `session/prompt` as a
plain string and starts a full sandboxed task (seconds), so this prototype
speaks ACP to the adapter directly, as `ah_agents::acp_session::AcpAgentSession`
does inside Agent Harbor.
