This template defines the information we collect for each agentic coding tool supported by Agent Harbor. Usually this can be obtained from `--help` screens and the tool's documentation.

> **Authoritative supported set.** The canonical list of agents Agent Harbor
> ships a native launcher for is the `AgentSoftware` enum
> (`crates/ah-domain-types/src/agent.rs`) — the variants whose
> `has_direct_launcher()` is true: **Codex, Claude, GitHub Copilot CLI, Gemini,
> OpenCode, Qwen Code, Cursor CLI, Goose, Grok, Amp** (plus the cloud/ACP
> variants). Editor-extension-only or unshipped tools (Cline, Continue, Aider,
> Windsurf, Kilo/Roo, Crush, Groq) are studied for reference but are NOT part of
> the supported set and must NOT be added to the capability model or the
> question-automation matrices. When introducing a **new** supported agent you
> add its `AgentSoftware` variant first, then satisfy the obligations in
> §"Agent-Question Automation & Capability-Model Obligations" below.

We'll aim to collect the following information for all agent types supported by Agent Harbor:

- Codex CLI
- Claude Code
- Cursor CLI
- Gemini CLI
- Cursor VS Code Extension
- GitHub Copilot CLI
- GitHub Copilot VS Code Extension
- OpenCode
- Windsurf
- Cline CLI
- Cline VS Code Extension
- Crush
- Goose
- Kilo Code
- Roo Code
- Qwen Code
- OpenHands
- Amp
- Groq Code CLI
- Grok Build CLI
- Muse Code

# <Agent Tool> — Integration Notes

## Overview

- Website:
- Documentation:
- Source/GitHub:
- Version tested:
- Short description:

### Task start-up commands

How do we start or resume the agent with a specific task prompt? Include canonical invocations for:

- Direct prompt on the CLI
- Are there options that control whether interactive or non-interactive mode will be launched?
- Are there options controlling whether human-readable or machine-readable output will be produced (e.g. json)?
- Are the options related to resuming previous sessions?
- Are there options specifying which model will be used?

Provide 1–3 concrete examples for this tool using code blocks.

### Support for custom hooks

Does the agent support custom hooks or commands to be executed during its work (e.g., before/after each file modification or tool use)? Detail how this is configured.

Please note that by custom hooks, we are not referring just to MCP tools, but specifically to the ability to configure certain commands to be executed after every agent step, so we can implement our [Agent Time Travel feature](../Agent-Time-Travel.md).

### Path-triggered instruction rules

Does the harness allow enforcing a rule such as "read file X every time a file Y, or a file in directory Z, is entered"? Describe the mechanism (rule syntax, hooks, skills, or something else) and what it can and cannot force the agent to do. A note added to the prompt is not the same as a gate that runs before the tool.

### Shorthand instructions and slash commands

Does the harness allow shorthand instructions: slash commands, expanded terms, or similar? Describe how an operator defines one and what invocation does (insert text, load text into context, or run a real command). Say whether arguments are substituted into the body or only appended.

### Modifying the built-in tool list

Does the harness allow the list of built-in tools to be modified? Cover allowlists, denylists, and feature flags. Say whether MCP servers are part of that list or a separate one, and whether a permission rule removes a tool or only gates a call.

### How to skip the initial onboarding screens on first launch of the agent?

Detail the specific configuration, environment variables, or file setup needed to bypass initial setup screens, license agreements, or authentication prompts that would interfere with automated testing and integration.

### Checkpointing (point-in-time restore of chat + filesystem)

We are specifically interested in an official checkpoint feature that can restore both the chat state and the file system state to a specific moment in time. Please answer precisely:

- Does the tool have official checkpointing? If yes, how is it enabled (flags/commands/config)?
- Scope: Does checkpointing cover chat, filesystem, or both? What is the granularity (per step/message/edit)?
- Restore semantics: How do we restore from a particular checkpoint ID or moment? Is filesystem state guaranteed to be restored?
- Operational notes: Performance, stability, limits, and compatibility.

### Session continuation (conversation resume)

If the tool supports resuming a conversation/session, describe the behavior clearly. This is different from checkpointing:

- How to resume the latest/specific session
- What is persisted (conversation only vs any filesystem context)
- Limitations and differences vs checkpointing

### Where are chat sessions stored?

If the agent supports resuming chat sessions, where are their files stored? Cover all supported operating systems. If unknown from help screens, research likely locations and provide links.

### What is the format of the persistent chat sessions?

Provide an example snippet. Would it be easy to trim an existing session to a certain point in time (e.g., a specific agent thought or tool use)?

### Reverse‑engineering policy for session formats

When the on‑disk session format is undocumented or incomplete, perform careful reverse‑engineering:

- Record a very short session (benign actions like reading this repo’s docs) to generate minimal transcript/state files.
- Inspect created paths and filenames; note placeholders like `<project-id>` and how they are derived (e.g., by project root hashing or internal IDs).
- Open files to identify serialization format (JSON/JSONL/YAML/etc). Capture a minimal example in this document.
- Attempt a surgical trim to an earlier step; relaunch the tool to validate behavior. Keep backups and record tool version.
- Maintain per‑version notes in this repository, as formats may change across releases. Prefer stable, additive edits that the tool tolerates.

