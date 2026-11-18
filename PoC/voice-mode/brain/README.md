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
./run.sh --trace            # also receive Claude Code's telemetry: GET /v1/brain/trace breaks each turn down
./run.sh --prefetch-facts   # tell the thinker the repositories and their branches at each conversation start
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
  returns `{"note": "..." | null}`; with `"stream": true` it streams the
  request's events as NDJSON instead (`accepted`, `working`, `note`,
  `done`). A `screen` event (the conductor's `--screen`) is described to
  the agent in full: app, window, focus, selection, identifiers and the
  visible text (`describe_screen`). A request with `"amends": <id>` supersedes request `<id>`: if
  that one is still running its turn is cancelled and it ends `superseded`
  with no note; if it is still queued it never runs, and its context events
  (all but the user words the amend corrects, including what it had itself
  carried over) go with the amending request, as does the notice that a
  turn it had stopped was stopped. The first call primes the session as the silent thinking
  partner (so restart the brain before using it from the other prototypes
  again). The protocol is in `../conductor/README.md` ("The brain
  protocol").
- `POST /brain/cancel {"id"}`: stop a `/brain/events` request that has not
  finished; `{"id", "state", "cancelled"}` (a finished one keeps its state,
  e.g. `completed`, and `cancelled` is false).
- `GET /brain/trace[?id=]`: per request, its events, its turn's ACP trace
  (every `session/update`, permission request and cancel, timestamped; a
  failed prompt's ACP error message and `error_kind`, the adapter's
  `data.errorKind`) and the latency breakdown (`telemetry.py`; below); and
  `warmup`, the warm-up turn's outcome (its text, stop reason, error and
  `limit`).
- A turn the provider refused (`turn_refusal()`), for its usage limit
  (`usage_limit()`: claude-agent-acp's `errorKind` `rate_limit`, or Claude
  Code's "You've hit your … limit · resets …" notice in place of the reply)
  or for the account itself (`account_refusal()`: `errorKind`
  `authentication_failed`, `oauth_org_not_allowed` or `billing_error`, or
  the notice "Your organization has disabled Claude subscription access for
  Claude Code …"): for the warm-up, `warmup.limit` holds it, with its
  `kind` (`usage_limit` or `account`) and the reset time the provider gave
  for a limit, and the log says so; for a request, its trace keeps the
  text, the error and the `error_kind` that `turn_refusal()` reads. The
  brain still serves (in a live conversation the notice is what the user
  should hear); the brain bench stops on it (`../latency/README.md`).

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
  change your files. Claude Code is not even offered the shell or the
  editing tools (`DENIED_TOOLS`, passed as the session's `disallowedTools`):
  offered the shell, it kept trying commands that were then refused, and in
  the first five turns of 2026-11-03 it answered "I couldn't check" every
  time instead of reading the files it was allowed to read.

## Latency breakdown (`--trace`)

With `--trace` the brain starts an OTLP/HTTP log receiver on a free local
port and starts Claude Code with its OpenTelemetry log export pointed at it
(`telemetry.claude_code_env`; Claude Code's monitoring docs,
<https://docs.claude.com/en/docs/claude-code/monitoring-usage>). Nothing
leaves the host, and only an allowlist of attributes is kept
(`telemetry.KEEP`: no account identity). Per turn, `telemetry.breakdown()`
splits the wall time from `session/prompt` to its result into:

- model: the union of Claude Code's model requests (`api_request`:
  `duration_ms`, `ttft_ms`, tokens, `query_source`);
- tools: tool execution outside model time (an ACP `tool_call` is announced
  while the model is still writing the call; `tool_result` has each tool's
  own `duration_ms`);
- hooks: the user's Claude Code hooks (`hook_execution_complete`);
- other: the rest (prompt assembly, the adapter, ACP plumbing).

It also reports the time to the first `session/update` and to the first
reply text, the number of updates and permission round trips. The
measurements are in `../latency/README.md` ("Brain: first useful event").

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

## The route through `ah acp server` (`--ah-acp-server`)

By default the brain speaks ACP to its agent's adapter directly, as
`ah_agents::acp_session::AcpAgentSession` does inside Agent Harbor.
`./run.sh --ah-acp-server` (the brain bench's `--brain-ah-acp-server`) puts
Agent Harbor in between, so that Agent Harbor selects the account before it
starts the adapter (agent-harbor `specs/ACP.md`, "Credentials"). `AH_BIN`
names the `ah` to use (default: `ah` on PATH) and `AH_ACP_ADAPTER` the
adapter (default: `claude-code-acp`).

`AH_ACP_ACCOUNT` pins the access point to one stored account: when it is set
and not empty, `ah-acp-agent.sh` passes it as `--account <value>` (a name, an
alias, or the `<agent>:<name>` label `ah accounts list` prints). Every brain
session then runs on that account or fails with the reason; ah never falls
back to another account (agent-harbor `specs/ACP.md`, "An operator's account
pin"). It needs an `ah` built after 2026-11-17; an older one refuses the
flag and the brain fails at start. Unset, ah selects the account per session.

On this route `run.sh` gives `brain.py`
`--agent-command "ah-acp-agent.sh <ah> <adapter>"`. `brain.py` starts that
script as its agent, and the script:

1. starts `ah agent access-point` on a socket in a fresh private directory
   (`--acp-uds <socket>`), with `--acp-standard-agents false`,
   `--fs-snapshots disable` and `--acp-agent-cmd <adapter>`;
2. relays the brain's ACP to it through
   `ah acp server --endpoint <socket> --daemonize disabled` (no daemon);
3. stops the access point and removes the directory when the relay ends,
   when it is told to stop, or when the brain that started it is gone.

The access point has to be started by the brain, not before it.
`ah acp server --endpoint` only relays standard input and output to the
socket, and nothing of its environment reaches the adapter. The access point
spawns the adapter, and so Claude Code, with its own environment: it removes
only Agent Harbor's control-plane variables and, when it supplies the
selected account's token, the other spellings of the Anthropic credential.
Started by the brain's agent command, it inherits the environment `brain.py`
gives its agent; with `--trace` that holds Claude Code's OpenTelemetry export
to the brain's own receiver. Until 2026-11-14 `run.sh` started the access
point before `brain.py`, and Claude Code then exported nothing on this route.
Each brain has its own access point, so one brain's Claude Code reports only
to that brain's receiver.

Nothing is left running however the brain ends. The access point dies at
once on `SIGTERM` or `SIGKILL` and does not signal its adapter, which runs in
a process group of its own. The adapter ends itself when its standard input
closes, which happens when the access point dies; claude-agent-acp then
disposes of its Claude Code session and exits.
