## Scenario Format — Shared Test Scenarios for CLI/TUI/WebUI/Mock Server

### Purpose

Define a single scenario format used by and compatible with existing scenarios:

- CLI E2E tests with `AcpScenarioPlaybackAgent` (`mock-agent`) (Testing-Architecture)
- TUI automated and interactive runners (see [TUI-Testing-Architecture.md](TUI-Testing-Architecture.md))
- Mock API server responses and test orchestration (where applicable)

Goals: determinism, reuse, and clarity across products.

### Component Architecture

The testing infrastructure consists of several components working together across different testing modes:

#### Core Components

- **`AcpScenarioPlaybackAgent`** (legacy binary: `mock-agent`): A deterministic agent implementation that
  replays scripted tool calls from scenario files while executing real tools on real filesystems.
  See Glossary for full definition.
- **`TuiScenarioPlayer`** (legacy binary: `mock-agent`): A visual replay tool that streams
  pre-recorded scenario events through the TUI/WebUI for demos and UI testing. No real tool execution.
- **Mock API Server**: Implements the [Agent Harbor REST API](REST-Service/API.md)
  for CLI/WebUI/TUI testing
- **`LlmMockServer`** (binary: `llm-api-proxy test-server`): Returns scripted LLM responses
  from scenario files instead of forwarding to a real LLM API. Not to be confused with
  `LlmApiProxy` (proxy mode).
- **Test Executor**: Orchestrates scenario execution and handles user
  interactions
- **Mock ACP Server**: Implements the ACP agent side for ACP-client testing. It translates scenario events into ACP messages sent to the client, including terminal and filesystem client methods, permission requests, and passthrough sandbox commands.

#### Testing Modes

The scenario format supports three distinct testing modes, each with different
execution semantics:

1. **`AcpScenarioPlaybackAgent` Integration Tests**: Test the Agent Harbor CLI/TUI/WebUI with the
   playback agent that replays scripted tool calls and executes actual
   tools to produce real side-effects in the test environment.

2. **Real-Agent Integration Tests**: Test actual coding agents (Claude Code,
   Codex, etc.) against the Agent Harbor infrastructure using the `LlmMockServer`
   for scripted LLM responses while the agents execute real tools.

3. **Simulation Mode (`TuiScenarioPlayer`)**: Fully simulate complete coding sessions by streaming
   pre-scripted events through the mock Agent Harbor REST API without executing
   any tools, for UI testing and demonstration purposes.

Each mode processes different combinations of timeline events and executes them
through appropriate components, as detailed in the "Event Execution by Component"
section below.

### File Format

- UTF‑8 YAML; comments allowed.
- Top-level keys are stable; unknown keys ignored (forward-compatible).

### Rules and Conditional Configuration

Scenario files support a `rules` construct for parametric configuration, allowing scenarios to adapt their behavior based on runtime conditions. Rules work similarly to conditional compilation in programming languages (#ifdef/#if directives) and can appear at any level in the YAML structure.

#### Rule Structure

```yaml
rules:
  - when: '$condition_name'
    config:
      field1: value1
      field2: value2

  - when: '$numeric_symbol >= 3'
    config:
      replicas: 5
      timeout: 30000

  - default: true
    config:
      replicas: 1
      timeout: 10000
```

#### Symbol-Based Conditions

Rules support conditional configuration based on symbols provided by the test runner or `mock-agent` CLI via `--define` options. Conditions use simple expressions:

- **Symbol existence**: `$symbol_name` - true if the symbol is defined via `--define symbol`
- **Numeric comparison**: `$symbol == value`, `$symbol != value`, `$symbol < value`, `$symbol <= value`, `$symbol > value`, `$symbol >= value`
- **String comparison**: `$symbol == "string_value"`, `$symbol != "string_value"`
- **Undefined symbols**: References to undefined symbols cause condition evaluation to fail (rule skipped)

#### Symbol Sources & Precedence

- **CLI overrides env**: Runners that accept `--scenario-define KEY=VAL` (LLM API proxy test server, mock REST server) populate the symbol table from those flags. When the flag is absent, symbols fall back to the `AH_SCENARIO_DEFINES` env var (`KEY=VAL,FLAG=true,N=3`). CLI-provided symbols always win over environment values for the same key.
- **Duplicate keys**: When a symbol key is specified multiple times in a single source, the last occurrence wins (later CLI flags override earlier ones; later comma-separated pairs override earlier ones).
- **Type inference**: Values are parsed as `true`/`false`, integers, or strings (default). Strings used in comparisons must be quoted in rule expressions (`$env == "prod"`).
- **Scope**: Symbols are global for the scenario load; all nested `rules` blocks see the same table.

#### Merging Behavior

- **Multiple matches**: When multiple `when` conditions match, their `config` sections are merged (later rules override earlier ones)
- **Default rule**: Applied only when no `when` conditions match
- **Inlining**: The merged configuration is inlined as if written directly in place of the `rules` field
- **Nested rules**: Rules can appear at any nesting level and are resolved recursively

#### Realistic Examples

**ACP Capabilities Based on Test Mode:**

```yaml
acp:
  rules:
    - when: '$full_test_suite'
      config:
        capabilities:
          loadSession: true
          promptCapabilities:
            image: true
            audio: true
            embeddedContext: true
          mcpCapabilities:
            http: true
            sse: false
    - default: true
      config:
        capabilities:
          loadSession: false
          promptCapabilities:
            image: false
            audio: false
            embeddedContext: false
          mcpCapabilities:
            http: false
            sse: false
```

**Server Configuration Based on Environment:**

```yaml
server:
  rules:
    - when: '$production_env'
      config:
        mode: 'mock'
        llmApiStyle: 'openai'
        coalesceThinkingWithToolUse: true
    - when: '$development_env'
      config:
        mode: 'none'
        llmApiStyle: 'anthropic'
        coalesceThinkingWithToolUse: false
    - default: true
      config:
        mode: 'none'
        llmApiStyle: 'openai'
        coalesceThinkingWithToolUse: true
```

**Timeline Events Based on Protocol Version:**

```yaml
timeline:
  - initialize:
      protocolVersion: 1
      clientCapabilities:
        fs:
          readTextFile: true
          writeTextFile: true
        terminal: true
  rules:
    - when: "$protocol_version >= 2"
      config:
        - userInputs:
            - relativeTime: 0
              input:
                - type: "text"
                  text: "Enhanced protocol test"
                - type: "resource"
                  resource:
                    uri: "file:///workspace/enhanced.py"
                    mimeType: "text/x-python"
                    text: "print('Enhanced test')"
    - default: true
      config:
        - userInputs:
            - relativeTime: 0
              input: "Basic protocol test"
```

### Top-Level Schema (high level)

```yaml
name: task_creation_happy_path
tags: ['cli', 'tui', 'local']
terminalRef: 'configs/terminal/default-100x30.json'
compat:
  allowInlineTerminal: true
  allowTypeSteps: true
repo:
  init: true
  branch: 'feature/test'
  dir: './repo'
  files:
    - path: 'README.md'
      contents: 'hello'
ah:
  cmd: 'task'
  flags: ['--agent=mock', '--working-copy', 'in-place']
  env:
    AH_LOG: 'debug'
server:
  mode: 'none'
acp:
  # ACP-specific configuration for AcpScenarioPlaybackAgent (mock-agent) testing
  # Working directory for the session (can be overridden by --cwd CLI parameter)
  cwd: '/tmp/workspace'
  # MCP servers to connect to (can be overridden by --mcp-servers CLI parameter)
  mcpServers: []
timeline:
  - think:
      - [500, "Analyzing the user's request"]
      - [800, 'I need to create a hello.py file']
  - agentToolUse:
      toolName: 'runCmd'
      args:
        cmd: 'python hello.py'
        cwd: '.'
      progress:
        - [300, 'Running Python script...']
        - [100, 'Script executed successfully']
      result: 'Hello, World!'
      status: 'ok'
  - agentEdits:
      path: 'hello.py'
      linesAdded: 1
      linesRemoved: 0
  - baseTimeDelta: 50
  - screenshot: 'after_commit'
  - applyPatch:
      path: './patches/add_file.patch'
      commit: true
      message: 'Apply scenario patch'
expect:
  exitCode: 0
```

### Sections

- **name**: Scenario identifier (string).
- **tags**: Array of labels to filter/select scenarios in runners.
- **terminalRef**: Optional path to a terminal configuration file describing size and rendering options. See [Terminal-Config.md](Terminal-Config.md). When omitted, runners use their defaults.
- **effectiveInitialPrompt** (computed): Runners and the `ah-scenario-format` library derive the “initial prompt” as the first `userInputs` event after `sessionStart` (if present) or otherwise the first `userInputs` event in the timeline. This value is used for scenario selection/matching and auto-start behavior; it is not a stored YAML field.
- **participants**: Optional array declaring the session's participants (owner, invited co-drivers/suggesters, Manager, peer/resource agents, human message recipients) so timeline events can attribute actions with `as:` / `to:`. See [Multi-Participant Session Events](#multi-participant-session-events). When omitted, the scenario has a single implicit owner (today's behavior).
- **repo**:
  - `init`: Whether to initialize a temporary git repo.
  - `branch`: Optional branch to start on or create.
  - `dir`: Optional path to a folder co‑located with the scenario that seeds the initial repository contents. When provided, its tree is copied into the temp repo before the run.
  - `files[]`: Optional inline seed files (path, contents as string or base64 object `{ base64: "..." }`). Applied after `dir`.
- **ah**:
  - `cmd`: Primary command (e.g., `task`).
  - `flags[]`: Flat array of CLI tokens (exact order preserved).
  - `env{}`: Extra environment variables for the process under test.