### How to run the agent with a set of MCP servers?

Provide the exact command-line options, configuration files, or environment variables needed to configure MCP servers for the agent, including examples of stdio-based and URL-based MCP server connections. Note project‑scoped vs global config.

### Credentials

Where are the agent login credentials stored? What are the precise paths of its settings and credentials files? If the help screens don't provide this information, use web search to find a definitive answer and provide links to the discovered resources.

**Cross-cutting views.** Credential _lifecycle automation_ (refresh, expiry, unattended 2FA) is
specified in [Credential-Automation.md](../Credential-Automation.md); the cross-agent comparison of
subscription-backed headless credentials lives in
[Agent-Subscription-Auth.md](../Agent-Subscription-Auth.md). This per-agent §Credentials section is
the **source of truth** — those docs are views over it.

**Structured metadata (recommended).** Emit a machine-readable block so the cross-cutting views can
be _generated_ rather than hand-maintained (worked example in `Claude-Code.md`). This is the
resolution to the per-agent-vs-per-aspect ("expression problem") tension: add a new agent by adding a
block, add a new aspect by reading a new field.

```yaml
# ah:credentials
kind: rotating-oauth # static-key | long-lived-token | rotating-oauth | browser-session
native_paths: ['~/.foo/auth.json']
auth_modes: ['api_key', 'oauth_subscription']
rotation: true # does refresh rotate (and invalidate) the refresh token?
reuse_detection: unknown # true | false | unknown
headless_token: null # CLAUDE_CODE_OAUTH_TOKEN | CURSOR_API_KEY | CODEX_ACCESS_TOKEN | null
token_lifetime: null # "1y" | "7-90d" | "configurable" | null
subscription_backed: false # does the headless token draw the subscription entitlement?
multi_executor: per-executor # shareable | per-executor
```

### Credential switching

**Required.** How a running session of this agent can be switched to another
account, measured — never assumed — with the agent's vanilla configuration by
`scripts/probe_agent_credential_switch.py`
([Credential-Switching-Measurement.md](Credential-Switching-Measurement.md)),
for **every pinned version** (`just probe-agent-credential-switch-versions <agent> pinned`;
the merge gate `just check-agent-credential-switch-coverage` fails without it)
and, for the default version, every other method
(`just probe-agent-credential-switch-methods <agent>`). Generate the tables with
`just probe-agent-credential-switch-render <agent>` and record:

- the native login file(s) the probe rewrites and how the agent reaches the
  probe (`HTTPS_PROXY` + CA trust, or the base-URL setting it needs instead);
