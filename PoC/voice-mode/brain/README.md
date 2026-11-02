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
./run.sh --responder gpu-server-001   # live responder: llama.cpp local-default on gpu-server-001
./run.sh ttft gpu-server-001          # time to first token of a responder (ttft.py)
```

Live responders (`--responder`, see `responder.py`): `local` (MLX on this
Mac, the default), `anthropic`, `openai:<model>[@<base>]`, `none`, and two
fleet presets:

| Preset           | Endpoint                                                                                                                                                     | Key                                 |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------- |
| `gpu-server-001` | llama.cpp `local-default`, `http://gpu-server-001.home.arpa:8080/v1`                                                                                         | none                                |
| `llm-proxy`      | the fleet's LLM proxy (`llm-api-proxy.service`) on macbook-2012, `http://macbook-2012.home.arpa:18081/v1`, balancing gpu-server-001 :8080/:8000 and m3 :8080 | none (optional `LLM_PROXY_API_KEY`) |

`local-default` is a thinking model (Qwen3.6-35B-A3B on 2026-11-02); both
presets turn thinking off (`chat_template_kwargs.enable_thinking=false`).
With thinking on, it streams only reasoning for about 1 s before the first
word, and a work request produced no reply text within 160 tokens.

The proxy does not authenticate clients: it serves requests with no
`Authorization` header or with any bearer. The `--api-key` of its unit is
the key it sends to its upstream provider, not a client key. The preset
sends `LLM_PROXY_API_KEY` as a bearer only when it is set, in case the proxy
later enforces client auth.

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

## Live responder time to first token (m4, 2026-11-02)

`./run.sh ttft <preset> --runs 10`: the live responder's real system
prompt, a new connection per turn (as `responder.py` makes), one unmeasured
warm-up turn, then 10 runs of each question. "First token" is the first
streamed text (the route line), "first speech" the first text after it,
where the voice would start speaking. m4 (16 cores, 48 GB): load average
7.2 / 6.7 / 11.7 before and 6.7 / 6.6 / 11.5 after, memory pressure normal
(78% free). gpu-server-001: load average 0.6 before, 1.3 after.

| Responder                  | Question     | First token, median (min–max) | First speech, median | Whole reply, median |
| -------------------------- | ------------ | ----------------------------- | -------------------- | ------------------- |
| `gpu-server-001` direct    | small talk   | 0.088 s (0.088–0.230)         | 0.129 s              | 0.238 s             |
| `gpu-server-001` direct    | work request | 0.088 s (0.085–0.238)         | 0.217 s              | 0.253 s             |
| `llm-proxy` (macbook-2012) | small talk   | 0.255 s (0.250–0.398)         | 0.280 s              | 0.360 s             |
| `llm-proxy` (macbook-2012) | work request | 0.271 s (0.265–0.406)         | 0.355 s              | 0.385 s             |

The first run of each question is the slow one (0.23–0.24 s direct, about
0.40 s through the proxy): the server's prompt cache does not yet hold the
new user turn. The proxy adds about 0.17 s per turn. The work request's
first speech comes later than the small talk's because its route line
restates the request. Every reply took the right route.

gpu-server-001 is shared, and its own load shows in these numbers even with
its GPUs idle: 20 minutes later, at load average 62–78 there (16:45), three
runs gave 0.17–0.55 s to the first token direct. So `ttft.py` also records,
before and after, the load average of each fleet host serving the responder
over `ssh <host> uptime` ("unknown" when that fails): the preset's host, and
for `llm-proxy` macbook-2012 and its backends gpu-server-001 and m3. They
are printed and written to `--json` under `before.servers` and
`after.servers`; VMP-M2's baseline needs them.

## Why not `ah acp server`

Agent Harbor's ACP gateway (`ah acp server`) currently launches Claude only,
needs a non-standard `session/new` with a prompt, takes `session/prompt` as a
plain string and starts a full sandboxed task (seconds), so this prototype
speaks ACP to the adapter directly, as `ah_agents::acp_session::AcpAgentSession`
does inside Agent Harbor.