- **server**:
  - `mode`: `none|mock|real` (tests typically use `none` or `mock`).
  - `llmApiStyle`: `openai|anthropic` (determines response coalescing rules,
    defaults to `openai`).
  - `coalesceThinkingWithToolUse`: `true|false` (only used for Anthropic,
    defaults to `true`).
  - `replayRetries`: `true|false` (default `false`). A real agent sends a
    request again, unchanged, when it lost the answer (a timeout, a dropped
    connection). Played from the cursor, the retry gets the NEXT turn, and the
    turn it asked for is lost: the agent never runs it, and the test fails far
    from the cause. With `replayRetries: true` a request whose conversation (whether it
    streams, its `system`, and its `messages` or Responses `input`) is identical to one
    already answered successfully is answered with that same response again
    (and the same `hold`), and the cursor does not move. A pending answer
    (see [Runtime Placeholders](#runtime-placeholders)) is not remembered, so a
    retry of it is answered afresh.
  - `roles`: Map of role name → role configuration, for a scenario whose
    timeline is played by more than one concurrent agent session. Each role
    holds an INDEPENDENT playback cursor, which is what lets two reviewers that
    run at the same time answer from their own positions instead of consuming
    each other's turn. Timeline events are assigned to a role with `role:`.

    A role **MUST** declare how a request is recognized as belonging to it.
    Scenario load is refused, naming the offending roles, when it declares none
    of the four below (or `compaction: true`, which routes remote compactions;
    see below). This is not a style rule: under fan-out several
    sub-sessions are in flight and their requests interleave in no fixed order,
    so a role matched by nothing can only fall back to arrival order, which has
    no defined behaviour. The refusal exists because that shortcut comes back by
    OMISSION rather than by anyone choosing it.
    - `promptContains`: a string, or a list of which **every** entry must appear
      in the same text (the system prompt, or one user message). A list is what
      separates two roles whose prompts share a header — an orchestration loop
      dispatches the same reviewer template twice with only the lens differing.
    - `promptExcludes`: a string or list, **none** of which may appear anywhere
      in the request. Names the narrower of two roles by what it lacks, where
      one's markers are a strict superset of the other's.
    - `matchHeader`: `{ name, value }` — routed by a header the harness sets.
    - `matchApiKey`: `true` — routed by the harness's `test-key-<role>` API key
      or an `X-AH-E2E-Role` header. Declared explicitly so that "matched by
      something other than content" is a statement rather than an omission.

    A `promptContains` literal may carry **`${match:name}`**, which captures one
    bare token (`[A-Za-z0-9._-]+`) out of the live prompt. A role whose
    predicate matches with captures is instantiated once per distinct captured
    value, and each instance holds its own cursor. That is how ONE role
    definition answers a dynamic sibling SET — N structurally identical nodes
    differing only by an id interpolated into the prompt — so a scenario does
    not enumerate the fan-out and therefore does not hardcode its width. The
    captured values are substitutable back into that instance's scripted turns
    as `${match:name}` (assistant text, tool arguments, file-edit paths and
    bodies); a name the predicate does not declare is an error rather than a
    silent substitution.
    - `parentWaitsForTerminalAfterTool` + `parentRole`: a causal barrier across
      concurrent rollouts. The parent request carrying the named tool call's
      result is held until this role reaches its terminal model response.
      `parentRole` is required so a sibling whose request history happens to
      contain the same result cannot release another role's barrier. The barrier
      composes across more than one level: a grandparent waits on a grandchild
      through an intermediate role, each hop on its own gate. A role that
      declares a barrier **and** a `${match:…}` pattern is refused — one gate
      between a parent and N siblings would release on whichever sibling
      answered first, which is arrival order wearing a causal barrier's clothes.
      Do not use a child's terminal response as the continuation signal for a
      mailbox-wide `wait_agent` when that client delivers terminal status without
      triggering a parent model turn. Instead, keep the child independent of a
      parent terminal barrier and have it send an explicit parent-directed
      message after its required work succeeds. A wait that starts before the
      message observes the live mailbox event; a wait that starts just after it
      observes the queued event. This gives the parent a deterministic tool
      result in both schedules without sleeps, filesystem polling, or forcing a
      different client/model contract. The scenario must assert that the parent
      waits immediately after spawn and that the child sends the message before
      its terminal response.
    - `holdUntilInterrupt`: hold this role's terminal, tool-free response until
      the parent has executed `interrupt_agent`.
    - `responseDelayMs`: hold every response played for this role for this many
      milliseconds of wall-clock time before returning it. The delay is served
      after the scenario player's lock is released, so it never holds up
      another role's playback. It exists for tests that need two concurrent
      conversations of one agent — a persistent agent and a fork of it — to
      overlap for a known interval, so that "neither blocked the other" is an
      observable fact rather than a race the mock always wins
      (`tests/scenarios/agent-fork/agent_fork.yaml`).
    - `compaction`: `true` — this role answers the agent's **context
      compactions** (`tests/scenarios/agent-compaction/*.yaml`). Optional; a
      scenario without it plays exactly as before. A compaction is a request
      the agent makes on its own conversation rather than a turn of it, so a
      compaction role differs from an ordinary one in four ways:
      - A **remote** compaction is routed to it ahead of every other predicate,
        the API key included: Codex's `POST /responses/compact` (served by the
        test server on `/v1/responses/compact` and `/responses/compact`), or a
        Responses request whose `input` carries a `compaction_trigger` item.
        `compaction: true` alone is therefore a routing predicate, matching
        remote compactions only. A **local** compaction is an ordinary
        summarization request and is matched by `promptContains` as usual —
        naming the instructions the substrate carried, or the agent's own
        summarization prompt. With several compaction roles, a remote
        compaction goes to the first by name.
      - It answers each request routed to it with its next scripted
        `llmResponse`, in order, without user-input matching: a compaction has
        no turn of its own to match (a remote one sent over the Responses
        WebSocket carries only its `compaction_trigger`).
      - A request it answers is never classified as a utility request (the
        mock otherwise answers summarization-looking requests itself), and it
        is never remembered as the conversation's role, so the turn after a
        compaction belongs to the conversation's role again even under Codex's
        per-thread role cache.
      - Its reply to a remote compaction is one `compaction` output item whose
        `encrypted_content` is the scripted assistant text: the unary
        `{"output": [item]}` for `/responses/compact`, and an ordinary
        Responses stream holding only that item, then `response.completed`
        with the turn's `usage`, for a `compaction_trigger` request. The agent
        sends the item back on its next request as the compacted context.

      The request log records a remote compaction's protocol on the request
      and response entries as `remote_compaction` (`responses_compact` or
      `compaction_trigger`), with `path` `/v1/responses/compact` for the
      former.

  - Optional seed objects for mock server endpoints.

- **acp**: ACP-specific configuration for `AcpScenarioPlaybackAgent` testing (only used when testing ACP agents):
  - `capabilities`: Agent capabilities to advertise during initialization (interpreted by test runner to configure `mock-agent` launch):
    - `loadSession`: Whether the agent supports `session/load` method
    - `promptCapabilities`: Object specifying support for rich content types. ACP baseline requires `text` and `resource_link` (see ACP prompt capabilities in `resources/acp-specs/docs/protocol/initialization.mdx#prompt-capabilities`); runners MUST assume these are available and MAY validate scenarios accordingly.
      - `image`: Support for image content in prompts
      - `audio`: Support for audio content in prompts
      - `embeddedContext`: Support for embedded resource content
    - `mcpCapabilities`: MCP transport support (must align with transports used in `mcpServers`; see ACP MCP capabilities in `resources/acp-specs/docs/protocol/initialization.mdx#mcp-capabilities` and MCP transports in `resources/acp-specs/docs/protocol/session-setup.mdx#mcp-servers-and-transports`):
      - `http`: HTTP transport for MCP servers
      - `sse`: SSE transport for MCP servers (deprecated in ACP; runners SHOULD warn when enabled; see SSE transport in `resources/acp-specs/docs/protocol/session-setup.mdx#sse-transport`)
    - Runners MUST validate that any transport used in `mcpServers` is allowed by the advertised `mcpCapabilities`; mismatches are errors.
  - `cwd`: Working directory for the ACP session (absolute path, can be overridden by `--cwd` CLI parameter)
  - `mcpServers[]`: Array of MCP server configurations (same format as ACP protocol, can be overridden by `--mcp-servers` CLI parameter)
  - `models[]` (**unstable**): Optional model catalog the mock ACP agent should advertise in `session/new` / `session/load`. Each entry:
    - `modelId` (string, required)
    - `name` (string, optional; defaults to `modelId`)
    - `description` (string, optional)
    - Note: This exercises the unstable ACP model-selection fields; runners SHOULD require `acp.unstable: true` when present.
  - `realTime` (boolean, default `false`): Replay the turn in real time. Off, the mock ACP agent streams a `session/prompt` turn's updates at once and answers, ignoring `relativeTime` / `baseTimeDelta`, which keeps scenario tests fast. On, it sends each update when the timeline schedules it and holds the turn until the last one, so a client sees a turn that runs for its declared time; a `session/cancel` during the turn ends it promptly with `stopReason: cancelled`.
- **timeline[]** (unified event sequence):

#### LLM Response Events (`llmResponse`)

Groups multiple response elements into a single LLM API response. Contains
sub-events that get coalesced based on the target LLM API style (OpenAI vs
Anthropic). When the client requests streaming responses, the server
automatically converts this into a sequence of incremental streaming events
with preserved timing.

**Important**: When an `llmResponse` event is immediately followed by
`agentToolUse` events in the timeline, the `LlmMockServer` must include
tool use suggestions in the LLM response using the appropriate API format
(OpenAI `tool_calls` array or Anthropic `tool_use` content blocks). This
ensures that real agents receive tool use instructions as part of their LLM
responses. The one exception is a response with a `hold` element, which is a
turn of its own (see `hold` below).

Scenarios **MUST** place `agentToolUse` events outside `llmResponse` blocks as
separate `agentActions` events. Inline tool use inside `llmResponse` is no
longer supported.

- `think`: Array of `[milliseconds, text]` pairs for agent thinking events. For
  OpenAI API style: thinking is processed internally but **NOT included in API
  responses** (matches OpenAI's behavior where thinking is never exposed). For
  Anthropic API style: thinking is exposed as separate "thinking" blocks in
  the response content array.
- `assistant`: Array of `[milliseconds, content_block]` pairs for assistant responses. Each content block can be:
  - String: Simple text response
  - Object: Rich content block with `type`, `text`, `mimeType`, `data`, etc. (see Content Types below)
- `error`: Error response element for modeling LLM API error conditions (rate
  limiting, invalid requests, etc.). Generates an appropriate HTTP error response
  from the `LlmMockServer`. Fields:
  - `errorType`: String identifier for the error type (e.g., "rate_limit_exceeded",
    "invalid_request", "tool_not_found")
  - `statusCode`: Optional HTTP status code (defaults to 400)
  - `message`: Human-readable error message
  - `details`: Optional structured error details (JSON value)
  - `retryAfterSeconds`: Optional retry-after header value for rate limiting
  - `code`: Optional provider error code, sent as `error.code` on the OpenAI
    wire (for example `server_is_overloaded`, `context_length_exceeded`), which
    is what OpenAI clients such as Codex classify a failure by
  - `inStream`: Optional boolean (default `false`). For a streaming OpenAI
    Responses client the error is then delivered the way the provider reports
    a failure mid-stream: a `200` event stream that carries the output the same
    `llmResponse` scripts before the `error` element as deltas, interrupted
    (no part, item or response is completed) by a `response.failed` event
    whose `response.error` holds `type`, `code` and `message` (and
    `headers.retry-after` from `retryAfterSeconds`). With no element before it,
    the failure arrives before any output. Other clients get the HTTP error.
    Over the Responses WebSocket an HTTP-status error is sent as the wrapped
    `{"type": "error", "status": …, "error": {…}}` event.
  - `repeatForMs`: Optional milliseconds (default: none). Without it the error
    answers one request and the next request gets the following step. With
    it the step keeps answering every request with the same error until
    `repeatForMs` after the step first matched one, and the first request
    after that gets the following step: a provider that stays overloaded
    until a set time, however often the client, or a proxy retrying in front
    of it, asks. The requests answered inside the window do not count toward
    the mock's runaway-session bound (three requests per timeline event plus
    ten). `0` is the same as omitting it.
- `usage`: What this turn COST, as a **directive** to the mocked provider rather
  than an assertion about what the agent reports. The `LlmMockServer` emits
  exactly these numbers in the `usage` block of the response it serves, in
  whichever dialect the client speaks. Without it the `usage` on the wire is a
  fixed literal and no scenario can drive a task to a spend ceiling. Fields:
  - `inputTokens`, `outputTokens`: Optional; each falls back to the mock's own
    default when omitted.
  - `totalTokens`: Optional. Defaults to `inputTokens + outputTokens` — a turn
    that states its two halves and not their sum means the sum, and a fixed
    default there would report a spend contradicting its own components. An
    explicit total is honoured as written, because a provider counting cache
    reads really does report one that is not the sum.
  - Several `usage` elements coalesced into one API response ADD, because the
    response really did carry both turns.
  - Agents that run inference server-side (`amp`) never send an LLM request, so
    there is no response for a `usage` block to ride on and the directive has no
    effect for them.
  - **Prompt-cache fields** (cost and cache accounting; see
    [LLM Request Capture](LLM-Request-Capture.md#planned-changes-cost-and-cache-accounting)
    and [Prompt Caching](3rd-Party-Agents/Prompt-Caching.md)). All optional; a
    turn that states none of them puts exactly the `usage` on the wire it always
    did, so every existing scenario is unchanged:
    - `cacheReadTokens`: input tokens read from the prompt cache.
    - `cacheWrite5mTokens`, `cacheWrite1hTokens`: input tokens written to the
      cache with a 5-minute or 1-hour lifetime.
    - `cacheWriteTokens`: all cache writes; defaults to the sum of the two tier
      fields.

    With any cache field present, `inputTokens` is the **uncached** input, and
    the mock renders each dialect's own convention:

    | Dialect                 | Input count                                 | Cache reads                           | Cache writes                                                                                                                                         |
    | ----------------------- | ------------------------------------------- | ------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
    | Anthropic Messages      | `input_tokens` = `inputTokens`              | `cache_read_input_tokens`             | `cache_creation_input_tokens`, split by tier in `cache_creation.ephemeral_5m_input_tokens` / `ephemeral_1h_input_tokens` when a tier field is stated |
    | OpenAI Chat Completions | `prompt_tokens` = input + reads + writes    | `prompt_tokens_details.cached_tokens` | `prompt_tokens_details.cache_write_tokens`                                                                                                           |
    | OpenAI Responses        | `input_tokens` = input + reads + writes     | `input_tokens_details.cached_tokens`  | `input_tokens_details.cache_write_tokens`                                                                                                            |
    | Gemini                  | `promptTokenCount` = input + reads + writes | `cachedContentTokenCount`             | not reported (Gemini reports no writes)                                                                                                              |

    `totalTokens` defaults to the dialect's input count plus `outputTokens`.
    Streaming responses carry the same counts: Anthropic on `message_start`,
    OpenAI on the final chunk or `response.completed`, Gemini on its
    `usageMetadata`.

  ```yaml
  - llmResponse:
      - assistant:
          - relativeTime: 10
            content: 'Refined the concept against the findings.'
      - usage:
          inputTokens: 41000
          outputTokens: 850
  ```

  ```yaml
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'Mostly cached.'
      - usage:
          inputTokens: 1000 # uncached
          outputTokens: 2000
          cacheReadTokens: 100000
          cacheWrite5mTokens: 20000
          cacheWrite1hTokens: 10000
  ```

- `hold`: Hold THIS response for a stretch of wall-clock time before the
  `LlmMockServer` delivers it. Field: `ms` (milliseconds, required, greater
  than zero). It is the per-response form of a role's `responseDelayMs`, for a
  test that needs a session to stay alive at a known turn while it inspects the
  running system (a sandbox's mounts, a task's files) or stops the agent's
  server under it.
  - The request is recorded in the request log, and the response is assembled
    (and recorded as a `response` entry), when the request ARRIVES; only the
    delivery waits. A test therefore sees in the log that the agent reached the
    held turn, with every earlier tool result in the request, while the agent
    is still waiting for its answer.
  - The hold is served after the scenario player's lock is released, like
    `responseDelayMs`, so it never stalls another session's playback.
  - With a role's `responseDelayMs` as well, the longer of the two applies.
  - A held response is a turn of its own: a tool call that follows it in the
    timeline is answered on the agent's next request, never bundled into the
    held response.
  - A client that gives up on the request before the hold ends (its own
    timeout, a killed process) never receives the response. The scenario
    cursor has nevertheless moved past it, so a later request that resumes the
    conversation is answered from the next event.

  ```yaml
  - llmResponse:
      - hold:
          ms: 60000
      - assistant:
          - relativeTime: 0
            content: 'held'
  ```

- An empty `llmResponse` whose `_meta` carries `toolRoundBoundaryFor: [AGENT, ...]`
  is a tool-round boundary for those agents (names as `--agent-type` takes
  them, e.g. `claude`): the `LlmMockServer` ends the response before it there,
  instead of bundling consecutive `agentToolUse` events into one response or
  a text-only turn with the tool call that follows it. For other agents the
  event is skipped. A scenario that scripts one tool call per turn puts one
  before each call.

  ```yaml
  - llmResponse: []
    _meta:
      toolRoundBoundaryFor: [claude]
  - agentToolUse:
      toolName: Read
      args: { path: 'a.txt' }
  ```

#### Meta Fields in Timeline Events

ACP protocol messages can include `_meta` fields for extensibility. Scenarios support specifying `_meta` fields in any timeline event that corresponds to an ACP message:

```yaml
timeline:
  - initialize:
      protocolVersion: 1
      clientCapabilities:
        fs:
          readTextFile: true
          writeTextFile: true
        terminal: true
      # Custom client capabilities via _meta
      _meta:
        client.extensions:
          customFeature: true
    expectedResponse:
      protocolVersion: 1
      agentCapabilities:
        loadSession: false
        promptCapabilities:
          image: true
      # Custom agent capabilities via _meta
      _meta:
        agent.harbor:
          snapshots:
            version: 1
            supportsTimelineSeek: true

  - sessionStart:
      expectedPromptResponse:
        sessionId: "test-session-123"
        stopReason: "completed"        # ACP stop reason (e.g., completed, cancelled, interrupted, max_tokens) — see `stopReason` in `resources/acp-specs/docs/protocol/prompt-turn.mdx`
        usage:
          inputTokens: 12
          outputTokens: 34
  - userInputs:
      - relativeTime: 0
        input:
          - type: "text"
            text: "Test message"
        expectedResponse:
          stopReason: "completed"
          usage:
            inputTokens: 12
            outputTokens: 34
            totalTokens: 46
        _meta:
          request.trackingId: "req_12345"
          request.priority: "high"

  - llmResponse:
      _meta:
        response.model: "claude-3-sonnet"
        response.tokens: 150
      - assistant:
          - [100, "Response with metadata"]
```

#### Content Types in Timeline Events

When using rich content blocks in timeline events, the following formats are supported:

**File Organization for Media Content:**

For scenarios that include image or audio content, organize files in a directory structure alongside the scenario file:

```
scenario-directory/
├── scenario.yaml
├── images/
│   ├── diagram.png
│   └── screenshot.jpg
└── audio/
    ├── recording.wav
    └── instructions.mp3
```

All paths in content blocks are resolved relative to the scenario file's directory. The `AcpScenarioPlaybackAgent` (`mock-agent`) will load the referenced files at runtime and encode them appropriately for the ACP protocol.

**Text Content:**

```yaml
assistant:
  - relativeTime: 100
    content: 'Simple text response'
  - relativeTime: 200
    content:
      type: 'text'
      text: 'Annotated text'
      annotations:
        priority: 0.8
```

Annotations follow the MCP/ACP `Annotations` shape and MAY appear on any content block type (see Content annotations in `resources/acp-specs/docs/protocol/content.mdx#text-content`).

**Image Content:**

```yaml
assistant:
  - relativeTime: 100
    content:
      type: 'image'
      mimeType: 'image/png'
      path: 'images/example.png' # Relative to the scenario file location; must exist
      # At least one of `path` or `data` is required. When `path` is present the file
      # is resolved relative to the scenario file and validated at load time. When
      # `data` is present it MUST be valid base64 for the declared MIME type.
```

**Audio Content:**

```yaml
assistant:
  - relativeTime: 100
    content:
      type: 'audio'
      mimeType: 'audio/wav'
      path: 'audio/example.wav' # Relative to the scenario file location; must exist
      # At least one of `path` or `data` is required. Base64 payloads are validated.
```

**Embedded Resource:**

```yaml
assistant:
  - relativeTime: 100
    content:
      type: 'resource'
      resource:
        uri: 'file:///workspace/main.py'
        mimeType: 'text/x-python'
        text: "def hello():\n    print('Hello, World!')\n"
```

**Resource Link:**

```yaml
assistant:
  - relativeTime: 120
    content:
      type: 'resource_link'
      uri: 'file:///workspace/README.md'
      name: 'README.md'
      mimeType: 'text/markdown'
      title: 'Project README'
      description: 'Main project documentation'
      size: 1024
      annotations:
        - priority: 0.9
          audience: ['user']
```

**Diff Content:**

```yaml
assistant:
  - relativeTime: 100
    content:
      type: 'diff'
      path: '/home/user/project/src/config.json' # MUST be absolute to avoid ambiguity
      oldText: '{\n  "debug": false\n}'
      newText: '{\n  "debug": true\n}'
```

**Plan Content:**

```yaml
assistant:
  - relativeTime: 100
    content:
      type: 'plan'
      entries:
        - content: 'Analyze the existing codebase structure'
          priority: 'high'
          status: 'pending'
        - content: 'Identify components that need refactoring'
          priority: 'high'
          status: 'pending'
        - content: 'Create unit tests for critical functions'
          priority: 'medium'
          status: 'pending'
```

#### Agent Action Events (`agentActions`)

Tool invocations, planning activities, and file operations performed by the agent. These represent the
actual work the agent does in response to LLM instructions.

- `agentPlan`: Agent creates or updates an execution plan for complex multi-step tasks. Fields:
  - `entries`: Array of plan entry objects, each containing:
    - `content`: Human-readable description of the task
    - `priority`: Priority level (`high`, `medium`, `low`)
    - `status`: Current execution status (`pending`, `in_progress`, `completed`)
  - `planUpdate`: Optional boolean indicating if this replaces the entire plan (default: true)

- `setMode`: User switches the agent to a different operating mode. Fields:
  - `modeId`: The ID of the mode to switch to (e.g., 'ask', 'architect', 'code')
  - Maps to ACP `session/set_mode` method call (see session modes in `resources/acp-specs/docs/protocol/session-modes.mdx#setting-the-current-mode`)

- `enterMode` / `enterPlanMode`: Drive the agent into a mode via that agent's OWN
  **native** mechanism (slash command / launch flag / key chord / ACP set_mode),
  as opposed to `setMode` which always maps to the ACP `session/set_mode` call.
  This is the Agent-Capability-Model **CM0** event and it carries
  **agent-restriction metadata** so ONE scenario can serve MANY agents without
  per-agent duplication (see
  [Agent Capability Model](Agent-Capability-Model.md#mode-events)). Fields (all
  optional; on the payload map):
  - `modeId`: the target mode id (e.g. `plan`). For `enterPlanMode` this defaults
    to `plan` (the event is sugar for `enterMode { modeId: plan, requiresMode: plan }`).
  - `agents`: an allow-list of agent names/binaries; only these agents execute the
    event. Mutually exclusive with `exceptAgents`.
  - `exceptAgents`: a deny-list; every agent EXCEPT these executes the event.
  - `requiresMode`: a capability predicate; only agents whose `(agent, version)`
    resolves — against the capability model — to genuinely offering this mode
    execute the event. Defaults to `plan` for `enterPlanMode`.
  - **Skip-vs-fail semantics** during playback are those of
    [Agent Capability Model § Playback semantics](Agent-Capability-Model.md#playback-semantics):
    a benign recorded skip for an agent the restriction excludes, a hard failure
    for one that should offer the mode but cannot be driven into it. In the native-TUI
    recorder path the resolved native entry (e.g. Codex's Plan-mode entry) is
    injected into the recorder PTY before the scripted turn.

  ```yaml
  # Only Codex enters Plan mode (via its native mechanism) before the question;
  # any other agent, or an agent lacking plan mode, skips this as a no-op.
  - enterPlanMode:
      agents: [codex]
  ```

- `setModel`: User switches the LLM model during the session. Fields:
  - `modelId`: The ID of the model to switch to
  - **UNSTABLE**: Requires `unstable: true` in the ACP configuration. The ACP spec marks `session/set_model` as unstable and subject to removal/change (see `schema.unstable set_model` in `resources/acp-specs/docs/protocol/schema.unstable.mdx#session-set_model`).

- `agentToolUse`: Tool invocation with detailed execution flow. Fields:
  - `toolName`: Name of the tool being invoked
  - `args`: Tool-specific arguments object
  - `progress`: Array of `[milliseconds, message]` pairs for execution progress
    updates
  - `toolCallId`: Optional stable id for the tool call. The `LlmMockServer`
    sends the call under this id, and recognises the agent's result for it by
    the id rather than by its content. Required by `capture`.
  - `result`: Expected result string
  - `status`: Expected execution status. In real-agent tests the
    `LlmMockServer` checks it against the result the agent sends back:
    - `ok` (the default): a result that reports a failure (an `is_error`
      result, a non-zero exit, a failure sentence) stops playback with an
      error naming the call, rather than answering the next turn as if the
      call had worked;
    - `error`: the call is expected to fail; nothing is checked;
    - `any`: the scenario takes no position, because the test judges the
      outcome itself (a call into a sandbox that may or may not refuse it, a
      tool the test does not control). Nothing is checked.
  - `verbatim`: `true` sends the call under exactly `toolName` with exactly
    `args` (after placeholders are resolved), with no agent tool-profile
    mapping and no reconciliation against the tools the agent declared. It is
    how a scenario scripts a model that attempts a tool it was NOT offered (an
    adversarial or negative-control test that observes the agent refuse it),
    or a third-party tool (an MCP server's `mcp__<server>__<tool>`) whose name
    no profile knows. Without it a call to a tool the agent did not declare is
    not sent. Default `false`.
  - `capture`: A map of `NAME: REGEX`. Each name becomes a value a LATER
    scripted string can use as `${capture:NAME}` (see
    [Runtime Placeholders](#runtime-placeholders)): the first capture group of
    REGEX's first match in the result the agent sent back for this call (the
    whole match when REGEX has no group), as the live request carries it. This
    is how a scripted model cites a value a tool answered, which the scenario
    cannot know in advance. Requires `toolCallId`. Names match
    `[A-Za-z_][A-Za-z0-9_]*` and are unique across the scenario; REGEX uses
    the Rust `regex` crate syntax (<https://docs.rs/regex/latest/regex/#syntax>).
    A scenario that breaks any of these rules is refused at load.
  - `toolExecution`: Detailed tool execution specification (see below)
- `agentEdits`: File modification event with path and change metrics. Gets
  mapped to appropriate file editing tools for the target agent. Fields:
  - `path`: File path that was modified
  - `linesAdded`: Number of lines added
  - `linesRemoved`: Number of lines removed
- Tool-specific events (mapped to `agentToolUse` internally):
  - `runCmd`: Execute terminal/shell commands. Handled by the **Mock ACP Server** as ACP client terminal methods (`terminal/create`, `terminal/output`, `terminal/wait_for_exit`, `terminal/kill`). Fields: `cmd` (command string; `command` is accepted as an alias, and a `runCmd` with neither is refused rather than run as an empty shell),
    `cwd` (optional working directory), `timeout` (optional milliseconds),
    `description` (optional description), `run_in_background` (optional boolean). In passthrough mode (see `docs/archive/milestone-status/ACP.server.md`), the Mock ACP Server instructs the client to run a `show-sandbox-execution` command instead of executing directly, so the client’s sandbox/recorder performs the command while streaming output back via ACP terminal notifications.
  - `grep`: Search for patterns in files. Fields: `pattern`, `path`, `glob`
    (optional glob pattern), `output_mode` (optional:
    content/files_with_matches/count), `-B` (optional before context), `-A`
    (optional after context), `-C` (optional context), `-n` (optional line
    numbers), `-i` (optional case insensitive), `type` (optional file type),
    `head_limit` (optional result limit), `multiline` (optional multiline mode).
  - `readFile`: Read file contents. Fields: `path`, `encoding` (optional,
    defaults to utf-8), `offset` (optional line offset), `limit` (optional line
    limit).
  - `listDir`: List directory contents. Fields: `path`, `recursive` (optional
    boolean), `pattern` (optional glob pattern).
  - `find`: Find files by pattern. Fields: `path`, `name` (filename pattern),
    `type` (optional: file/dir).
  - `sed`: Stream editor operations. Fields: `expression`, `path`, `inplace`
    (optional boolean).
  - `editFile`: Edit file with exact string replacements. Fields: `path`,
    `old_string`, `new_string`, `replace_all` (optional boolean).
  - `writeFile`: Write content to file. Fields: `path`, `content`. For
    compatibility with scenarios transcribed from real agent traffic,
    `file_path` is accepted as an alias for `path` and `text` as an alias
    for `content`; `path` and `content` remain canonical and new scenarios
    MUST use them. A `writeFile` whose argument set yields no non-empty
    destination under either spelling is an ERROR: the write MUST NOT be
    dispatched, and the tool call MUST be reported to the session with
    status `failed`. It MUST NOT be dispatched with an empty path and
    reported as successful, which is what made a mis-keyed fixture
    undetectable.
  - `task`: Launch specialized agent for complex tasks. Fields: `description`,
    `prompt`, `subagent_type`.
  - `webFetch`: Fetch content from URL with AI analysis. Fields: `url`,
    `prompt`.
  - `webSearch`: Search the web for information. Fields: `query`,
    `allowed_domains` (optional array), `blocked_domains` (optional array).
  - `todoWrite`: Manage structured task lists. Fields: `todos` (array of todo
    objects).
  - `notebookEdit`: Edit Jupyter notebook cells. Fields: `notebook_path`,
    `cell_id` (optional), `new_source`, `cell_type` (optional), `edit_mode`
    (optional: replace/insert/delete).
  - `exitPlanMode`: Exit plan mode with summary. Fields: `plan`.
  - `bashOutput`: Retrieve output from background bash shell. Fields:
    `bash_id`, `filter` (optional regex).
  - `killShell`: Kill running background bash shell. Fields: `shell_id`.
  - `slashCommand`: Execute slash command. Fields: `command`.

#### User Action Events (`userActions`)

Simulated user interactions that drive the scenario forward.

- `userInputs`: Array of inputs with `relativeTime` using the new object form:
  - `relativeTime`: Absolute time in milliseconds from scenario start (post-`baseTimeDelta` accumulation)
  - `input`: string or array of content blocks (required)
  - `as`: optional participant id (see [Multi-Participant Session Events](#multi-participant-session-events)) identifying **who** sends the input — the owner, an invited co-driver, the Manager, etc. Omitted → the owner (today's behavior; back-compatible). The runner delivers through `Session::deliver(..., from: <participant>)`, so the agent receives it with that participant's attribution.
  - `_meta`: optional ACP meta to attach to the prompt request
  - `expectedResponse`: optional per-prompt assertion mirroring ACP `PromptResponse` (`sessionId`, `stopReason`, `usage`, optional `_meta`)
  - `target`: optional `tui|webui|cli` (defaults to all)
    This is the **only** way to send ACP `session/prompt` messages; the runner converts each entry to a `session/prompt` call in relativeTime order. Can run concurrently with agent events.

  Response assertions for the first prompt after a boundary belong on `sessionStart.expectedPromptResponse` (see below); per-entry `expectedResponse` covers subsequent prompts.

- `userEdits`: Simulate user editing files. Fields:
  - `patch`: Path to unified diff or patch file relative to the scenario folder.
- `userCommand`: Simulate user executing a command (not an agent tool call).
  Fields:
  - `cmd`: Command string to execute.
  - `cwd`: Optional working directory relative to the scenario.
- `userCancelSession`: Simulate user cancelling an ongoing agent operation.
  Maps to ACP `session/cancel` notification (see cancellation in `resources/acp-specs/docs/protocol/prompt-turn.mdx#cancellation`). No additional fields required.

All of the above accept an optional `as: <participantId>` (see below) to attribute
the action to a specific participant.

#### Multi-Participant Session Events

A session can receive actions from several **participants** — the owner, invited
human co-drivers and suggesters, the Manager, people in a bound channel, and peer
agents (see [Multi-Participant Sessions](Multi-Participant-Sessions.md),
[Session Sharing](Session-Sharing.md), and
[Cross-Agent and Human Messaging](Cross-Agent-Messaging.md)). Scenarios declare the
roster once and attribute each action with `as:`, so a single timeline can exercise
several humans (and agents) contributing to one session, including
propose-edit-submit moderation flows.

##### Declaring participants (top-level `participants`)

```yaml
participants:
  - id: alice # referenced by `as:` / `to:` in events
    kind: owner
    display: 'Alice'
  - id: bob
    kind: collaborator # invited human
    grant: drive # view | suggest | drive
    orgRole: contributor # optional org-context role (governs authority)
  - id: carol
    kind: collaborator
    grant: suggest
  - id: manager
    kind: manager
  - id: windows-builder
    kind: agent
    responsibility: 'os=windows' # a resource/capability this agent owns
  - id: dana
    kind: human # a person reachable only via Notification Routing
    orgRole: sre
```

`kind` ∈ `owner | collaborator | manager | channel | agent | human`. The owner is
implicit when omitted (the session launcher). Any participant referenced by `as:` or
`to:` in the timeline MUST be declared here.

##### Participant actions and their events

Each participant kind can carry out a specific set of actions; the table maps them to
timeline events.

| Participant                | Action it can carry out                         | Event                                   |
| -------------------------- | ----------------------------------------------- | --------------------------------------- |
| owner / driver             | send an instruction (drive)                     | `userInputs { as }`                     |
| owner                      | share / stop sharing the session                | `shareCreate` / `shareRevoke`           |
| owner or authorized driver | approve / edit-and-approve / dismiss a proposal | `suggestResolve`                        |
| owner                      | remove or downgrade a participant               | `participantControl`                    |
| collaborator (suggest)     | propose an instruction for approval             | `suggestPropose`                        |
| any grantee                | open (join) / close (leave) a share link        | `participantJoin` / `participantLeave`  |
| viewer (read-only)         | watch live / replay a completed run             | `viewerAttach` / `viewerDetach`         |
| Manager                    | send a Manager-marked instruction               | `userInputs { as: manager }`            |
| Manager                    | answer a parked question                        | `agentQuestion { answeredBy: manager }` |
| channel user               | say something in a bound room                   | (existing channel webhook events)       |
| agent under test           | message another agent or a person               | `agentMessageSend`                      |
| peer / resource agent      | message this session                            | `agentMessageSend { as: <peer> }`       |
| human recipient            | reply to an agent's message                     | `humanReply`                            |

##### Sharing and roster events

- `shareCreate`: mint a capability grant. Fields: `as` (minter; default owner), `mode`
  (`view|suggest|drive`), `scope` (`anyone_with_link|signed_in|org_members`), `ttl`
  (optional), `id` (optional handle other events reference). Maps to `POST
/api/v1/sessions/{id}/shares`.
- `shareRevoke`: revoke a grant. Fields: `as`, `grant` (a `shareCreate` `id`).
- `viewerAttach` / `viewerDetach`: a viewer opens/closes a shared read-only view.
  Fields: `as` (viewer), `mode` (`live|completed`), `via` (a `shareCreate` `id` or an
  anonymous token). Used to assert presence, replay-from-cursor, and redaction.
- `participantJoin`: a grantee opens a link and joins the roster. Fields: `as`, `via`
  (a `shareCreate` `id`) or `grant`. Emits the join announcement the agent should see.
- `participantLeave`: a participant's access ends. Fields: `as`.
- `participantControl`: an owner acts on the roster. Fields: `as` (owner),
  `participant`, `action` (`remove|downgrade`), `toMode` (for `downgrade`).

##### Moderated driving — propose / edit / submit

- `suggestPropose`: a suggester proposes a message. Fields: `as` (suggester), `input`
  (content), `id` (optional handle), `expectAutoApprove` (optional bool). The proposal
  enters the approval queue and is **not** delivered to the agent. Maps to `POST
/api/v1/sessions/{id}/suggestions`.
- `suggestResolve`: an approver resolves a pending proposal. Fields: `as` (approver),
  `proposal` (a `suggestPropose` `id`), `decision` (`approve | edit_and_approve |
dismiss`), `editedInput` (required for `edit_and_approve`), `reason` (optional, for
  `dismiss`). `approve` / `edit_and_approve` deliver the message with nested
  attribution `[from: <suggester> (suggested), approved by <approver>]`; `dismiss`
  never delivers. Maps to `POST /api/v1/sessions/{id}/suggestions/{sid}/{approve|dismiss}`.
- Auto-approval: when policy auto-approves (a role holding the grant, per the
  answering policy), omit `suggestResolve` and assert delivery directly; set
  `expectAutoApprove: true` on the `suggestPropose` for clarity.

##### Cross-agent and human messaging

- `agentMessageSend`: an agent sends a message to a recipient (the outbound `ah agent
command message` path). Fields: `as` (sender agent; default the session's agent),
  `to` (recipient descriptor — `capability` / `responsibility` / `role:` / id),
  `input`, `await` (bool), `category` (optional org-context category), `advisory`
  (bool), `id` (optional handle). When `as` names a peer/resource agent and `to` is
  the session under test, this simulates an **inbound** cross-agent message, delivered
  `[from: <sender> (agent)]` (or wrapped untrusted across a trust boundary).
- `humanReply`: a human recipient replies to an agent's message. Fields: `as` (the
  human), `replyTo` (an `agentMessageSend` `id`), `input`. The reply returns to the
  requesting session as an attributed `ChannelParticipant`.

##### Assertions for multi-participant flows

The `assert` event (see below) gains:

- `roster`: expected participants with `kind` / `grant` / state.
- `delivered`: the agent received a message whose attribution matches `{ from, kind,
trust, header?, envelope? }` — proving the prompt-engineering framing (M1).
- `suggestions`: pending / resolved proposals with their state.
- `audit`: expected audit records (`action`, `actor`, `grant`).
- `redacted`: fields/paths a viewer's stream MUST NOT contain.

These events follow the standard rule: **only the LLM and any external platform are
mocked; AH's delivery path, roster, approval queue, and audit run for real**, so a
propose-edit-submit scenario exercises the real `Session::deliver`, the real approval
pipeline, and the real attribution rendering.

<a id="supervision-fault-events"></a>

#### Test and Control Events

Events that control test execution and validation.

- `baseTimeDelta`: Advance logical time by specified milliseconds. Must be >= max
  time from concurrent events.
- `screenshot`: Ask harness to capture vt100 buffer with a label.
- `log`: Emit a harness log/message at the current timeline position (mapped to playback `log` events).
- `assert`: Structured assertions (see below).
- `complete`: Event indicating that the scenario task has completed
  successfully. This marks the session status as completed and triggers any
  completion logic.
- `sessionStart`: Boundary marker for `loadSession` functionality. Events before
  this marker are considered historical and are replayed during `session/load`.
  Events after this marker are streamed live after session loading completes.
  When `acp.capabilities.loadSession` is enabled the timeline MUST include exactly one
  `sessionStart` marker; conversely, scenarios that use `sessionStart` MUST advertise
  `loadSession` in their ACP capabilities. The loader partitions timeline events into
  historical (pre-boundary) and live (post-boundary) segments using this marker.
  Optional fields:
  - `sessionId`: The session ID to use for the ensuing `session/new` (or `session/load`) call; the Mock ACP Server uses this when responding to initialization/session setup.
  - `expectedPromptResponse`: Response assertions for the first `userInputs` after this boundary (e.g., `sessionId`, `stopReason`, `usage`).

#### Client-Side ACP Method Simulation Events

Execution model: the `AcpScenarioPlaybackAgent` (`mock-agent`) plays the **agent** role and will emit these ACP client-facing calls; the **test executor** plays the client and returns the responses defined in the event. Use these to exercise bidirectional flows without a real client UI.

- `agentFileReads`: Simulates file read operations from the agent. Takes a list of files to read and translates to one or more ACP `fs/read_text_file` method calls depending on the tool profile (e.g., when tools allow reading one file at a time, this will result in multiple separate calls).
  - `files[]`: Array of file read specifications:
    - `path`: Absolute file path to read
    - `expectedContent`: Expected file content to return (optional, for validation)
- `agentPermissionRequest`: Simulates an ACP `session/request_permission` flow where the **agent** sends the request and the **test executor** returns the user decision (see `request_permission` in `resources/acp-specs/docs/protocol/tool-calls.mdx#requesting-permission`):
  - `sessionId`: Target session ID (optional; default: current session)
  - `toolCall`: Minimal tool call context to include in the request (e.g., `{ toolCallId, title, kind }`)
  - `options[]`: Permission options to present, each with:
    - `id`: Unique identifier for the option
    - `label`: Human-readable label to display
    - `kind`: Permission kind (`allow_once`, `allow_always`, `reject_once`, `reject_always`)
  - `decision`: User decision simulated by the runner; object with:
    - `outcome`: `selected|cancelled` (matches ACP response outcome)
    - `optionId`: Required when `outcome=selected`; must match one of the provided `options`
  - `granted`: Boolean shorthand for decision (when true, selects the first `allow_once` option; when false, selects the first `reject_once` option). Cannot be used with `decision`.
- `agentQuestion`: Agent-agnostic event that makes the agent ask the user one or more questions and lets the harness automate the answer. It is translated at playback to each agent's concrete question mechanism (Claude `AskUserQuestion`, Codex `request_user_input`, Gemini `ask_user`, Cline `ask_followup_question`, or an approval/TUI flow), degrading unsupported fields per agent. See [Agent Question Automation](Agent-Question-Automation.md) for the full design and per-agent capability table. Fields:
  - `answeredBy`: Who answers the question — `human` (Input-Required flow) or `manager` (Manager Agent replying on the user's behalf). Default `human`. Any other value is rejected.
  - `timeoutMs`: Optional wait budget (ms) for the question to appear.
  - `questions[]`: 1–4 questions (the richest agents ask several at once; most ask one). Each question:
    - `id`: Optional stable identifier (Codex/ACP key answers by id; otherwise the prompt is the key).
    - `prompt`: The question text shown to the user (required).
    - `header`: Optional very-short chip label (agents that render a header show it; Claude/Codex cap it at ~12 chars).
    - `kind`: One of `free_form`, `single_choice`, `multi_choice`, `confirmation` (required). Only Claude/Gemini support `multi_choice`.
    - `placeholder`: Optional free-form input hint (Gemini).
    - `options[]`: Required for `single_choice`/`multi_choice`; **rejected** for `free_form`/`confirmation`. Each option:
      - `id`: Optional stable id (used by Codex/ACP; otherwise keyed by label).
      - `label`: Human-readable label (required, non-empty).
      - `description`: Optional longer description (Claude/Codex/Gemini render it).
      - `preview`: Optional example/artifact (Claude single-select only; dropped for other agents).
      - `recommended`: Optional recommendation hint; rendered per-agent as a label convention (no agent has a dedicated field), e.g. first option suffixed with "(Recommended)".
    - `expectedAnswer`: The answer the harness automates and asserts. Its shape must match `kind`:
      - `free_form` → `{ text: "…" }` (non-empty; no choice/confirm fields).
      - `single_choice`/`multi_choice` → exactly one of `{ optionIds: [...] }` or `{ optionLabels: [...] }` (always a list; `single_choice` selects exactly one; every selected id/label must exist among `options`).
      - `confirmation` → `{ confirm: true|false }` (no text/choice fields).

  > **Contract timeline event.** A synchronous, blocking `agentQuestion` is a
  > first-class category (distinct from an async feedback request): it parks the
  > session and is released only by delivering an answer via
  > [`Session::deliver`](Session-Lifecycle.md). In production, the park emits the
  > recorded contract event `SessionEvent::AgentQuestion`
  > (`crates/ah-rest-api-contract`) alongside `SessionEvent::SessionAwaitingInput`
  > (correlated by the same request id). The event carries the originating
  > request id, the question `kind` (`free_form` | `single_choice` |
  > `multi_choice` | `confirmation`), the `prompt`, and the `options` — mirroring
  > the `agentQuestion` fields above. This is the timeline event the inline
  > human-answer card (WebUI/TUI) renders and the analytics key off (an answered
  > blocking question resumes the session and, when the deliverer is the Manager,
  > is counted as a `manager_resume` prevented halt). See
  > [Agent Question Automation](Agent-Question-Automation.md)
  > §"Synchronous Blocking Questions vs. Async Feedback Requests".

- `merge`: Event indicating that this scenario session should be merged into
  the session list upon completion. When present, the scenario session will be
  marked as completed but remain visible in session listings. When omitted,
  completed scenarios are not shown in session listings.

#### Runtime Placeholders

Some values a scripted response has to carry are not known when the scenario
is written: a path the caller chose, a value a tool answered, a value the test
learns only after the agent has started. The `LlmMockServer` fills them in
from placeholders, resolved each time the response that holds them is served.
They apply to tool-call arguments (strings at any depth), to `agentEdits` paths
and contents, and to assistant text.

| Placeholder                       | Value                                                                                                                                                                                                                                                                       |
| --------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `${prompt_between:AFTER\|BEFORE}` | The text of the live prompt between the literals AFTER and BEFORE (the system prompt, then the user messages, then every `role: "system"` message). Claude Code's `Primary working directory: …` line, for example, is `${prompt_between:Primary working directory: \|\n}`. |
| `${match:NAME}`                   | A value a role's `promptContains` captured (see `roles`).                                                                                                                                                                                                                   |
| `${spawn_agent_id:CALL_ID}`       | The agent id a `spawn_agent` call returned.                                                                                                                                                                                                                                 |
| `${capture:NAME}`                 | What an earlier `agentToolUse`'s `capture` took from that call's result (see `agentToolUse`).                                                                                                                                                                               |
| `${var:NAME}`                     | NAME's value in the test server's variables file (below).                                                                                                                                                                                                                   |

A string is resolved in one pass, left to right: the value a placeholder
inserts (a tool's answer, a variable, a slice of the prompt) is never read
again as a placeholder, so captured data cannot smuggle a placeholder of its
own into the response.

`${capture:…}` and `${var:…}` take an optional `|json` suffix,
`${capture:NAME|json}`, which writes the value escaped as the inside of a JSON
string (without the quotes). A scripted file whose body is a JSON document
needs it, because a captured value may hold quotes, backslashes or newlines.

**Variables file.** `llm-api-proxy test-server --scenario-vars FILE` names a
file holding one JSON object of string (or number) values. The file is read
each time a response that uses `${var:…}` is served, so a test can write a
value it learns after the agent started (an id or a directory the system under
test created) before the turn that needs it. Replace the file atomically
(write a sibling, then rename it over), so a read never sees half of it. A
missing file holds no variables.

**A value that is not there yet.** A `${capture:NAME}` whose call has no result
in the live request yet, or whose result REGEX does not match, and a
`${var:NAME}` the variables file does not hold, are PENDING, not authoring
errors. The request is answered with a retryable error (HTTP 503, the client's
error shape, `retry-after: 1`, a message naming the placeholder), the scenario
cursor stays where it was, and the request does not count against the
"scenario exhausted" limit. The agent's own retry is answered with the same
turn once the value exists. This makes a variable a barrier: a test that writes
a file and then sets the variable naming it knows the agent reads the file only
after it exists. An agent that gives up retrying ends its turn on the error,
which a test observes as the turn never being answered.

Placeholders that are malformed (unterminated, an unknown kind, a `${capture:…}`
name no `capture` declares, a `${match:…}` name the role does not capture) and
a `${prompt_between:…}` the prompt does not satisfy are authoring errors, as
before: playback stops with an error naming the placeholder.

#### Test Server Request Log

`llm-api-proxy test-server --request-log FILE` appends one `request` entry per
request the server receives, and with `--log-responses` one `response` entry
per response, both carrying the request's `request_id`. `--log-body` adds the
full request body (`body`), `--minimize-logs` writes one JSON value per line.
Besides the `api_key` the session is keyed by, both entries carry
`api_key_sha256`, the lowercase hex SHA-256 of the API key the request arrived
with (the bearer token of `authorization`, else the `api-key` header, else
`x-api-key`), or `null` when it carried none. A test that checks which credential reached the
provider compares that digest with the digest of the key it expects, and need
not keep or print the key itself.

#### Model catalog

The test server's model catalog (`GET /models`, `GET /v1/models`) lists one
model by default: the agent's provider default (`grok`: the xAI default).
`llm-api-proxy test-server --catalog-model ID` (repeatable) lists `ID` after
it, for a client that runs only a model its catalog offers: Copilot CLI 1.0.105
given `--model` for a model its catalog did not list ran another one
(measured 2026-12-09). Each entry has the fields Codex reads; for
`--agent-type copilot` it also has those of a GitHub Copilot catalog entry
(`name`, `vendor`, `version`, `capabilities` of type `chat` with `limits` and
`supports`, `policy.state: enabled`, `model_picker_enabled`,
`supported_endpoints`).

The server also answers MiniMax's Anthropic-compatible Messages path,
`POST /anthropic/v1/messages`, as `POST /v1/messages`, so MiniMax Code on a
Token Plan key reaches it through the capture's redirect of the MiniMax hosts.

#### Antigravity CLI's experiment flags

For `--agent-type agy` the server answers Antigravity CLI's
`POST /v1internal:listExperiments` with one flag,
`{"experimentIds": [], "flags": [{"name": "enable-customization-kind-rule",
"boolValue": true}]}`. Antigravity CLI loads its rules and instruction files
(`AGENTS.md`, `~/.gemini/config/rules/*.md`, `.agents/rules/*.md`) only when
the answer turns that flag on: answered `{"experimentIds": []}`, agy 1.5.18
sent neither, and with the flag alone it sent both in its system instruction's
`<user_rules>` section, as it does on a Google sign-in (measured 2026-12-12 on
arch; Google's answer that day held 101 experiment ids and 784 flags, the
other `enable-customization-kind-*` flags among them). No other flag is sent
by default, so the server changes nothing else in what the agent does.

`--antigravity-experiment-flag NAME=BOOL` (repeatable) sets one flag of the
answer: a name in the default set takes the given value, any other name is
added. Answering the rule flag (`ANTIGRAVITY_RULE_FLAG`,
`crates/ah-domain-types/src/agent_config_delivery.rs`) `false` stands in for
a Google account without it, so a test can observe agy without its rules and
instruction files, and observe Agent Harbor's proxy turning the flag on in
the answer it relays
([Proxy-Delivery.md § Antigravity CLI's experiment flag](Shared-Agent-Configuration/Proxy-Delivery.md#antigravity-clis-experiment-flag),
SAC-AREQ8).

#### Tool Execution Details (`toolExecution`)

A new event type that provides detailed, timed tool execution output for
simulation mode. This allows the mock REST API server to stream realistic tool
execution events without actually executing tools.

- `toolExecution`: Detailed tool execution specification within `agentToolUse`.
  Fields:
  - `startTimeMs`: Execution start time relative to the tool use event
  - `events`: Array of execution events with timing and output:
    - `type`: `stdout|stderr|progress|completion`
    - `timeMs`: Time offset from execution start
    - `content`: Output content or progress message
    - `exitCode`: Final exit code (for completion events)

  Legacy timeline shapes (top-level `think`, `agentToolUse`, `agentEdits`, or
  `assistant` events; type-tagged timeline objects) are **not supported**.

- **expect**:
  - `exitCode`: Expected process exit code.
  - `artifacts[]`: File/glob expectations after run.

### Assertions

Assertions verify that the expected outcomes of previous responses have been met. They execute **before the next response is returned** only in the `LlmMockServer` in order to ensure filesystem state and other conditions are validated after the expected actions of the agent in handling a previous llmResponse.

- `assert.fs.exists[]`: Paths that must exist.
- `assert.fs.notExists[]`: Paths that must not exist.
- `assert.text.contains[]`: Strings expected in terminal buffer (normalized).
- `assert.json.file`: `{ path, pointer, equals }` JSON pointer equality for structured files.
- `assert.git.commit`: `{ messageContains: "..." }` simple commit message checks.

Runners MAY extend assertions; unknown keys are ignored with a warning.

### Unified Timeline Model

Scenarios use a unified timeline containing all events (agent actions, user inputs, assertions, screenshots, etc.):

- **Timeline Progression**: Time advances through `baseTimeDelta` events, establishing absolute relativeTimes.
- **Delta Timing**: Event-internal timing values are millisecond deltas from the current timeline position; encoders MUST emit ACP messages in non-decreasing absolute relativeTime order to preserve streaming semantics.
- **Agent Events** execute sequentially and consume time based on their millisecond values.
- **User Events** (userInputs, userEdits, userCommand) can execute concurrently with agent events.
- **Test Events** (assert, screenshot) execute at specific timeline points.
- **Time Advancement** (`baseTimeDelta`) ensures proper synchronization: `baseTimeDelta >= max(time_from_concurrent_events)`; runners MUST reject timelines that would produce decreasing ACP message relativeTimes.

### Event Execution by Component and Testing Mode

The scenario format supports three distinct testing modes, each processing different combinations of timeline events through specific components. Below are detailed specifications for how each component handles events in each mode.

#### ACP Direction of Events (clarification)

Each event maps to an ACP role. Use this table as the source of truth when wiring tests/harnesses:

| Event                                                                     | ACP mapping                                          | Originator     | Notes                                                                                                           |
| ------------------------------------------------------------------------- | ---------------------------------------------------- | -------------- | --------------------------------------------------------------------------------------------------------------- |
| `initialize`                                                              | `initialize` request/response                        | Client → Agent | Client sends capabilities; agent responds with capabilities                                                     |
| `sessionStart`                                                            | Drives `session/new` vs `session/load` boundary      | Client → Agent | Pre-boundary events are historical replay; post-boundary are live                                               |
| `userInputs`                                                              | `session/prompt`                                     | Client → Agent | Carries content blocks/meta; `expectedResponse` asserts first post-boundary prompt                              |
| `userCancelSession`                                                       | `session/cancel`                                     | Client → Agent | Agent must return `stopReason=cancelled` for the affected prompt                                                |
| `llmResponse` (assistant/think)                                           | `session/update` AgentMessageChunk/AgentThoughtChunk | Agent → Client | Agent streams content/meta                                                                                      |
| `agentToolUse`                                                            | Tool call lifecycle                                  | Agent → Client | Agent initiates tool call (often terminal/fs); **client executes tool and streams output/results per scenario** |
| `agentEdits`                                                              | Tool call update (file edit content)                 | Agent → Client | Represents edits produced by the agent                                                                          |
| `agentPlan`                                                               | `session/update` Plan                                | Agent → Client | Plan entries with priority/status                                                                               |
| `agentPermissionRequest`                                                  | `session/request_permission`                         | Agent → Client | Client replies; unexpected extra requests are errors                                                            |
| `agentQuestion`                                                           | Per-agent question tool / approval / TUI             | Agent → Client | Agent asks; harness automates the `expectedAnswer` (translation is Agent-Question-Automation M1)                |
| `agentFileReads`                                                          | `fs/read_text_file`                                  | Agent → Client | Client replies with scripted content                                                                            |
| `setMode`                                                                 | `session/set_mode`                                   | Client → Agent | Mode changes originate from the client                                                                          |
| `setModel` (unstable)                                                     | `session/set_model`                                  | Client → Agent | Unstable/opt-in                                                                                                 |
| `log`, `assert`, `complete`, `status`, `advanceMs`, `merge`, `screenshot` | Harness-only                                         | Harness        | Not ACP messages                                                                                                |

Key clarifications:

- `agentToolUse`: the **agent** creates the tool call and any terminal/fs requests; the **client** (test harness) returns results. In `AcpScenarioPlaybackAgent` mode there are three patterns: (1) fully simulated clients return the scripted execution/result from the scenario, (2) clients may actually run tools and stream real output back, or (3) ACP server mode (see ACP.server.status.md) asks the client to launch `ah show-sandbox-execution "<cmd>" --id <exec_id>` as a follower terminal so Harbor’s recorder streams the real sandboxed run. When testing real agents (non-ACP playback), `agentToolUse` is only used to seed tool-use suggestions inside `llmResponse` from the `LlmMockServer`.
- `setMode`/`setModel`: these are **client-originated** ACP methods, not agent notifications.
- `userCancelSession`: the client sends `session/cancel`; the agent must return `stopReason=cancelled` for that prompt turn.

#### 1. `AcpScenarioPlaybackAgent` Integration Tests

In this mode, the Agent Harbor CLI/TUI/WebUI is tested end-to-end using the
`AcpScenarioPlaybackAgent` (playback agent) that replays scripted tool calls while executing real tools
to produce actual side-effects in the test environment. The test executor
simulates user interactions, and the playback agent handles both LLM response
simulation and tool execution.

**`AcpScenarioPlaybackAgent` Component (`mock-agent` binary):**

- **Configuration**: Reads the `acp` section of the scenario file to determine how to launch and configure itself:
  - Uses `acp.capabilities` to advertise specific ACP capabilities during initialization (loadSession, prompt content types, MCP transport support)
  - Uses `acp.cwd` as the working directory for the ACP session
  - Uses `acp.mcpServers` to configure MCP server connections
  - These configuration values are interpreted only by the test runner, which uses them to decide how to launch the `mock-agent` process with appropriate CLI parameters
- Processes `llmResponse` events by printing thinking and assistant messages
  directly to the terminal/console to simulate LLM API responses (no actual LLM
  API calls are made)
- Executes all `agentActions` events (`agentToolUse`, `agentEdits`, and
  individual tool events like `runCmd`, `grep`, `readFile`, etc.) by actually
  invoking the corresponding tools and modifying the test workspace
- For `agentToolUse` events, executes the specified tool with real arguments and
  captures actual results, comparing them against expected `result` and `status`
  fields for validation
- For `agentEdits` events, performs actual file modifications in the test
  workspace and verifies the changes match the expected line counts
- When `--checkpoint-cmd` is provided, executes the checkpoint command
  (typically `ah agent fs snapshot`) after each tool execution and file edit
  completes
- Skips `toolExecution` details entirely since it executes real tools and
  captures real output

**Mock API Server (Agent Harbor REST API):**

- Not used in playback agent integration tests (server mode is `none`)
- All interactions happen directly through the CLI/TUI components

**`LlmMockServer`:**

- Not used in playback agent integration tests (the playback agent simulates LLM
  responses internally)

**Test Executor:**

- Processes all `userActions` events (`userInputs`, `userEdits`, `userCommand`)
  by simulating actual user interactions with the CLI/TUI interface
- For `userInputs`, sends keystrokes to the running CLI/TUI process
- For `userEdits`, applies the specified patches to files in the test workspace
- For `userCommand`, executes shell commands in the test environment
- Handles test control events (`baseTimeDelta`, `screenshot`, `assert`) by
  controlling timing, capturing screenshots, and validating assertions
- Executes `complete` and `merge` events by modifying an in-memory database
  instance created for each test

**Event Processing Summary:**

- `llmResponse` → `AcpScenarioPlaybackAgent` (simulated output only, including error responses)
- `agentActions` → `AcpScenarioPlaybackAgent` (real execution)
- `userActions` → Test Executor (simulated user interactions)
- Test/Control events → Test Executor

#### 2. Real-Agent Integration Tests

In this mode, actual coding agents (Claude Code, Codex, etc.) are tested against
the Agent Harbor infrastructure. The `LlmMockServer` provides deterministic
responses while the real agents execute actual tools. This validates that real
agents correctly interpret the output of the `LlmMockServer` and that they are
properly set up to create FS snapshots after each edit and tool use.

**`AcpScenarioPlaybackAgent` Component:**

- Not used in real-agent integration tests

**Mock API Server (Agent Harbor REST API):**

- May be used if testing WebUI components, but typically not involved in
  CLI-focused real-agent tests
- If used, streams session events based on real agent activity rather than
  scenario events

**`LlmMockServer`:**

- Processes `llmResponse` events and converts them into proper API responses for
  the target LLM API style (OpenAI or Anthropic)
- Groups thinking, assistant text, and tool use events into single API responses
  with correct coalescing
- Converts responses to streaming format when clients request streaming
- Validates that real agents send correct tool definitions matching the expected
  tools profile
- In strict validation mode, fails immediately on unexpected tools to catch
  integration issues
- Skips all `agentActions` and `userActions` events entirely (these are handled
  by the real agent and test executor)

**Test Executor:**

- Processes `userActions` events by sending actual input to the running real
  agent process
- For `userInputs`, simulates user keystrokes to the agent interface
- For `userEdits`, applies patches to the workspace
- For `userCommand`, executes shell commands that affect the agent environment
- Handles test control events for timing, screenshots, and assertions
- The real agent processes its own tool executions and file edits based on
  scripted LLM responses from the `LlmMockServer`

**Real Agent Behavior:**

- Receives `llmResponse` events through the `LlmMockServer`
- Interprets assistant messages and thinking (if exposed by API style)
- Executes tools based on tool use instructions in LLM responses
- Performs file edits as directed by the scenario
- Produces real side-effects that are validated by assertions

**Event Processing Summary:**

- `llmResponse` → `LlmMockServer` (converted to real API responses for the
  agent, including error responses)
- `agentActions` → Real Agent (executes actual tools and file operations)
- `userActions` → Test Executor (simulates user interactions with real agent)
- Test/Control events → Test Executor

#### 3. Simulation Mode (`TuiScenarioPlayer`)

In this mode, the `TuiScenarioPlayer` (or mock Agent Harbor REST API server) fully simulates complete
coding sessions by streaming pre-scripted events without executing any actual
tools. This is used for UI testing, demonstrations, and validating the REST API
event streaming behavior with realistic timing.

**`AcpScenarioPlaybackAgent` Component:**

- Not used in simulation mode

**Mock API Server (Agent Harbor REST API):**

- Processes all timeline events and converts them into SSE event streams for the
  REST API
- For `llmResponse` events, creates appropriate SSE events with thinking traces,
  assistant messages, and tool use notifications
- For `agentActions` events, simulates tool execution by streaming realistic
  progress events based on `toolExecution` details within `agentToolUse` events
- Uses the detailed `toolExecution.events` array to stream timed stdout/stderr
  output, progress messages, and completion events
- For `agentEdits` events, streams file modification notifications with change
  metrics
- Processes `userActions` events by streaming simulated user interaction events
- Handles all test control events (`baseTimeDelta`, `screenshot`, `assert`) for
  timing control and validation
- Maintains accurate event timing and sequencing to simulate realistic session
  flow
- Does not execute any actual tools or modify files - everything is event
  streaming only

**`LlmMockServer`:**

- Not used in simulation mode (simulation happens at the REST API level)

**Test Executor:**

- May be used to simulate a streamed events sessions with a remote Agent Harbor REST server
- Doesn't process `assert` events in this mode as real-side effects are not produced.
- Handles `screenshot` events if testing visual components

**Event Processing Summary:**

- `llmResponse` → Mock API Server (streamed as SSE events, including error events)
- `agentActions` → Mock API Server (simulated execution via `toolExecution`
  details)
- `userActions` → Mock API Server (streamed as user interaction events)
- Test/Control events → Mock API Server and Test Executor

**Example Timeline:**

````yaml
timeline:
  # LLM Response Events - API level interactions
  - llmResponse:
      - think:
          - relativeTime: 500
            content: 'I need to examine the current code first'
          - relativeTime: 300
            content: 'Let me check what functions exist...'
      - assistant:
          - relativeTime: 200
            content: 'Let me search for function definitions in the codebase.'

  # Agent Action Events - Tool executions and file operations
  - agentToolUse:
      toolName: 'grep'
      args:
        pattern: 'def'
        path: '.'
        glob: '*.py'
      progress:
        - [200, 'Searching for function definitions...']
      result: 'main.py:1:def main():'
      status: 'ok'
      # Detailed execution for simulation mode
      toolExecution:
        startTimeMs: 0
        events:
          - type: 'stdout'
            timeMs: 50
            content: 'Searching for pattern "def" in Python files...'
          - type: 'stdout'
            timeMs: 150
            content: 'main.py:1:def main():'
          - type: 'completion'
            timeMs: 200
            exitCode: 0

  - agentEdits:
      path: 'main.py'
      linesAdded: 3
      linesRemoved: 0

  # User Action Events - Simulated user interactions
  - userInputs:
      - [200, 'some input'] # 200ms
      - [400, 'more input'] # 400ms, concurrent with agent actions
    target: 'tui'

  # Test and Control Events
  - assert:
      fs:
        exists: ['main.py']
  - screenshot: 'after_edits'
  - baseTimeDelta: 1000 # Must be >= max concurrent event times

**Example with Error Response:**

```yaml
timeline:
  # LLM response that generates an error
  - llmResponse:
      - error:
          errorType: 'rate_limit_exceeded'
          statusCode: 429
          message: 'Rate limit exceeded. Please try again later.'
          retryAfterSeconds: 60
````

**Example with Tool Execution Details (Simulation Mode):**

```yaml
timeline:
  # LLM response instructing tool use
  - llmResponse:
      - think:
          - [300, 'The user wants me to run tests']
      - assistant:
          - relativeTime: 100
            content: 'Running the test suite to check for any issues.'

  # Detailed agent action with realistic execution simulation
  - agentActions:
      - agentToolUse:
          toolName: 'runCmd'
          args:
            cmd: 'npm test'
            cwd: '.'
          result: 'Test suite passed'
          status: 'ok'
          toolExecution:
            startTimeMs: 0
            events:
              - type: 'stdout'
                timeMs: 100
                content: '> npm test\n'
              - type: 'stdout'
                timeMs: 500
                content: '> jest\n'
              - type: 'stdout'
                timeMs: 800
                content: 'PASS src/App.test.js\n'
              - type: 'stdout'
                timeMs: 850
                content: 'PASS src/utils.test.js\n'
              - type: 'stdout'
                timeMs: 900
                content: 'Test Suites: 2 passed, 2 total\n'
              - type: 'stdout'
                timeMs: 905
                content: 'Tests: 15 passed, 15 total\n'
              - type: 'completion'
                timeMs: 950
                exitCode: 0

  # User interaction during execution
  - userActions:
      - userInputs:
          - [700, 'q'] # User presses 'q' during test execution
        target: 'tui'

  - baseTimeDelta: 1000
```

**Timing Rules:**

- **Timeline Progression**: Time advances through `baseTimeDelta` events, which set the
  absolute relativeTime for subsequent events
- **Delta Timing**: Numeric time values within event blocks (thinking pairs,
  progress updates, tool execution events, etc.) are millisecond deltas from
  the absolute relativeTime established by the most recent `baseTimeDelta` event
- Agent events never overlap (sequential execution)
- User and test events can execute concurrently with agent events
- `baseTimeDelta` ensures proper synchronization: `baseTimeDelta >= max(time_from_concurrent_events)`
- Millisecond precision allows deterministic replay

### Screenshot Integration

- `screenshot`: Event in the timeline that asks the harness to capture a screenshot of the terminal buffer.
- The harness stores screenshots under a directory that includes both scenario and terminal profile identifiers (see Screenshot Paths) and includes their paths in the report.

### FS Snapshot Integration

- **FS snapshots** (filesystem snapshots for time travel) are taken by executing the `ah agent fs snapshot` command during agent execution.
- Unlike screenshots (using `screenshot`), FS snapshots preserve filesystem state at specific points in time for later restoration.
- FS snapshots are triggered programmatically by agents or manually via CLI commands, not through scenario step definitions.

### Screenshot Paths (Scenario × Terminal)

- Screenshot directory scheme:
  - `target/tmp/<runner>/<scenarioName>/<terminalProfileId>/screenshots/<label>.golden`
  - `terminalProfileId` is taken from the terminal config `name` if present; otherwise computed as `<width>x<height>`.
- Log directory scheme (example):
  - `target/tmp/<runner>/<scenarioName>/<terminalProfileId>/<relativeTime>-<pid>/`

### Conventions

- All paths are relative to the temporary test workspace root unless prefixed with `/`.
- Shell tokens in `ah.flags[]` are not re‑parsed; runners pass them verbatim.
- Time values are in milliseconds; millisecond precision enables deterministic scenario replay.
- Agent events execute sequentially; user and test events can execute concurrently with agent events.
- `baseTimeDelta` values must account for all concurrent activity to maintain proper synchronization.

### ACP Agent Testing Extensions

The scenario format includes special support for testing ACP (Agent Client Protocol) agents through the `acp` configuration section and enhanced content handling:

#### Example: ACP Capability Negotiation Test

```yaml
name: acp_capability_negotiation_test
tags: ['acp', 'capabilities']

acp:
  capabilities:
    loadSession: false
    promptCapabilities:
      image: true
      audio: false
      embeddedContext: true
    mcpCapabilities:
      http: true
      sse: false
  cwd: '/tmp/test-workspace'
  mcpServers:
    - name: 'filesystem'
      command: '/usr/local/bin/mcp-server-filesystem'
      args: ['/tmp/test-workspace']
      env: []

timeline:
  # Test initialization handshake (capabilities configured via scenario file)
  - initialize:
      protocolVersion: 1
      clientCapabilities:
        fs:
          readTextFile: true
          writeTextFile: true
        terminal: true
      clientInfo:
        name: 'test-client'
        version: '1.0.0'
    expectedResponse:
      protocolVersion: 1
      agentCapabilities:
        loadSession: false
        promptCapabilities:
          image: true
          audio: false
          embeddedContext: true
        mcpCapabilities:
          http: true
          sse: false

  # Test rich content prompt (sent via first userInputs)
  - sessionStart:
      expectedPromptResponse:
        sessionId: 'test-session-123'
  - userInputs:
      - relativeTime: 0
        input:
          - type: 'text'
            text: 'Analyze this image and describe what you see:'
          - type: 'image'
            mimeType: 'image/png'
            path: 'images/test-diagram.png'

  # Test client-side ACP method simulation
  - agentFileReads:
      files:
        - path: '/tmp/test-workspace/main.py'
          expectedContent: "print('Hello, World!')"
  - agentPermissionRequest:
      toolCall:
        toolCallId: 'perm-1'
        title: 'file_write'
        kind: 'fs/write_text_file'
      options:
        - id: 'allow'
          label: 'Allow once'
          kind: 'allow_once'
        - id: 'deny'
          label: 'Deny once'
          kind: 'reject_once'
      granted: true

  - complete: true
```

#### Example: LoadSession with SessionStart Boundary

```yaml
name: 'session_with_history'
tags: ['acp', 'loadsession']

acp:
  capabilities:
    loadSession: true
    promptCapabilities:
      image: false
      audio: false
      embeddedContext: false
    mcpCapabilities:
      http: false
      sse: false

timeline:
  # Historical events (replayed during session/load)
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "I'll create a simple Python script for you."
  - agentToolUse:
      toolName: 'runCmd'
      args:
        cmd: 'echo "print(\\"Hello, World!\\")" > hello.py'
      result: 'File created'
      status: 'ok'
  - agentEdits:
      path: 'hello.py'
      linesAdded: 1
      linesRemoved: 0

  # Session boundary - everything before this is historical
  - sessionStart

  # Live events (streamed after session/load completes)
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Now let's modify the script to be more interesting."
  - agentToolUse:
      toolName: 'runCmd'
      args:
        cmd: 'echo "print(\\"Hello from loaded session!\\")" > hello.py'
      result: 'File updated'
      status: 'ok'

  - complete: true
```

When `session/load` is called with this scenario's name, the `AcpScenarioPlaybackAgent` (`mock-agent`) will:

1. Replay all events before `sessionStart` as historical conversation
2. Continue streaming events after `sessionStart` as live activity

#### Example: Agent Question (single-choice, answered by the Manager)

```yaml
name: 'agent_question_single_choice'
tags: ['agent-question']

timeline:
  - userInputs:
      - relativeTime: 0
        input: 'Add authentication to the API.'
  - agentQuestion:
      answeredBy: manager
      timeoutMs: 30000
      questions:
        - id: auth_method
          prompt: 'Which auth method should we use?'
          header: 'Auth method'
          kind: single_choice
          options:
            - id: jwt
              label: 'JWT'
              description: 'Stateless; good for APIs'
              preview: 'Authorization: Bearer <token>'
              recommended: true
            - id: session
              label: 'Session cookies'
              description: 'Server-side session state'
          expectedAnswer:
            optionIds: [jwt]
  - complete: true
```

#### Example: Agent Question (multiple questions: multi-choice + confirmation)

```yaml
name: 'agent_question_multi'
tags: ['agent-question']

timeline:
  - agentQuestion:
      questions:
        - prompt: 'Which languages should the SDK target?'
          kind: multi_choice
          options:
            - label: 'Rust'
            - label: 'TypeScript'
            - label: 'Python'
          expectedAnswer:
            optionLabels: ['Rust', 'TypeScript']
        - prompt: 'Should we enable anonymous telemetry?'
          kind: confirmation
          expectedAnswer:
            confirm: false
  - complete: true
```

#### Example: Agent Question (free-form)

```yaml
name: 'agent_question_free_form'
tags: ['agent-question']

timeline:
  - agentQuestion:
      answeredBy: human
      questions:
        - prompt: 'What should the new service be named?'
          kind: free_form
          placeholder: 'e.g. billing-api'
          expectedAnswer:
            text: 'billing-api'
  - complete: true
```

### Session-state scenarios

Session-state scenarios prove the session activity state of
[Session-Activity-States.md](Session-Activity-States.md) at every step
(NI-AREQ2). They are a separate file kind with their own schema, in
`tests/scenarios/session-state/`, loaded by
`ah_scenario_format::session_state::SessionStateScenario`. A file is:

```yaml
name: background_subagent_outlives_the_turn # equals the file name
agent: claude-code # the agent whose signals the steps use
description: optional prose
steps:
  - hook: Stop
    expect: { state: waiting_on_background, needsInput: false, checkpoint: false, subAgents: 1 }
```

Each step holds exactly one action and an `expect`:

| Action                                          | Meaning                                                                                                                                                  |
| ----------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `hook: <event>`                                 | the agent runs `UserPromptSubmit`, `Stop`, `SubagentStop` or `Notification`; at a `Stop` the screen returns to the idle prompt unless a question is open |
| `transcript: { [in: <agentId>,] <entry> }`      | the agent appends to its main transcript, or with `in` to that sub-agent's transcript                                                                    |
| `screen: idle_prompt \| question \| permission` | the screen changes                                                                                                                                       |
| `advance: <duration>`                           | the clock advances (`5s`, `31m`, `2h`, or milliseconds)                                                                                                  |
| `agentExit: {}`                                 | the agent process exits                                                                                                                                  |

The clock advances one second before every step, so steps happen in order
in time. A `transcript` step may carry `writtenBefore: <duration>`: its
lines are stamped that long before the step, as when a line written before
a `Stop` hook is read after it.

Transcript entries, rendered by `ClaudeTranscript` as the lines Claude Code
2.1.312 writes: `userPrompt { origin }` (a meta line for origins other than
`human` and `task-notification`), `metaPrompt { text }`, `localCommand
{ name }`, `interrupt {}`, `sendMessageResumed { agentId }`, `wakeupFires
{}`, `compactSummary {}`, `apiError {}`, `turnDuration {}` (the `system`
`turn_duration` line that ends a turn), `toolResultInterrupted
{ toolUseId }`, `asyncAgentLaunched { agentId,
description }`, `toolCall { toolUseId, name }`, `toolResult { toolUseId }`,
`backgroundCommand { taskId, command, auto }`, `monitor { taskId,
timeoutMs, persistent }`, `scheduleWakeup { inSeconds }`,
`taskNotification { taskId, status }` (without `status`, a Monitor event),
`taskStop { taskId }`, `dequeue { reason }` and `assistantText { text }`;
`scheduleWakeup` also takes `stopped`.

`expect.state` is required (`idle`, `working`, `waiting_on_background`,
`waiting_on_operator`, `ended`). `needsInput`, `checkpoint`, `subAgents`,
`toolExecutions`, `background`, `watchers`, `schedules` and `queuedInput`
are checked when given. A `needsInput` that contradicts the state is a load
error, as is a step with no `expect`.

### Fleet scenarios (FES-M0)

> **Status:** ✓ Approved by the operator, 2026-11-26. Not implemented yet:
> FES-M1 of `milestones/2026-11-03-Front-End-Surfaces.milestones.org` builds
> it. Design: it serves FES-AREQ9 and FES-AREQ10
> ([Session-Lifecycle.md](Session-Lifecycle.md#every-session-on-the-lifecycle-feed-fes-m0))
> by letting front-ends test those behaviors against the mock server.
>
> OPERATOR DIRECTION (2026-11-26, Note 349): fleet scenarios approved.

A **fleet scenario** describes several sessions, each with its own timeline,
and the fleet-level events around them, so a front-end's tests can watch a
fleet appear, change and need input without a real server or real agents. The
mock server plays it (`mock_server --scenario <file>`); the front-end talks to
the mock exactly as it would to a server.

Fleet scenarios are a separate file kind, like session-state scenarios, under
`tests/scenarios/fleet/`, loaded by `ah_scenario_format` as `FleetScenario`. A
file is:

```yaml
name: three_front_ends_one_waits # equals the file name
description: optional prose
sessions:
  - id: s-webui
    originFrontEnd: webui
    startAtMs: 0
    agent: mock
    timeline: [] # the single-session timeline format above, unchanged
  - id: s-lite
    originFrontEnd: ah-lite
    direct: true # registered as a direct session, not created by the server
    startAtMs: 1500
    timeline: []
  - id: s-tui
    originFrontEnd: tui
    startAtMs: 3000
    timeline: []
fleet:
  - [4000, { statusChanged: { session: s-webui, status: completed } }]
  - [5000, { inboxItem: { session: s-tui, kind: agent_question, text: 'Use the v2 API?' } }]
  - [9000, { sessionRemoved: { session: s-lite } }]
```

- **One clock.** The fleet has one clock in milliseconds from the start of
  playback. A session's `startAtMs` is when it appears (on
  `GET /api/v1/sessions` and as `session_created` on the lifecycle feed), and
  its timeline's times count from then. `GET /__mock__/state` reports the fleet
  clock, so a test can wait for a point in the fleet rather than for wall time.
- **Fleet events** are `[atMs, event]` pairs: `sessionStarted` (a session
  started elsewhere, for a session listed with `startAtMs` omitted),
  `statusChanged`, `sessionRemoved`, `inboxItem` (added, with `kind` and
  `text`) and `inboxItemAnswered`. Later milestones add their own
  (initiative progress, FES-M3; test-run events, FES-M6) without changing these.

  <!-- cspell:ignore inboxitemanswered (the issue file's name) -->

  _Proposed amendment 2026-11-30 (issue
  `2026-11-28-a-fleet-scenarios-inboxitemanswered-leaves-the-question-waiting-in-the-mocks-inbox`):
  `inboxItemAnswered` answers the question the session's `inboxItem`
  asked, as a person's answer does. The session receives the answer as its
  input and runs on. Its item leaves `GET /api/v1/inbox`, and
  `GET /api/v1/inbox/events` names it in `left`. Until this amendment the
  mock only set the session `running`. A question outlives its agent's run,
  so the item stayed listed. The mock's inbox follows the events a scenario
  plays, as a server's does, so its feed moves as items arrive and leave._

- **Compatibility.** Every existing scenario stays valid and is not a fleet
  scenario. The loader accepts a fleet scenario only from a file with a
  `sessions:` list; a fleet of one session with no `fleet:` events plays as that
  session's scenario does today.
- A load error names the file and the entry: an unknown session id in a fleet
  event, two sessions with one id, an event before its session starts, or a
  `direct` session without an `originFrontEnd`.

### References

- CLI behaviors and flow: [CLI.md](CLI.md)
- TUI testing approach: [TUI-Testing-Architecture.md](TUI-Testing-Architecture.md)
- CLI E2E plan: [Testing-Architecture.md](Testing-Architecture.md)
- Terminal config format: [Terminal-Config.md](Terminal-Config.md)
- Existing example scenario: `tests/scenarios/realistic/realistic_development_scenario.yaml` (comprehensive timeline-based scenario with ~30-second execution)
- REST API behavior: [REST-Service/API.md](REST-Service/API.md)
- Shared playback crate: [`crates/ah-scenario-format`](../crates/ah-scenario-format)

### Reference Implementations

- `crates/ah-scenario-format/` – Rust crate with the Scenario-Format structs, YAML loader, Levenshtein matcher, and playback iterator reused by the TUI mock dashboard, the Rust mock REST server, and the LLM API proxy.
- `crates/ah-rest-server/src/bin/mock_server.rs` – Native mock REST server that accepts `--scenario <file|dir>` (repeatable) and `--scenario-speed <float>` to select fixtures and scale their playback timelines.
- `crates/llm-api-proxy/` – Uses the same crate to drive deterministic Anthropic/OpenAI mock responses, ensuring parity with the REST mock server.

### Scenario Selection & Playback Controls

- **Scenario discovery:** When multiple Scenario-Format files are provided (via `--scenario DIR` or configuration), the runtime uses Levenshtein distance between the incoming task prompt (or any `x-scenario-prompt` header for LLM proxy requests) and each scenario’s **effective initial prompt**, computed as the first `userInputs` after `sessionStart` (if present) or otherwise the first `userInputs` in the timeline. Explicit `x-scenario-name` headers or CLI overrides still take precedence.
- **Speed scaling:** Every timeline delay (`think`, `assistant`, `progress`, `toolExecution`, and `baseTimeDelta` entries) is multiplied by the `scenario-speed` factor (defaults to `1.0`). Values < 1.0 speed up playback; values > 1.0 slow it down. Current implementations clamp the multiplier to a minimum of `0.01` to avoid zero-duration events.
- **SSE catch-up:** The Rust mock REST server persists emitted events and replays the complete history to new SSE subscribers before streaming live updates, so clients that connect mid-scenario still receive a consistent timeline.
  **Mock ACP Server (ACP client test mode):**

- Translates scenario events into ACP messages sent to the client under test.
- For `runCmd` tool events, issues ACP terminal method calls so the client executes the command in its sandbox. In passthrough mode (see `docs/archive/milestone-status/ACP.server.md`), it asks the client to invoke a `show-sandbox-execution` command so the client’s sandbox/recorder performs the command and streams output back via ACP terminal notifications.
- Handles `agentPermissionRequest` by sending `session/request_permission` and returning the scripted user decision.
- Handles `agentFileReads` by issuing ACP filesystem client calls (potentially multiple calls depending on tool profile).
- Uses `sessionStart.sessionId` and `expectedPromptResponse` to craft the `session/new` (or `session/load`) response and validate the first prompt turn after the boundary.