- per **version range**, method by method (native file with the retryable
  status, with `401`, the next turn; second-session login; programmatic login;
  the agent's own UI): does the retry use the new account, after how many
  attempts, what else changes (headers, refresh grants, revocations, a lost
  turn), and whether a browser or device-code step was needed;
- the probe configuration and date of each range's records;
- the strategy [Credential-Switching.md § Decision rules](Credential-Switching.md#decision-rules)
  selects for each range, and, where it is proxy-side substitution, the records
  that rule the other methods out;
- what still needs a real test account.

### Agent Harbor Output Options Mapping

Agent Harbor uses two output configuration knobs that need to be mapped to each agent's native options:

| AH Option           | Values                                                | Description                                   |
| ------------------- | ----------------------------------------------------- | --------------------------------------------- |
| `--output-format`   | `text` (default), `basic-text`, `json`, `stream-json` | Output format and TUI style                   |
| `--output-flavor`   | `native` (default), `ah`                              | Output schema (native vs normalized)          |
| `--non-interactive` | flag                                                  | Exit after first turn (single-shot execution) |

**Mapping Table:**

Fill in this table showing how Agent Harbor options map to the agent's native CLI options:

| AH Options                    | Agent Native Option                | Notes                                       |
| ----------------------------- | ---------------------------------- | ------------------------------------------- |
| `--output-format=text`        | (default)                          | Full TUI with live updates                  |
| `--output-format=basic-text`  | `--print` or `exec` subcommand     | Line-by-line output without animations      |
| `--output-format=json`        | `--json` or `--output-format json` | JSON output at completion                   |
| `--output-format=stream-json` | `--output-format stream-json`      | Real-time JSON streaming                    |
| `--non-interactive`           | `--print` or `exec` subcommand     | Non-interactive mode, exits after execution |

**Supported Combinations:**

| Output Format | Output Flavor | Non-Interactive | Supported | Fallback |
| ------------- | ------------- | --------------- | --------- | -------- |
| text          | native        | no              | ✓         | -        |
| basic-text    | native        | no              | ?         | ?        |
| json          | native        | yes             | ?         | ?        |
| stream-json   | native        | yes             | ?         | ?        |

Notes:

- ✓ = Fully supported
- ~ = Partial support (note limitations)
- ✗ = Not supported
- Use `--strict-output-spec` to disable fallbacks

### Known issues and quirks

Platform limitations, rate limits, stability notes, experimental features, and any other gotchas relevant to AH integration.

### Agent-Question Automation & Capability-Model Obligations

When a new agent joins the **authoritative supported set** (a new
`AgentSoftware` variant with a native launcher), it must be wired into the
agent-question automation and capability model. These are hard obligations, not
optional extras — CI enforces most of them. See
[Agent-Question-Automation.md](../Agent-Question-Automation.md) and
[Agent-Capability-Model.md](../Agent-Capability-Model.md).

1. **`QuestionAgent` variant + `AgentSoftware` mapping.** Add a matching
   `QuestionAgent` variant in
   `crates/ah-scenario-format/src/agent_question/capabilities.rs`, wire it into
   `ALL`, `label`, `from_name`, `fixture_key`, and `software_key`. Every
   `QuestionAgent` MUST map (via `software_key`) to a native-launcher
   `AgentSoftware` variant — asserted by
   `test_capability_registry_matches_captured_fixtures_full_supported_set`.

2. **Version-aware capability descriptor.** Add one or more `AgentCapability`
   REGISTRY entries recording, per version scope: the genuine agent-initiated
   question tool name (or `None` for an approval-gate-only agent — NEVER invent
   one), the supported question kinds, `plan_mode_only`, `max_questions`, option
   descriptions/header limits, the answer transport, which transports the
   round-trip is actually `surfaced_over`, and whether the agent's only consent
   mechanism is a `request_permission` approval gate. Model honestly: if the
   agent has no structured question tool, mark it `ApprovalGateOnly` — the
   validity gate (`classify`) then returns `Invalid` rather than substituting the
   approval gate for a question.

3. **Captured request fixtures.** Capture real `agent-requests/{key}/{version}/`
   fixtures (`tools.json`, or `request.json` where the agent has no separate
   tools artifact) for each tested version. The drift check
   (`crates/llm-api-proxy/tests/capability_registry_fixtures.rs`) fails if the
   registry's claim about the genuine question tool disagrees with the capture —
   so a fixture must accompany any claimed tool, and a captured tool the registry
   omits also fails. Absent fixtures are treated as "tracked, uncaptured"
   (consistent, not a pass); do not hand-fake tool declarations.

4. **Native-TUI recognizer verdict.** Give the agent an explicit verdict in
   `crates/ah-scenario-format/src/agent_question/tui.rs` + the
   `test_native_tui_recognizer_per_supported_agent` table, exactly one of:
   - **StructuredChoice** — a real `recognize_<agent>` that detects the on-screen
     question (prompt, options, selection cursor) from a faithfully-rendered /
     captured golden screen and computes the answer keystrokes. Recognizers MUST
     be screen-size-adaptive (see the `ADAPTIVE_SIZES` matrix; no fixed 80×24).
   - **ApprovalPromptOnly** — no structured question tool, but a genuine on-screen
     y/n approval / free-form consent prompt, recognized via the documented
     `recognize_approval_prompt` fallback heuristic. A real per-agent golden is
     tracked/pending.
   - **NoNativeTuiSurface** — the agent asks only over a tool result / schema-form
     (no TUI layout available to scraping); `recognize` returns `None`. Never fake a
     recognizer to avoid a `None`.

5. **Golden screen (for StructuredChoice agents).** Add a real captured (or
   faithfully source-derived, cited) golden under
   `crates/ah-scenario-format/tests/golden-screens/` and reference it in that
   folder's `README.md`.

6. **Mode-entry mechanism (if the agent has modes).** If a facet is mode-gated
   (e.g. a Plan/goal/loop mode, or a question tool only available in a mode),
   record the native entry mechanism (`cli_flag` / `slash_command` / `key_chord`
   / `acp_set_mode`) in the mode-aware model (`resolve_mode_entry`; CM1's
   `(agent, version, mode)` table) so `ah session <feature>` can drive it and
   report a capability-derived message when unsupported. Do NOT substitute one
   mechanism for another.

7. **Real-agent E2E matrix entry.** Add the agent to
   `tests/e2e-tests/acp-client-runs-scenario/tests/matrix_native_tui.rs` so it
   asks a genuine question in its native TUI (mock ONLY the LLM; the real agent
   binary runs), the M12 pipe parks it, and it is answered via BOTH the human
   path and the Manager path (with an assembled-prompt golden). A binary
   unavailable on the host is a tracked skip (`ci_skip_tracker`); an agent with
   genuinely no question surface is marked unsupported via the model — never
   silently omitted.

8. **Capability-model upkeep.** New agent versions are picked up by the automated
   upkeep workflow (CM3): version detection → automated tests + fixture capture →
   an agent-drafted capability-model update PR, gated on the fixture-validation
   test and the affected matrices passing plus human review. Keep the model's
   TBD/unknown markings honest so the workflow has a clear signal to resolve.
