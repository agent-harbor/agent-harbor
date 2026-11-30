# How to Add Support for New Agents

This guide explains the steps to integrate a third‑party agent into Agent Harbor (AH): documenting the agent, running it locally, understanding AH CLI's abstraction, implementing the adapter in `ah-agents`, and adding Native TUI mode support (output parsing and session file monitoring).

> Paths below are relative to the repo root.
>
> For the big picture of how agents integrate with Agent Harbor, see [Agent Integration Architecture](../architecture/agent-integration-architecture.md).

---

## Definition of Done (DoD)

An agent integration is “done” when it reaches **full parity** with tier-1 reference
agents (Claude Code, Codex, Gemini, Cursor) across every surface Agent Harbor
enumerates — not merely when the adapter compiles. At minimum:

- **Launch paths**: `ah agent start --agent <your-agent>` and direct launcher
  `ah <your-agent>` both work with sandbox, recording, MCP, and `--llm-api` flags.
- **Synthetic HOME**: Adapter runs with an isolated HOME (see
  [Appendix 2](#appendix-2-synthetic-home-environment)); session export/import round-trips.
- **Registry**: `agent_by_name("your-agent")`, `available_agents()`, and every
  `AgentSoftware` helper (`has_direct_launcher`, `supports_acp`, `proxy_agent_type`,
  `from_str_flexible`, `display_name`, etc.) include the new variant.
- **Credentials**: Adapter-layer `credential_paths()` / `get_user_api_key()` work;
  tier-1 agents also support `ah credentials add/import/reauth` and AH-managed home
  projection (see [section 13](#13-full-credentials-management-tier-1-agents)).
- **Credential switching**: every pinned version is measured by the
  credential-switch probe, and the spec has a `Credential switching`
  section with the results per version range and the selected strategy
  (see [section 13.2](#132-credential-switching-measurement-required)).
- **Session pipeline**: Session file watcher, output matcher (if Native TUI),
  session writer + `SessionForker::register_writer`, and `message_detector` wiring.
- **Question automation & capability model** (see [section 9.5](#95-agent-question-automation--capability-model)):
  a `QuestionAgent` variant mapping to the agent's `AgentSoftware`; honest
  version-scoped capability + mode descriptors; a native-TUI recognizer verdict;
  captured request fixtures; and the agent's cell in the native-TUI question matrix
  and `ah session <feature>`.
- **ACP** (if supported): `AgentType` in acp-client-runs-scenario, handshake E2E,
  and matrix test vectors (`matrix_simple`, `matrix_tools`, …).
- **Monitoring**: Transparent MITM / `request_capture_default_routes`, AHR event
  fusion with `tool_use_id` correlation, and `just test-mitm-<agent>` smoke harness.
- **Catalog surfaces**: Health probe, `ah agent models`, TUI picker, REST/OpenAPI
  `AgentSoftware` schema, and architecture doc tables updated.
- **Tests**: Unit tests pass; relevant matrix cells pass when binary is available;
  `just lint-rust` clean; `prek run` clean on touched files.
- **Spec**: Document exists under `specs/3rd-Party-Agents/` and a
  `.milestones.org` campaign file tracks progress (see [Appendix 3](#appendix-3-milestone-tracking-for-new-agent-integration)).

> For a concrete full-parity checklist, see
> [Grok-Build-Integration.milestones.org](../../milestones/Grok-Build-Integration.milestones.org)
> (Integration Surface Map table). Copy that pattern for new agents.

## 1) Research the new agent and write its spec

Create a new document in:

```
specs/3rd-Party-Agents/<Agent-Name>.md
```

Use the template at: [3rd-Party-Agent-Description-Template.md](../../specs/3rd-Party-Agents/3rd-Party-Agent-Description-Template.md)

Populate the following sections (bulleted here for quick copy/paste):

- **Overview**: What the agent is, maturity, license, upstream repo/version.
- **Primary capabilities**: Tasks, modalities, notable strengths/limits.
- **Interfaces**: CLI, HTTP/gRPC, SDKs. Entry points and invocation patterns.
- **Runtime model**: Long‑lived process vs. one‑shot CLI. Concurrency model.
- **I/O Contracts**: Input schema(s), output schema(s), streaming vs. batch, exit codes.
- **Auth**: Credential types (API key, OAuth, service account, keypair), token lifetime, scopes.
- **Config**: Supported config files/paths, env vars, flags; precedence rules.
- **State & storage**: Where it writes cache, logs, models, temp files.
- **Networking**: Required outbound domains/ports; proxy support; TLS requirements.
- **Performance**: Typical latency, throughput, resource profile; known bottlenecks.
- **Limits & quotas**: Rate limits, payload size, cost considerations.
- **Security**: PII handling, sandboxing, isolation needs; CVEs if any.
- **Local run instructions**: Minimal command(s) to run a smoke test.
- **Observability**: Log format, verbosity flags, metrics endpoints, health checks.
- **Error model**: Common failure modes, retry‑ability, backoff, idempotency.
- **Compatibility matrix**: OS/arch support, min versions of runtimes.
- **Versioning**: Upstream version pin, checksum/signature validation (if releases).
- **Maintenance**: How to detect upstream breaking changes; watch releases/changelog.
- **References**: Links to official docs, examples, API refs.

> ADVICE:
>
> This is best done by uploading the template in a deep research prompt in ChatGPT.
>
> Once the initial draft of the document is ready, you can ask a local agent to validate the information by interacting with the CLI of the targeted software (or by directly examining its source code when available).

Commit the spec as part of your PR.

---

## 2) Run the agent’s own CLI locally

Goal: prove you can invoke the agent reliably on your machine.

1. **Install** the agent. Best case is adding it to the nix environment.
2. **Discover commands**: `--help`, `version`, and any init/bootstrap commands.
3. **Create a minimal config** (if required). Save it under a temporary workspace.
4. **Provide credentials** by logging into your account or setting ENV vars.
5. **Understand how to skip onboarding screens** (if applicable).
6. **Smoke test**: Run a minimal invocation that returns a deterministic result.
7. **Capture artifacts**: Note stdout/stderr, exit codes, created files, and logs.

> ADVICE:
>
> Some steps can be done by asking local agent to run `<your-agent> --help` command to gather information about its capabilities and requirements.

Record the exact commands and expected outputs in the spec’s _Local run instructions_ section.

---

## 3) Locate credentials and config

You must know exactly where the agent reads its secrets and settings. Check, in order:

- **Env vars** (e.g., `AGENT_API_KEY`, `AGENT_CONFIG`, `HTTP_PROXY`)
- **CLI flags** (e.g., `--api-key=...`, `--config=/path/to/file`)
- **Config files** and precedence. Common locations:
  - Project local: `./agent.yaml`, `.env`
  - User: `~/.config/<agent>/config.(yaml|toml|json)`
  - System: `/etc/<agent>/config.*`

- **Credential stores**: macOS Keychain, Windows Credential Manager, `pass`, `gnome-keyring`.
- **Runtime writes**: caches (`~/.cache/<agent>`), logs, and tmp dirs.

Document:

- The minimal set of **required** credentials.
- The **recommended** way to pass them (env, file, keychain).
- How to **validate** they’re loaded (e.g., `--diagnostics`, verbose logs, or dry‑run).

---

## 4) Understand AH CLI and `AgentStartArgs`

Read the code in `crates/ah-cli` and identify the abstraction used to start agents (the `AgentStartArgs` struct). This captures the parameters the AH CLI passes down to any agent adapter. Typical fields include:

- **Agent identity** (name/type, version)
- **Paths** (working dir, config path(s), artifacts dir)
- **Credential handles** (env var map or secret ref)
- **Runtime flags** (verbosity, dry‑run, network policy)
- **I/O wiring** (stdin/stdout mode, streaming)

Action items:

- Note how `AgentStartArgs` is constructed by the CLI subcommands.
- Find how args are **validated** and **defaulted**.
- Identify where args are handed to the adapter in `ah-agents`.

### ACP client quickstart (bridging external binaries)

- Use `--agent acp` when invoking `ah agent start` to wrap an external ACP-compliant binary.
- Flag: `--acp-agent-cmd "<binary and args>"` (env override `AH_ACP_AGENT_CMD`)
- Resolution order: CLI flag → env var → PATH search for `acp-agent`/`mock-agent` → fallback
  `acp-agent`. Version detection runs `<binary> <args> --version` and accepts noisy strings like
  `mock-agent version v0.2.3`.
- Environment forwarded to the external binary includes `ACP_LLM_API`, `ACP_LLM_API_KEY`,
  `ACP_INITIAL_PROMPT`, `ACP_OUTPUT=json` (when `--output json*`), and `ACP_SNAPSHOT_CMD`.
- Quick verification: `just test-acp-client` runs the ACP unit tests (version detection + RPC stub).

---

## 5) Implement the agent in `ah-agents` (summary)

This section condenses the concrete integration work based on our Gemini integration and the `AgentExecutor` trait. Use it as the single source of truth while coding.

### 5.1 Files to create/modify (code layer only)

- `crates/ah-agents/src/your_agent.rs` — new module with full implementation (feature-gated).
- `crates/ah-agents/Cargo.toml` — add feature flag `your-agent`.
- `crates/ah-agents/src/lib.rs` — 5 integration points:
  - Module declaration with `#[cfg(feature = "your-agent")]`
  - Convenience constructor `your_agent()`
  - Add case in `agent_by_name()`
  - Add to `available_agents()`
  - Add tests for constructor/lookup

### 5.2 Implementation requirements (`your_agent.rs`)

#### Struct & constructors

- Define `pub struct YourAgent { binary_path: String }`
- Implement `new()` and `Default` (pointing to the canonical binary name).

#### Version parsing

- Implement `parse_version(output: &str) -> AgentResult<AgentVersion>`
  - Use a regex to extract semantic versions from stdout/stderr.
  - Handle multiple formats; prefer resilient parsing.

#### Implement `AgentExecutor` trait

- `name()` → static kebab-case agent id (e.g., `"your-agent"`).
- `detect_version()` → run `your-agent-binary --version`; parse stdout or stderr.
- `prepare_launch(config: AgentLaunchConfig)` builds a `tokio::process::Command`:
  - Copy/prepare credentials if needed (respect `config.copy_credentials`).
  - Set `HOME` to `config.home_dir` and `current_dir` to `config.working_dir`.
  - Wire env: API base (`YOUR_AGENT_API_BASE`), API key (`YOUR_AGENT_API_KEY`), any agent-specific env.
  - Configure stdio for interactive vs piped modes.
  - Add model selection (`--model <model>`), output format (`--output-format json` when requested), search/web flags, and any agent-specific flags.
  - Append the prompt/command payload as last argument when applicable.

- `credential_paths()` → return plausible locations under `~/[agent-dir]/` that the agent uses (`config.json`, `auth.json`, `credentials.json`, etc.).
- `get_user_api_key()` → resolve API key in priority order: environment var → file path in env → well-known credential files; return `Ok(None)` when absent.
- `export_session(home_dir)` / `import_session(archive, home_dir)` → tar.gz round‑trip of the agent’s config dir for portability. The archive leaves out every file `credential_paths()` names: an export is shared for debugging and collaboration, and credentials reach a session only through credential copying, never through an imported archive.
- `parse_output(raw: &[u8])` → normalize agent output into `Vec<AgentEvent>` (Thinking/ToolUse/Output/Error) based on the agent’s stdout conventions.
- `config_dir(home)` → return `home.join(".[agent-config-dir]")`.

#### Tests

Add at least minimal tests for the new agent:

- `test_parse_version()` — prefix+version.
- `test_parse_version_simple()` — bare version.
- `test_agent_name()` — `name()` returns the expected id.
- `test_config_dir()` — correct path under provided HOME.
- `test_credential_paths()` — list includes expected files.

> ADVICE:
>
> A local agent might be very helpful for this task. You can provide the specification you wrote for the agent and the content of the `crates/ah-agents` folder for reference implementations of other agents. Then ask it to implement the new agent. Then you need to review and test the implementation thoroughly.

---

## 6) Wire it into the registry and CLI

**ah-agents**

- Feature flag in `crates/ah-agents/Cargo.toml`.
- `crates/ah-agents/src/lib.rs`:
  - `pub mod your_agent` gated on the feature
  - `pub fn your_agent() -> your_agent::YourAgent`
  - Add to `agent_by_name()` and `available_agents()`
  - Tests

**ah-domain-types** (canonical agent enum — not `ah-core`)

- `crates/ah-domain-types/src/agent.rs`: add `AgentSoftware::YourAgent` and update
  **every** helper match arm:
  - `cli_arg()`, `display_name()`, `from_str_flexible()`
  - `has_direct_launcher()`, `supports_acp()`
  - resume and session writing are declared in the recovery capability
    registry (`crates/ah-recovery-capability/src/registry.rs`), not by the
    deprecated `supports_resume()` and `has_session_writer()`
  - `acp_binary_name()`, `acp_args()`, `to_acp_command_string()`
  - `proxy_agent_type()`, `supports_credentials()` (tier-1 only)
  - `all()` and any test fixtures that enumerate agents

**ah-core**

- `crates/ah-core/src/observed_events.rs`: add `AgentType::YourAgent` (needed for
  session forking and event timelines).
- `crates/ah-core/src/agent_catalog.rs`: add catalog entry with display name.
- Optional binary detection: `crates/ah-core/src/agent_binary.rs` (binary name + tools profile).

**ah-cli — `ah agent start`**

- `crates/ah-cli/src/agent/start.rs` (8 integration points):
  - Add to `AgentSoftware` usage sites (enum lives in `ah-domain-types`)
  - Add to `From<AgentSoftware> for AgentType`
  - `--your-agent-model` flag
  - Agent executor creation
  - Proxy configuration
  - Model selection logic
  - `build_home_dir()` naming
  - Ensure not in `run_legacy_agent()` fallback

**ah-cli — adjacent surfaces**

- `crates/ah-cli/src/common_agent_flags.rs`: `--your-agent-model`, ACP command mapping,
  unit tests mirroring goose/opencode patterns.
- `crates/ah-cli/src/session_file_cmd.rs`: add `SessionFileAgent::YourAgent` with
  watcher factory, writer factory, extension rules, and AHR export path.
- `crates/llm-api-proxy/src/scenario/tool_profiles.rs`: `map_<agent>_tool_call` and
  `valid_tools` entry so scenario proxy understands tool shapes.

> Advice: This step can be performed by a local agent once the spec and reference
> implementations (OpenCode, Goose, Codex) are provided.

---

## 7) Add the direct launcher (`ah <your-agent>`)

Tier-1 and tier-2 agents expose a top-level subcommand (`ah codex`, `ah goose`, …)
in addition to `ah agent start`. Direct launchers are the primary path for monitoring
and recording.

### 7.1 Files to create/modify

- `crates/ah-cli/src/agent_launchers.rs`:
  - Define `YourAgentArgs` struct with model/output/sandbox flags
  - `define_agent_launcher!(YourAgentArgs, AgentSoftware::YourAgent, "…")`
  - `recording_env_vars_for_agent(AgentSoftware::YourAgent)` for synthetic HOME env
  - `request_capture_default_routes()` branch for provider inference hosts
  - `wrap_command_with_transparent_request_capture()` path (monitoring on by default;
    `--no-monitoring` records degraded `event_fusion: session-files-only`)
- `crates/ah-cli/src/lib.rs`: add `YourAgent(YourAgentArgs)` to the Clap command tree

### 7.1 Verification

- `tests/e2e-tests/launcher-commands/tests/launcher_recording.rs`:
  `test_all_agent_launchers_exist` includes `ah <your-agent> --help`
- Launcher scenario test (e.g. `launcher_<agent>_basic_scenario`) against LlmMockServer

See [CLI-Direct-Launchers.milestones.org](../../milestones/CLI-Direct-Launchers.milestones.org).

---

## 8) ACP test infrastructure

If the agent supports ACP (`<agent> acp` or `<agent> agent stdio`), add it to the
shared ACP test harness **before** expanding matrix tests.

### 8.1 Files to create/modify

- `tests/e2e-tests/acp-client-runs-scenario/src/agent_types.rs`:
  - `AgentType::YourAgent` with `binary_names()`, `acp_args()`, capabilities/behavior
  - `From<AgentSoftware>` and `TryFrom<AgentType>` mappings
- `tests/e2e-tests/acp-client-runs-scenario/src/agent_launcher.rs`:
  - Spawn logic (proxy URL, synthetic HOME, credential copy)
  - `detect_available_agents()` and `host_incompatibility_env_var()` if needed
- `tests/e2e-tests/acp-client-runs-scenario/tests/your_agent_integration.rs`:
  handshake + simple prompt tests
- Optional: `agent-requests/<agent>/` fixture directory for proxy request-shape tests

### 8.2 Verification

```bash
just test-rust-package acp-client-runs-scenario
```

See [ACP-Scenario-Test-Design.md](../../tests/e2e-tests/acp-client-runs-scenario/ACP-Scenario-Test-Design.md).

---

## 9) Implement Output Matcher for Native TUI Mode

If the agent runs in Native TUI mode (not ACP), you need to implement an output matcher to detect agent messages from terminal output. This enables Agent Harbor to capture the agent's explanations and reasoning for the ObservedEventTimeline.

### 9.1 Files to create/modify

- `crates/ah-agents/src/output_matchers/your_agent.rs` — new matcher implementation
- `crates/ah-agents/src/output_matchers/mod.rs` — add module and factory function
- `crates/ah-agents/src/message_detector.rs`: wire `get_matcher_for_agent()` to return
  `YourAgentOutputMatcher` (not `NullOutputMatcher`)

### 9.2 Implementation requirements

#### Implement `AgentOutputMatcher` trait

```rust
impl AgentOutputMatcher for YourAgentOutputMatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::YourAgent
    }

    fn is_tool_start(&self, line_content: &str) -> Option<String> {
        // Return Some(tool_name) if this line starts a tool execution
        // Return None otherwise
    }

    fn is_tool_end(&self, line_content: &str, tool_name: &str) -> bool {
        // Return true if this line indicates tool execution end
        // tool_name is the name returned by is_tool_start
    }

    fn find_indicator_line(&self, terminal: &TerminalState,
        tool_start_line: LineIndex, snapshot_line: LineIndex) -> LineIndex {
        // Return the best line for placing a snapshot indicator
        // Default implementation looks for empty line after tool output
    }

    fn is_agent_message(&self, line_content: &str) -> bool {
        // Return true if this line is part of an agent message
        // Look for agent-specific patterns (prompts, indicators, etc.)
    }

    fn extract_message_content(&self, line_content: &str) -> Option<String> {
        // Extract clean text content from the line
        // Strip ANSI codes, prefixes, formatting
    }

    fn is_tool_output(&self, line_content: &str) -> bool {
        // Return true if this line is tool output (not agent message)
        // Used to distinguish agent reasoning from tool results
    }
}
```

#### Research agent output patterns

Before implementing, study the agent's terminal output:

1. Run the agent interactively and observe the output format
2. Identify message indicators (prompts, icons, prefixes)
3. Identify tool output patterns (indentation, prefixes, formatting)
4. Test with ANSI color codes enabled and disabled

#### Handle common challenges

- **ANSI escape codes**: Use `strip_ansi_codes()` from `text_utils.rs`
- **Multi-line messages**: Use `MessageBuffer` to accumulate lines until boundary
- **Streaming output**: Handle partial lines gracefully
- **Unicode**: Support emoji and special characters in output

### 9.3 Tests

Add unit tests in your matcher file:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_agent_message() {
        let matcher = YourAgentOutputMatcher::default();
        assert!(matcher.is_agent_message("agent output line"));
        assert!(!matcher.is_agent_message("$ command output"));
    }

    #[test]
    fn test_extract_message_content() {
        let matcher = YourAgentOutputMatcher::default();
        let content = matcher.extract_message_content("⏺ Hello world");
        assert_eq!(content, Some("Hello world".to_string()));
    }
}
```

---

## 9.5) Agent-Question Automation & Capability Model

If the agent can **ask the user a question mid-task** (a genuine agent-initiated
question tool — e.g. Codex `request_user_input`, Claude `AskUserQuestion`, Gemini
`ask_user` — NOT merely a tool-approval prompt), and/or offers **modes** (Plan,
goal, loop), you MUST register it in the capability model and the
question-automation pipeline. This is what lets Agent Harbor detect the question,
park the session, and answer it (human fallback or the Manager) so the SAME agent
continues — plus drive `ah session plan/goal/loop/mode`. See
[Agent-Question-Automation.md](../../specs/Agent-Question-Automation.md),
[Agent-Capability-Model.md](../../specs/Agent-Capability-Model.md), and the
obligations section of the
[per-agent template](../../specs/3rd-Party-Agents/3rd-Party-Agent-Description-Template.md).

Model HONESTLY: if the agent has **no** genuine structured question tool, record
it as an approval gate (`request_permission_gate: true`) so `classify` returns
`Invalid { ApprovalGateOnly }` — NEVER invent a tool or map its approval gate onto
a question. Absent-but-documented tools are "tracked, uncaptured" (consistent),
not a pass.

### 9.5.1 Files to create/modify

- `crates/ah-scenario-format/src/agent_question/capabilities.rs` — add a
  `QuestionAgent` variant; wire it into `ALL` / `label` / `from_name` /
  `fixture_key` / `software_key` (every variant MUST map to a native-launcher
  `AgentSoftware`); add version-scoped `AgentCapability` REGISTRY entries (genuine
  question tool or `None`, supported `QuestionKind`s, `plan_mode_only`,
  `max_questions`, transports via `surfaced_over`, `request_permission_gate`).
- `crates/ah-scenario-format/src/agent_question/modes.rs` — add
  `AgentModeDescriptor` rows: a `default` mode plus any `plan` / goal / loop
  modes, each with its native entry mechanism (`ModeEntryMechanism::{LaunchFlag,
SlashCommand, KeyChord, AcpSetMode}`, or `None` for the default) and per-mode
  `ModeFacets` (question availability, tools/commands, approval behavior,
  transports). A mode-gated question tool (Codex `request_user_input` in `plan`)
  goes on the mode, not the default.
- `crates/ah-scenario-format/src/agent_question/tui.rs` — give the agent a native
  recognizer OR route it to a shared one, and assign it exactly one verdict in the
  `test_native_tui_recognizer_per_supported_agent` table: **StructuredChoice**
  (real `recognize_<agent>` over a golden screen, **screen-size-adaptive**),
  **ApprovalPromptOnly** (on-screen y/n consent via `recognize_approval_prompt`),
  or **NoNativeTuiSurface** (`recognize` returns `None`). Never fake a recognizer.
- `agent-requests/<key>/<version>/` — capture REAL request fixtures
  (`tools.json`, or `request.json` where the agent has no separate tools artifact)
  for each tested version.
- `crates/ah-scenario-format/tests/golden-screens/` — for a StructuredChoice
  agent, add a real (or faithfully source-derived, cited) golden screen and
  reference it in that folder's `README.md`.
- `crates/llm-api-proxy/tests/capability_registry_fixtures.rs` — add the agent's
  tool name(s) to `known_tool_names`; the drift test then covers the new agent
  automatically (fails if the registry disagrees with a captured fixture).
- `crates/ah-cli/src/session_feature.rs` — add the agent's `AgentSoftware` arm to
  `question_agent_of` so `ah session <feature>` resolves it.
- `crates/llm-api-proxy/src/scenario/mod.rs` — add the agent to `question_agent_for`
  if it has a genuine tool the mock proxy should script.
- `tests/e2e-tests/acp-client-runs-scenario/tests/matrix_native_tui.rs` — add the
  agent's verdict to `native_tui_question_verdict`, and (StructuredChoice) author a
  native-TUI question scenario under `tests/scenarios/e2e/` referenced by
  `native_tui_question_scenario`.

### 9.5.2 Implementation requirements

- **No substitution, no shape-collapse.** `classify` either yields `Supported`
  (drives the genuine mechanism) or `Invalid { reason }` (skipped as inapplicable).
  Unsupported kinds / too-many-questions / plan-mode-required / transport-unsupported
  are Invalid reasons, never silently reshaped.
- **Recognizers are geometry-agnostic** — read the settled `vt100::Screen` at its
  actual size; no fixed 80×24 offsets (verified across the `ADAPTIVE_SIZES` matrix).
- **Mode entry is the real native mechanism** — record how the agent ACTUALLY
  enters the mode (a launch flag can't switch a running session; `ah session <mode>`
  then reports `LaunchTimeOnly`). An unknown entry for a mode the model gates is a
  hard `EntryUnknown`, never a silent skip.

### 9.5.3 Tests

- `test_capability_registry_matches_captured_fixtures_full_supported_set`
  (crates/llm-api-proxy) — registry ↔ fixtures drift, full supported set.
- `test_native_tui_recognizer_per_supported_agent` (crates/ah-scenario-format) —
  the per-agent verdict table includes the new agent.
- `test_capability_model_keys_on_agent_version_mode` /
  `test_capability_model_consistent_with_captured_fixtures` — the mode model.
- `e2e_native_tui_question_human_path_per_agent` /
  `e2e_native_tui_question_manager_path_golden_per_agent` — the native-TUI matrix
  records the agent's verdict; a binary-unavailable agent is a tracked skip.
- `ah session <feature>` against the agent reports a capability-derived message
  (or drives the resolved mode/tool) — `crates/ah-cli/src/session_feature.rs`.

---

## 10) Implement Session File Watcher

If the agent writes session files (JSONL or JSON conversation logs), implement a session file watcher. This is **required** for full Agent Harbor integration, even if the agent supports ACP.

The session file watcher enables:

- **Session forking**: Reading existing sessions to fork from a specific point
- **Time travel**: Navigating session history for replay and debugging
- **E2E testing**: Delivering events to LocalTaskManager/RemoteTaskManager
- **Session import/export**: Reading session files for migration between machines

> **Note**: Do NOT skip this milestone just because ACP is supported. ACP provides
> real-time events, but the session watcher enables offline session access.

### 10.1 Research session file location and format

1. Find where the agent stores session files:
   - Check agent documentation
   - Run agent and search `~/.config/`, `~/.local/share/`, `~/.<agent>/`
   - Look for JSONL, JSON, or SQLite files created during sessions

2. Document in your agent spec (`specs/3rd-Party-Agents/YourAgent.md`):
   - Session file path pattern (with placeholders like `<session-id>`)
   - File format (JSONL, JSON, etc.)
   - Entry structure (fields, types, message format)

### 10.2 Files to create/modify

- `crates/ah-agents/src/session_watchers/your_agent.rs` — new watcher implementation
- `crates/ah-agents/src/session_watchers/mod.rs` — add module and update `infer_agent_type_from_path()`

### 10.3 Implementation requirements

#### Implement `SessionFileWatcher` trait

```rust
pub struct YourAgentSessionWatcher {
    session_path: PathBuf,
    parser: IncrementalJsonlParser,
    running: bool,
    offset: u64,
}

#[async_trait]
impl SessionFileWatcher for YourAgentSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::YourAgent
    }

    fn session_path(&self) -> &Path {
        &self.session_path
    }

    async fn start(&mut self, start_from_end: bool)
        -> SessionWatcherResult<mpsc::Receiver<SessionFileEvent>> {
        // Create channel, spawn background task to watch file
        // Events are sent through the channel as they're parsed
        let (tx, rx) = mpsc::channel(100);
        self.running = true;
        // ... spawn watcher task that sends events to tx
        Ok(rx)
    }

    async fn stop(&mut self) -> SessionWatcherResult<()> {
        self.running = false;
        Ok(())
    }

    fn is_running(&self) -> bool {
        self.running
    }

    fn current_offset(&self) -> u64 {
        self.offset
    }
}

// Note: parse_entry() is an implementation detail, not a trait method.
// Each watcher implements its own parsing logic internally.
impl YourAgentSessionWatcher {
    fn parse_entry(&self, json: &str, offset: u64) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        // Parse agent-specific JSONL entry
    }
}
```

#### Parse agent-specific entry format

Each agent has different JSONL schema. Common patterns:

```rust
// Parse the agent's JSON entry
let entry: serde_json::Value = serde_json::from_str(json)?;

// Extract entry type (varies by agent)
let entry_type = entry["type"].as_str().unwrap_or("unknown");

match entry_type {
    "assistant" | "response" => {
        // Agent message
        let content = entry["content"].as_str()?;
        Ok(vec![SessionFileEvent::new(
            generate_event_id(),
            SessionEntryType::AgentMessage {
                content: content.to_string(),
                is_thinking: false,
            },
            offset,
            self.agent_type.clone(),
        )])
    }
    "tool_use" | "function_call" => {
        // Tool invocation
        // May need to emit both ToolUse and ToolResult if output included
    }
    _ => Ok(vec![])
}
```

#### Update path inference

Add pattern matching in `session_watchers/mod.rs`:

```rust
pub fn infer_agent_type_from_path(path: &Path) -> Option<AgentType> {
    let path_str = path.to_string_lossy();
    if path_str.contains("/.your_agent/") || path_str.contains("/your_agent/sessions/") {
        Some(AgentType::YourAgent)
    } else if /* other agents */ {
        // ...
    } else {
        None
    }
}
```

### 10.4 Tests

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_agent_message_entry() {
        // Test the internal parsing logic (not a trait method)
        let watcher = YourAgentSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = r#"{"type": "assistant", "content": "Hello"}"#;
        let events = watcher.parse_entry(json, 0).unwrap();

        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0].entry_type,
            SessionEntryType::AgentMessage { content, .. } if content == "Hello"
        ));
    }

    #[tokio::test]
    async fn test_watcher_emits_events() {
        // Test that watcher correctly emits events via the channel
        let mut watcher = YourAgentSessionWatcher::new(session_file_path);
        let rx = watcher.start(false).await.unwrap();
        // Write to session file, then receive events from rx
    }
}
```

---

## 11) Session Writer and Agent Time Travel

Session writers enable surgical session forking (Agent Time Travel): inject user
messages, trim to offsets, and produce structurally valid session files.

### 11.1 Files to create/modify

- `crates/ah-agents/src/your_agent_session/` (or `your_agent_session_writer.rs`):
  implement `AgentSessionWriter` for the agent's on-disk format
- `crates/ah-core/src/session_forker.rs` consumers: register writer on production paths
  (`SessionForker::register_writer(AgentType::YourAgent, …)` in `ah-cli` / REST launch)
- `docs/research/<Agent>-Session-File-Format.md`: research doc mirroring Claude/Codex patterns
- `tests/e2e-tests/acp-client-runs-scenario/tests/your_agent_session_writer.rs`:
  round-trip and structural-match tests

See [Session-Forking-Implementation-Details.md](../../specs/3rd-Party-Agents/Session-Forking-Implementation-Details.md).

---

## 12) Monitoring, MITM, and AHR Event Fusion

Recorded sessions fuse five observation sources (PTY, MITM `LlmRequest`, command-trace
snapshots, session-file watcher, snapshot provider). Direct launchers enable monitoring
by default.

### 12.1 Integration checklist

- `request_capture_default_routes(AgentSoftware::YourAgent)`: production inference hosts;
  forward-only routes for OAuth/auth traffic that must not be MITM'd
- `request_capture_ca_injection()` / `request_capture_node_connect_shim()`: per-agent TLS
  trust policy (native binary vs Node shim)
- `llm-api-proxy/src/mitm.rs`: inference path parsers and `TokenUsage` extraction
- Session watcher: populate `tool_id` on `ToolUse`/`ToolResult` for `EventFusionBuffer`
  correlation (see [AHR-Event-Fusion.md](../../specs/AHR-Event-Fusion.md))
- Matrix tests:
  - `crates/ah-command-trace-e2e-tests/tests/transparent_capture_ahr.rs`
  - `crates/ah-command-trace-e2e-tests/tests/secret_shield_matrix.rs`
  - `crates/ah-tui/tests/snapshot_indicator_integration.rs` (requires `event_fusion: full`)
- Manual smoke: add `just test-mitm-<agent> [ah|mitmproxy-local|mitmproxy-connect]` and
  `scripts/test_mitm_agent.py` `AGENT_SPECS` entry
- Verify `--no-monitoring` records explicit degraded capability profile

See [LLM-Request-Capture.md](../../specs/LLM-Request-Capture.md) and
[Monitoring-Transport-Trust-and-Proxy-Research.md](../../specs/3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md).

---

## 13) Full Credentials Management (tier-1 agents)

Adapter-layer credential discovery (section 3) is not sufficient for production agents.
Tier-1 agents also integrate with the `ah credentials` subsystem.

### 13.1 Requirements

- Add agent to `AgentSoftware::supports_credentials()` and `credential_capable_variants()`
- Implement `CredentialAcquirer` in the adapter (`crates/ah-agents/src/your_agent.rs`)
- CLI flows:
  - `ah credentials add <agent> [name]` (web OAuth, API key, device auth)
  - `ah credentials import <agent> [name]` from native credential files
  - `ah credentials reauth <agent>-work --method web`
- AH-managed home projection: stored account → synthetic `~/.<agent>/` before launch
- Measure credential switching (required, [section 13.2](#132-credential-switching-measurement-required))

See [Credentials-Management.md](../../specs/Credentials-Management.md) and
[Credentials-Integration-Guide.md](../../specs/Credentials-Integration-Guide.md).

### 13.2 Credential-switching measurement (required)

How the fleet switches a running session of the agent to another account
depends on what the agent does when its native login is replaced mid-session
([Credential-Switching.md](../../specs/3rd-Party-Agents/Credential-Switching.md),
ACS-AREQ1). That is measured, never assumed, with the agent's vanilla
configuration
([Credential-Switching-Measurement.md](../../specs/3rd-Party-Agents/Credential-Switching-Measurement.md)):

1. Add an agent profile to `scripts/probe_agent_credential_switch.py`: the
   native login writer (the exact format the agent's own login writes), the
   hosts it reaches, the answers its protocol needs (or a
   `test_server_type`), its headless command, its TUI command, first-run
   dialogs and ready pattern, and, where they exist, its second-session login,
   programmatic login and UI login automation. Add the agent to `NIX_AGENTS`
   so the coverage gate covers its pinned versions. Extend
   `scripts/test_probe_agent_credential_switch.py` for anything new in the
   classification.
2. Measure every pinned version: `just probe-agent-credential-switch-versions
<agent> pinned`, and the other methods for the default version:
   `just probe-agent-credential-switch-methods <agent>`. Commit
   `agent-credential-switching/<agent>.jsonl`.
3. Write the agent spec's `Credential switching` section from
   `just probe-agent-credential-switch-render <agent>`: results per version
   range and method, the probe configuration and date, and the strategy the
   decision rules select per range; add the agent's row to
   [Credential-Switching.md § Selected strategy](../../specs/3rd-Party-Agents/Credential-Switching.md#selected-strategy).
4. `just check-agent-credential-switch-coverage` passes.

Never run the probe against a real login: it builds its own temporary home and
fake accounts and runs the agent without network access.

---

## 14) Health Probes, Models CLI, Nix, and Catalog Surfaces

### 14.1 Checklist

- `crates/ah-cli/src/health/agents/<agent>.rs`: version + auth probe; wire in `mod.rs`
- `crates/ah-cli/src/agent/models.rs`: `ah agent models --agent <agent>`
- `nix/package-sets/tools.nix`: agent binary on PATH in dev shell (package, overlay, or documented hook)
- `nix/agent-versions.nix` + `scripts/{discover,update}-agent-versions.py`: rolling multi-version window (see [§14.2](#142-multi-version-compatibility-rolling-window)) so the pin auto-refreshes in CI and never rots
- `crates/ah-core/src/agent_catalog.rs` + `agent_catalog_tests.rs`
- `crates/ah-tui/src/view_model/agents_selector_model.rs`: PRIORITY list
- `crates/ah-rest-server/src/models.rs`: OpenAPI `AgentSoftware` schema includes variant
- [Configuration.md](../../specs/Configuration.md): `agent-preference` examples
- [CLI.md](../../specs/CLI.md) and [AGENTS.md](../../AGENTS.md): command index entries

### 14.2 Multi-version compatibility (rolling window)

Agents ship fast and their behavior drifts between builds — a native-TUI dialog,
a wire protocol, or an auth handshake can change from one release to the next. AH
therefore keeps a **rolling window of recent versions** of each agent installed
side-by-side (see
[Multi-Version-Agent-Compatibility.milestones.org](../../milestones/Multi-Version-Agent-Compatibility.milestones.org)),
so the E2E matrix runs against the versions users actually have and a stale pin
can never silently rot. Skipping this is how an agent ends up pinned to a
months-old broken build.

The source of truth is **`nix/agent-versions.nix`** (version lists + per-version,
per-platform checksums). Two scripts keep it current in CI:

- **`scripts/discover-agent-versions.py`** (read half) — queries upstream, emits
  an advisory unified diff when a new in-window build appears. Add-only.
- **`scripts/update-agent-versions.py`** (write half) — applies the diff,
  downloads + hashes each new archive, and prunes builds that aged out of the
  60-day window. Run daily by `.github/workflows/update-agent-versions.yml`.

Both share `scripts/agent_versions_common.py`.

**Distribution channels.** The `TOOLS` list in `agent_versions_common.py` drives
discovery; each entry declares a `channel` and the generic discover/update loop
dispatches on it:

1. **`channel: "github"`** — GitHub Releases + semver tags (claude-code, codex,
   goose, opencode). Give a `releases_url` and per-platform targets.
2. **`channel: "npm"`, `sha_shape: "npm-integrity"`** — a single JS package from
   the npm registry (gemini, qwen). Give `npm_package` + the registry packument
   URL; the version hash is the package's SRI integrity.
3. **`channel: "npm"`, `sha_shape: "npm-platform"`** — a JS loader that execs a
   per-platform native package (copilot). Give `npm_platform_packages`.

Adding an agent in one of these channels is a `TOOLS` entry + a Nix builder
(`mkGithubVersions "<slug>"` / `mkNpmVersions "<slug>"`, or a specific
`mk<Agent>VersionEntry`).

**Agents with no release feed (cursor — also grok, amp).** These have no
GitHub/npm/PyPI feed: only a vendor CDN / install script exposing the _latest_
build. They are handled OUTSIDE the `TOOLS` loop and live ONLY in
`nix/agent-versions.nix` (never the Windows `toolchain-versions.env`). Cursor is
the reference implementation: `fetch_cursor_latest_version` scrapes
`cursor.com/install`; `discover_cursor_versions` (add-only) and
`prune_cursor_versions` (calendar-date window) drive the list; `cursor_diff`
(discover half) and `apply_cursor_nix_updates` (update half) read/write the nix
file directly. Because only the latest build is discoverable, the window grows
one build per daily CI run. Copy these for a similarly-fed agent.

**Nix wiring (`nix/package-sets/tools.nix`):**

- A version builder: the generic `mkGithubVersions`/`mkNpmVersions`, or a
  specific `mk<Agent>VersionEntry` (e.g. cursor's `pkgs.cursor-cli.overrideAttrs`
  swapping `src` for the per-version, per-platform `fetchurl` + checksum from
  `agent-versions.nix`; add any extra `buildInputs` newer builds need — cursor's
  newer bundles require `zlib` for a prebuilt native module).
- `<agent>-versions` (attrset keyed by version) + `<agent>-default-package`; put
  `<agent>-default-package` in `reviewCodingAgents` (replacing the plain
  `pkgs.<agent>`) so the dev shell serves the pinned default on `$PATH`.
- Add the agent to `agentVersionMatrix` (the on-demand all-agents realization +
  its passthru) and expose `<agent>-versions` in the returned `inherit`. Do NOT
  add it to the interactive `agentVersionSymlinks` (claude+codex only) or export
  `AH_INSTALLED_<AGENT>_VERSIONS` from `devshell.nix` — only claude-code/codex are
  force-built at `nix develop`; every other agent is realized on demand
  (`nix build .#agentVersionMatrix`) so a shell entry doesn't download gigabytes.
  `agentVersionPackagingCheck` asserts claude+codex build and self-report their
  version; the rest are validated when `agentVersionMatrix` is built in CI.

**`nix/agent-versions.nix`:** add `<agent>-default`, the `<agent>` version list,
and the per-version × per-platform checksum attrset (`<agent>-sha256` for a plain
hex-per-platform shape like claude-code/cursor, or `<agent>-sources` when each
platform also needs a target triple like codex). Fetch checksums with
`nix-prefetch-url <url> | nix-hash --to-base16` (or let the update script compute
them).

**Credential switching on every version change.** A version added to the
window needs its credential-switch measurement before it merges:
`just check-agent-credential-switch-coverage` (a prek hook on
`nix/agent-versions.nix` and a merge gate in
`.github/workflows/agent-version-matrix.yml`) names each pinned version without
records, and `just probe-agent-credential-switch-versions <agent> <versions>`
measures them ([section 13.2](#132-credential-switching-measurement-required)).
If the new records change a version range's results, update the agent spec's
`Credential switching` section in the same change.

**Tests.** Add a case to `scripts/test_discover_agent_versions.py` (a cache
fixture + a pinned `--now`) proving the new build is proposed and out-of-window
builds are filtered. For the non-GitHub shape, the fixture is a
`cursor-install.txt`-style latest-build file rather than a `*-releases.json`
snapshot.

The E2E matrix reads the version pin from
`tests/e2e-tests/acp-client-runs-scenario/src/agent_types.rs`; keep it aligned
with the default you set in `agent-versions.nix`.

---

## 15) REST, Task Executor, and Production Wiring

Verify the agent is accepted on every production enumeration path:

- `ah-rest-server` handlers: task/session/vm_session launch with `agent: <your-agent>`
- `tests/e2e-tests/task-executor-integration/`: ACP wrappers if agent-enumerated
- `crates/ah-rest-server/src/acp_bridge.rs` and `acp/transport.rs`
- `ah task`, `ah implement`, `ah review` agent selection (if enumerated)
- `llm-api-proxy/tests/anti_halting_assertions.rs` if stall detection differs

---

## 16) Extended E2E Matrix Expansion

After ACP infrastructure (section 8) is in place, add the agent to **all** matrix
vectors — this is the highest-leverage test expansion.

### 16.1 Matrix files to update

Audit with `rg 'AgentType::' tests/e2e-tests/` and extend each agent vector:

- ACP: `matrix_simple.rs`, `matrix_tools.rs`, `matrix_multi_turn.rs`, `matrix_advanced.rs`,
  `matrix_thinking.rs`, `matrix_native_permissions.rs`, `agent_session_capture_matrix.rs`,
  `matrix_harness_parity.rs`, `api_styles.rs`, `expected_events.rs`
- Native TUI: `matrix_native_tui.rs`, `native_tui_parity.rs`, `session_format_roundtrip.rs`,
  `session_format_scenarios.rs`, `harness_matrix.rs`
- Launcher/sandbox: `launcher_recording.rs`, `rest_api_sandbox_matrix.rs`,
  `sandboxed_matrix_*.rs`, `acp_bridge_parity.rs`, `rest_harness_real_agent.rs`
- Resume/fault: `resume_from_ahr_matrix.rs`, `session_file_ahr_agreement.rs`,
  `cross_client_resume.rs`, `tests/agent-matrix/stuck-commands/`,
  `tests/agent-matrix/sandbox-modes/`
- Optional: `live_<agent>.rs` (`#[ignore]`, manual CI) mirroring `live_codex.rs`

Document agent-specific skip conditions in matrix_runner compatibility notes.

---

## 17) E2E Tests with Scenario Files

E2E tests verify that output matchers and session watchers correctly detect messages when running real agents against the LLM API Proxy.

### 17.1 Create scenario files

Create scenarios in `tests/scenarios/e2e/` or `tests/e2e-tests/native-tui-mode/scenarios/`:

```yaml
# your-agent-simple-message.yaml
---
timeline:
  - llmResponse:
      - assistant:
          - [100, "I'll help you with that task."]
  - agentToolUse:
      toolName: 'readFile'
      args: { path: 'README.md' }
  - llmResponse:
      - assistant:
          - [100, "I've read the file. Here's what I found..."]
```

### 17.2 Create E2E tests

Add tests in `tests/e2e-tests/native-tui-mode/tests/`:

```rust
#[tokio::test]
#[ignore = "requires your-agent binary"]
async fn test_your_agent_message_detection_via_scenario() {
    // 1. Start LLM API Proxy with scenario
    // 2. Spawn agent pointing to proxy
    // 3. Capture PTY output and/or monitor session file
    // 4. Verify detected messages match scenario llmResponse.assistant blocks
}
```

### 17.3 Test checklist

- [ ] Message detection matches scenario's `llmResponse.assistant` count
- [ ] Message content matches (allowing for formatting differences)
- [ ] Tool output is NOT detected as agent messages
- [ ] Multi-turn conversations work correctly
- [ ] Unicode and special characters handled properly

---

# Appendix 1: Quick Implementation Checklist

Condensed checklist for full-parity agent integration. See sections 1–17 for detail.
For a worked example campaign file, copy
[Grok-Build-Integration.milestones.org](../../milestones/Grok-Build-Integration.milestones.org).

## Phase 1: Research & Specification (sections 1–3, M0–M2)

### Files to Create

- [ ] `specs/3rd-Party-Agents/YourAgent.md` (from template)
- [ ] `specs/<Agent>-Integration.milestones.org` (campaign tracker; Appendix 3)

### Research Tasks

- [ ] Clone/vendor agent source if open source (`vendor/`, nix flake overrides)
- [ ] Determine ACP support — drives integration path (ACP-first vs Native TUI)
- [ ] Document session file location, format, and `tool_use_id` correlation fields
- [ ] Document credential storage, auth modes, and reload behavior
- [ ] Document onboarding bypass and monitoring transport policy (MITM hosts, TLS stack)
- [ ] Research hooks, checkpointing, MCP configuration (template questions)
- [ ] PoC against LLM API Proxy; capture terminal output and session artifacts (M1)

## Phase 2: Core Adapter (sections 4–6, M3–M6)

### Files to Create

- [ ] `crates/ah-agents/src/your_agent.rs`

### Files to Modify

- [ ] `crates/ah-agents/Cargo.toml` — feature flag
- [ ] `crates/ah-agents/src/lib.rs` — registry (5 points)
- [ ] `crates/ah-domain-types/src/agent.rs` — `AgentSoftware` + all helper arms
- [ ] `crates/ah-cli/src/agent/start.rs` — 8 integration points
- [ ] `crates/ah-cli/src/common_agent_flags.rs` — model flag + ACP mapping tests
- [ ] `crates/ah-cli/src/session_file_cmd.rs` — `SessionFileAgent` variant
- [ ] `crates/llm-api-proxy/src/scenario/tool_profiles.rs` — tool mapping
- [ ] `crates/ah-core/src/observed_events.rs` — `AgentType` variant

### AgentExecutor Trait

- [ ] `name()`, `detect_version()`, `config_dir()`, `prepare_launch()`
- [ ] `credential_paths()`, `get_user_api_key()`, `export_session()`, `import_session()`
- [ ] `parse_output()`; `CredentialAcquirer` stub or full impl (tier-1: full in M18)

## Phase 3: Launchers & ACP (sections 7–8, M6–M7)

- [ ] `ah <your-agent>` direct launcher in `agent_launchers.rs` + `lib.rs`
- [ ] `recording_env_vars_for_agent`, monitoring defaults, `--no-monitoring` degraded profile
- [ ] `AgentType::YourAgent` in acp-client-runs-scenario (`agent_types.rs`, `agent_launcher.rs`)
- [ ] Handshake E2E tests (`your_agent_integration.rs`)

## Phase 4: Session Pipeline (sections 9–11, M8–M10)

- [ ] Output matcher + `message_detector.rs` wiring (Native TUI; skip if ACP-only with no PTY path)
- [ ] Session file watcher with `tool_id` population for event fusion
- [ ] Session writer + `SessionForker::register_writer` on production paths
- [ ] `docs/research/<Agent>-Session-File-Format.md`
- [ ] Question automation & capability model (section 9.5): `QuestionAgent` variant +
      `software_key`; honest `AgentCapability` + `AgentModeDescriptor` entries; native-TUI
      recognizer verdict; captured `agent-requests/` fixtures; `known_tool_names` +
      `question_agent_of` wiring

## Phase 5: Monitoring & Credentials (sections 12–13, M17–M18)

- [ ] `request_capture_default_routes`, MITM parsers, transparent AHR matrix cases
- [ ] `just test-mitm-<agent>` + `test_mitm_agent.py` entry
- [ ] Tier-1: `ah credentials add/import/reauth`, managed-home projection, fault-injection row

## Phase 6: Catalog & Production (sections 14–15, M15, M19)

- [ ] Nix devshell binary, health probe, `ah agent models`, agent catalog, TUI picker
- [ ] REST/OpenAPI schema, WebUI catalog, Configuration.md examples
- [ ] Task executor, ACP bridge, `ah task` / `ah implement` acceptance

## Phase 7: Matrix Closure & Sign-off (sections 16–17, M11–M14, M20, M16)

- [ ] Extend all ACP, Native TUI, launcher, sandbox, resume, and fault matrices
- [ ] Native-TUI question matrix cell (`native_tui_question_verdict` + scenario) — both
      auto-answer modes; honest tracked-skip/unsupported verdict
- [ ] Scenario E2E tests; optional `live_<agent>.rs` smoke
- [ ] Architecture tables, AHR-Event-Fusion agent row, `just lint-rust`, `prek run`

### Quick Commands

```bash
just lint-rust
just test-rust-package ah-agents
just test-rust-package acp-client-runs-scenario   # after ACP wiring
cargo run --bin ah agent start --agent your-agent --prompt "hello"
cargo run --bin ah your-agent --help              # direct launcher
```

## References

- **Architecture**: [Agent Integration Architecture](../architecture/agent-integration-architecture.md)
- **Campaign template**: [Grok-Build-Integration.milestones.org](../../milestones/Grok-Build-Integration.milestones.org)
- **Milestones spec**: [Milestones-Files.md](../../ah-lib/specs/Milestones-Files.md)
- **Code examples**: `crates/ah-agents/src/{opencode,goose,claude,codex}.rs`
- **Direct launchers**: [CLI-Direct-Launchers.milestones.org](../../milestones/CLI-Direct-Launchers.milestones.org)
- **Event fusion**: [AHR-Event-Fusion.md](../../specs/AHR-Event-Fusion.md)

---

# Appendix 2: Synthetic HOME Environment

Agent Harbor can run third-party agents with a **synthetic HOME directory** instead of the user's real `$HOME` when isolation and security are required. This design choice provides several critical benefits:

## Why Synthetic HOME?

1. **Configuration Isolation**: The agent reads and writes its configuration and state under the synthetic HOME, not in the user's actual home directory. This is separation, not confinement: changing `HOME` removes no filesystem permission, and the process can still open the real home (SSH keys, browser data, personal documents) by absolute path. Keeping an agent out of those files is the job of the sandbox ([Sandbox-Profiles.md](../../specs/Sandbox-Profiles.md)), which a launch combines with the synthetic HOME when isolation is required.

2. **Reproducible Sessions**: Each agent invocation gets a clean, controlled environment whose configuration and session state can be exported/imported for debugging and collaboration. An export never carries credentials (§ 5.2).

3. **Credential Management**: Agent Harbor can precisely control which credentials and configuration files are available to each agent, preventing credential leakage between different tools.

4. **Session Portability**: The synthetic HOME can be packaged and transferred between machines, enabling consistent agent behavior across environments.

## Implementation Requirements

When implementing an agent adapter to support synthetic HOME environments, you should:

- **Respect the synthetic HOME**: When `AgentLaunchConfig.home_dir` is provided, ensure all file operations use this directory instead of the real `$HOME`.
- **Handle credential copying**: Use the credential management APIs to selectively copy required auth files to the synthetic HOME when `copy_credentials` is enabled.
- **Support config isolation**: Allow the agent to read configuration from the synthetic environment when isolation is requested.
- **Implement session export/import**: Provide `export_session()` and `import_session()` methods to package the synthetic HOME's configuration and session state for portability, without the files `credential_paths()` names (§ 5.2).

While not all cases require this level of isolation, supporting synthetic HOME environments enables Agent Harbor's advanced security features like workspace sharing and reproducible agent sessions.

> TODO: Add examples of how to run the agents with `just manual-test-agent-start` once it is stable

---

# Appendix 3: Milestone Tracking for New Agent Integration

When integrating a new agent, create a **`.milestones.org` campaign file** to track
progress systematically (preferred over legacy `.status.org` files):

```
specs/<Agent-Name>-Integration.milestones.org
```

Follow [Milestones-Files.md](../../ah-lib/specs/Milestones-Files.md) for structure and
lint rules. The canonical full-parity reference campaign is
[Grok-Build-Integration.milestones.org](../../milestones/Grok-Build-Integration.milestones.org)
— copy its Integration Surface Map table and milestone breakdown for new agents.

Legacy `specs/<Agent-Name>-Integration.status.org` files may still exist; new work
should use `.milestones.org`. The template below mirrors the milestone IDs used in this
guide and the Grok campaign (M0–M20 + M16 sign-off). The primary deliverable of the
research phase (M0–M1) is to fill out
[3rd-Party-Agent-Description-Template.md](../../specs/3rd-Party-Agents/3rd-Party-Agent-Description-Template.md).

```org
#+TITLE: <Agent-Name> Integration Status

* Document
  :PROPERTIES:
  :next_steps: Research agent via web search and PoC experimentation
  :last_updated: YYYY-MM-DD
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Integrate <Agent-Name> into Agent Harbor with full Native TUI mode support
  :related_specs: [[file:3rd-Party-Agents/<Agent-Name>.md][Agent Spec]], [[file:../../docs/architecture/agent-integration-architecture.md][Agent Integration Architecture]], [[file:Credentials-Management.md][Credentials Management]]
  :END:

  This initiative tracks the integration of <Agent-Name> into Agent Harbor.

** Agent Overview

   - Website: <URL>
   - Documentation: <URL>
   - GitHub: <URL>
   - Version: <version>
   - License: <license>

** Responsibilities by Crate

   - =ah-agents=: AgentExecutor implementation, output matcher, session watcher
   - =ah-cli=: CLI integration (AgentSoftware, model flags, output format mapping)
   - =ah-core=: AgentType enum variant (if adding new agent type)
   - =ah-credentials=: Credential extraction helpers (if agent has unique credential format)

* Milestones

** M0: Web Research and Documentation Review
   :PROPERTIES:
   :status: pending
   :prerequisites: none
   :END:

   Conduct comprehensive research to answer the questions in
   [[file:3rd-Party-Agents/3rd-Party-Agent-Description-Template.md][3rd-Party-Agent-Description-Template.md]].
   Use web search, official documentation, and community resources.

*** Clone the Agent's Source Repository (if open source)

    Many agents are open source. *Studying the source is the most reliable research method*.

    **** Using Existing Vendor Submodules

    Several agents are already vendored as git submodules in =vendor/=:

    #+BEGIN_SRC bash
    # List existing vendor submodules
    ls vendor/
    # codex  codex-acp  goose  opencode  ...

    # Submodules are auto-initialized by .envrc, or manually:
    git submodule update --init --recursive
    #+END_SRC

    For agents already in =vendor/=, use the existing submodule. For local development
    with modifications, use the flake override targets:

    #+BEGIN_SRC bash
    # Use local vendor/goose instead of remote
    just flake-use-local-goose

    # After modifying vendor/goose, sync flake.nix
    just sync-goose-flake-rev
    #+END_SRC

    **** Adding a New Agent to Vendor

    For new agents not yet in =vendor/=, add as a submodule:

    #+BEGIN_SRC bash
    git submodule add <agent-repo-url> vendor/<agent-name>
    #+END_SRC

    Then integrate with the nix flake following existing patterns (see =flake.nix=
    and =scripts/flake-override.sh=).

    **** What to Search For in Source

    With source access, directly find:
    - *Session file formats*: Search for JSON serialization code instead of reverse engineering
    - *Credential storage*: Grep for config/auth file paths
    - *CLI flags*: Read the argument parser (clap, argparse, etc.)
    - *Environment variables*: Search for =env::var= / =os.environ= / =process.env=
    - *Onboarding bypass*: Find config options that skip first-run flows
    - *Hook systems*: Locate hook registration and execution code

    Document source file references in the agent spec (e.g., =vendor/goose/src/config.rs:42=).

*** Research Questions (from Template)

    The template defines the authoritative list of questions. Key areas include:

    - *Overview*: Website, documentation, source repo, version
    - *Task start-up commands*: CLI invocation, interactive vs non-interactive modes
    - *ACP Support*: Does the agent implement the Agent Control Protocol? (CRITICAL - determines integration path)
    - *Custom hooks*: Does the agent support post-step hooks for Agent Time Travel?
    - *Onboarding bypass*: How to skip setup screens for automated testing
    - *Checkpointing*: Point-in-time restore of chat + filesystem
    - *Session continuation*: Resuming conversations
    - *Session storage*: Where are chat sessions stored and in what format?
    - *MCP server configuration*: How to run with MCP servers
    - *Credentials*: Where are login credentials stored?
    - *Output options mapping*: How do AH options map to native agent options?
    - *Known issues and quirks*: Platform limitations, stability notes

    For open-source agents, answer these by studying the source code directly rather than
    relying solely on documentation or reverse engineering.

*** Integration Path Decision

    *If ACP is supported*: Prioritize ACP mode integration first. ACP provides structured
    protocol messages without terminal parsing complexities. This allows exploring session
    files, credentials, and core behavior without output matcher or interpose shim issues
    getting in the way. Native TUI mode support (M7-M8) can be added later if needed.

    *If ACP is not supported*: Follow the full Native TUI mode path (M7-M8 required).

    See [[file:../../docs/architecture/agent-integration-architecture.md][Agent Integration Architecture]] for details on both execution modes.

*** Deliverables
    - [ ] Clone agent source repo (if open source) and note location in spec
    - [ ] Create =specs/3rd-Party-Agents/<Agent-Name>.md= from template
    - [ ] Answer template questions by studying source code (preferred) or web research
    - [ ] *Determine ACP support status* - this is critical for planning remaining milestones
    - [ ] Cite sources (file paths in cloned repo, or URLs) for each answer
    - [ ] Note which questions require PoC experimentation (M1) to verify

*** Verification
    - Agent spec created with all template sections addressed
    - Source code references included where applicable (e.g., "see =src/config.rs:42=")
    - Each section either has answers or is marked "requires experimentation"

** M1: PoC Experimentation with LLM API Proxy
   :PROPERTIES:
   :status: pending
   :prerequisites: M0
   :END:

   Validate research findings and fill in gaps by running the agent against
   [[file:../../crates/llm-api-proxy/README.md][LLM API Proxy]]. This empirically answers template questions
   that web research couldn't resolve.

   See [[file:../../docs/architecture/agent-integration-architecture.md][Agent Integration Architecture]] for the "mock only the LLM" testing approach.

*** Experiment Setup

    #+BEGIN_SRC bash
    # Start LLM API Proxy in recording mode
    llm-api-proxy --record /tmp/<agent>-experiment.jsonl --port 18080

    # Configure agent to use proxy (agent-specific env vars)
    export <AGENT>_API_BASE="http://127.0.0.1:18080"
    export <AGENT>_API_KEY="test-key"

    # Run agent with simple prompt, observe behavior
    <agent-binary> "Create a file hello.py that prints hello world"
    #+END_SRC

*** Template Questions to Validate/Answer Empirically

    - *Session storage*: Locate actual session files, capture format examples
    - *Onboarding bypass*: Discover which prompts appear, test bypass methods
    - *Output options mapping*: Test =--json=, =--print=, etc. to fill mapping table
    - *Environment variables*: Verify which env vars control API endpoints

*** Deliverables
    - [ ] Successfully run agent against LLM API Proxy
    - [ ] Capture sample terminal output (with ANSI codes)
    - [ ] Capture sample session files with example entries
    - [ ] Complete the "Session File Format" section in agent spec
    - [ ] Complete the "Output Options Mapping" table in agent spec
    - [ ] Document any gaps or surprises discovered

*** Verification
    - Agent spec has all template sections answered (web research + experimentation)
    - Session file format documented with real examples

** M2: Onboarding Bypass and Minimal Config
   :PROPERTIES:
   :status: pending
   :prerequisites: M1
   :END:

   Configure agent to bypass initial setup screens for automated testing.
   Document the minimal configuration required for clean, non-interactive launch.

   See [[file:3rd-Party-Agents/Claude-Code.md][Claude-Code.md]] "How to skip onboarding screens" section for reference.

*** Deliverables
    - [ ] Identify all interactive prompts during first launch
    - [ ] Document config files/env vars to skip each prompt
    - [ ] Create minimal config template for synthetic HOME
    - [ ] Test automated launch without human intervention
    - [ ] Update agent spec with "Skip Onboarding" section

*** Verification
    - test_name: agent_starts_without_prompts
      description: Agent starts and accepts prompt without interactive onboarding
      status: pending

    - test_name: agent_uses_custom_api_endpoint
      description: Agent routes API calls to configured custom endpoint
      status: pending

** M3: Credential Discovery and Documentation
   :PROPERTIES:
   :status: pending
   :prerequisites: M2
   :END:

   Document credential storage locations and formats. This informs the
   [[file:Credentials-Management.md][Credentials-Management]] integration.

*** Deliverables
    - [ ] Identify all credential file paths (tokens, API keys, OAuth state)
    - [ ] Document credential file format (JSON, TOML, etc.)
    - [ ] Identify secure storage mechanisms (keychain, encrypted files)
    - [ ] Document credential refresh/expiry behavior
    - [ ] Update agent spec "Credentials" section

*** Files to Reference
    - =crates/ah-agents/src/claude.rs=: =credential_paths()=, =get_user_api_key()=
    - =crates/ah-agents/src/codex.rs=: Codex credential handling
    - =specs/Credentials-Management.md=: Overall credential architecture

*** Verification
    - Credential paths documented and verified on at least one OS
    - Can extract API key programmatically from credential files

** M4: Session File Format Documentation
   :PROPERTIES:
   :status: pending
   :prerequisites: M1
   :END:

   Document the agent's native session file format. This is critical for
   implementing the SessionFileWatcher in M8.

*** Deliverables
    - [ ] Identify session file path pattern (with placeholders)
    - [ ] Document JSONL/JSON schema with field descriptions
    - [ ] Capture 3-5 example session entries (varied: messages, tools, errors)
    - [ ] Document message entry structure (role, content, timestamps)
    - [ ] Document tool use entry structure (name, input, output)
    - [ ] Update agent spec "Session File Format" section

*** Files to Reference
    - =crates/ah-agents/src/session_watchers/claude_code.rs=: Claude JSONL parsing
    - =crates/ah-agents/src/session_watchers/codex.rs=: Codex rollout.jsonl parsing
    - =specs/3rd-Party-Agents/Claude-Code.md=: Session file documentation

*** Verification
    - Session file format fully documented with examples
    - Can manually parse session entries and extract messages

** M5: Core AgentExecutor Implementation
   :PROPERTIES:
   :status: pending
   :prerequisites: M2, M3
   :END:

   Implement the AgentExecutor trait for launching the agent.
   See [[file:../../crates/ah-agents/src/traits.rs][traits.rs]] for trait definition.

*** Deliverables
    - [ ] Create =crates/ah-agents/src/<agent>.rs=
    - [ ] Implement =name()=, =detect_version()=, =config_dir()=
    - [ ] Implement =prepare_launch()= with env vars, flags, stdio config
    - [ ] Implement =credential_paths()=, =get_user_api_key()=
    - [ ] Implement =export_session()=, =import_session()=
    - [ ] Add feature flag to =crates/ah-agents/Cargo.toml=
    - [ ] Wire into agent registry in =crates/ah-agents/src/lib.rs=

*** Files to Modify
    - =crates/ah-agents/Cargo.toml=: Add feature flag
    - =crates/ah-agents/src/lib.rs=: Module declaration, =agent_by_name()=, =available_agents()=
    - =crates/ah-domain-types/src/agent.rs=: =AgentSoftware::<Agent>= + all helper match arms
    - =crates/ah-core/src/observed_events.rs=: =AgentType::<Agent>= for session forking

*** Verification
    - test_name: test_<agent>_parse_version
      description: Version parsing works for various output formats
      status: pending
      location: crates/ah-agents/src/<agent>.rs

    - test_name: test_<agent>_config_dir
      description: Config directory path is correct for given HOME
      status: pending
      location: crates/ah-agents/src/<agent>.rs

    - test_name: test_<agent>_credential_paths
      description: Credential paths list includes expected files
      status: pending
      location: crates/ah-agents/src/<agent>.rs

** M6: CLI Integration and Direct Launcher
   :PROPERTIES:
   :status: done
   :prerequisites: M5
   :END:

   Wire =ah agent start=, direct launcher =ah <agent>=, =common_agent_flags=,
   =session_file_cmd=, and monitoring defaults.
   See guide sections 6–7 and [[file:CLI-Direct-Launchers.milestones.org][CLI Direct Launchers]].

*** Deliverables
    - [ ] =ah agent start= integration (8 points in =start.rs=)
    - [ ] =ah <agent>= direct launcher (=define_agent_launcher!= in =agent_launchers.rs=)
    - [ ] =common_agent_flags.rs= model flag + ACP mapping tests
    - [ ] =SessionFileAgent::<Agent>= in =session_file_cmd.rs=
    - [ ] =recording_env_vars_for_agent= and monitoring wrap (degraded =--no-monitoring= profile)
    - [ ] =tool_profiles.rs= scenario tool mapping

*** Verification
    - =cargo run --bin ah agent start --agent <agent> --prompt "hello"= works
    - =cargo run --bin ah <agent> --help= works
    - =test_all_agent_launchers_exist= passes

** M7: ACP Test Infrastructure
   :PROPERTIES:
   :status: pending
   :prerequisites: M5, M6
   :conditional: Skip if agent has no ACP support
   :END:

   Add =AgentType::<Agent>= to acp-client-runs-scenario; handshake E2E tests.
   See guide section 8.

*** Deliverables
    - [ ] =agent_types.rs=, =agent_launcher.rs= spawn logic
    - [ ] =<agent>_integration.rs= handshake + simple prompt tests
    - [ ] Optional =agent-requests/<agent>/= fixtures

*** Verification
    - =e2e_<agent>_acp_handshake= passes when binary available

** M8: Session File Watcher
   :PROPERTIES:
   :status: pending
   :prerequisites: M4, M5
   :END:

   Implement =SessionFileWatcher=; wire =message_detector.rs=.
   Required even when ACP is supported. See guide section 10.

*** Deliverables
    - [ ] =session_watchers/<agent>.rs= with =tool_id= for event fusion
    - [ ] =infer_agent_type_from_path()= update
    - [ ] =get_matcher_for_agent()= wired (not =NullOutputMatcher=)

*** Verification
    - Session watcher unit tests pass

** M9: Output Matcher (Native TUI Mode)
   :PROPERTIES:
   :status: pending
   :prerequisites: M1, M5
   :conditional: Skip if agent supports ACP - only needed for PTY parsing
   :END:

   Implement AgentOutputMatcher for detecting messages from PTY output.
   This enables real-time message capture in Native TUI mode.

   *Note*: If the agent supports ACP (determined in M0), this milestone can be deferred.
   ACP provides structured protocol messages without terminal parsing. However, consider
   implementing this later if Native TUI mode fallback is desired.

   See [[file:../../docs/architecture/agent-integration-architecture.md][Agent Integration Architecture]] for the event capture pipeline
   and [[file:../../crates/ah-agents/src/output_matchers/mod.rs][output_matchers/mod.rs]] for trait definition.

*** Deliverables
    - [ ] Create =crates/ah-agents/src/output_matchers/<agent>.rs=
    - [ ] Implement =is_tool_start()= - returns =Option<String>= (tool name) if line starts tool execution
    - [ ] Implement =is_tool_end(line, tool_name)= - takes tool name from =is_tool_start=
    - [ ] Implement =is_agent_message()= - detect message indicator patterns
    - [ ] Implement =extract_message_content()= - strip prefixes, extract text
    - [ ] Implement =is_tool_output()= - distinguish tool results from messages
    - [ ] Handle ANSI escape codes (use =strip_ansi_codes()= from =text_utils.rs=)
    - [ ] Handle multi-line messages (use =MessageBuffer= if needed)
    - [ ] Add unit tests with sample terminal output from M1

*** Files to Reference
    - =crates/ah-agents/src/output_matchers/claude_code.rs=: Activity indicator pattern
    - =crates/ah-agents/src/output_matchers/codex.rs=: Shell prompt heuristics
    - =crates/ah-agents/src/output_matchers/text_utils.rs=: ANSI stripping, MessageBuffer

*** Verification
    - test_name: test_<agent>_is_agent_message
      description: Correctly identifies message lines vs other output
      status: pending
      location: crates/ah-agents/src/output_matchers/<agent>.rs

    - test_name: test_<agent>_extract_message_content
      description: Extracts clean text content from formatted output
      status: pending
      location: crates/ah-agents/src/output_matchers/<agent>.rs

    - test_name: test_<agent>_is_tool_output
      description: Distinguishes tool output from agent messages
      status: pending
      location: crates/ah-agents/src/output_matchers/<agent>.rs

** M10: Session Writer and Forking
   :PROPERTIES:
   :status: pending
   :prerequisites: M4, M8
   :END:

   Session writer for Agent Time Travel; production =register_writer= wiring.
   See guide section 11.

*** Deliverables
    - [ ] =<agent>_session/= writer module
    - [ ] =SessionForker::register_writer(AgentType::<Agent>, …)= on REST/time-travel path
    - [ ] =docs/research/<Agent>-Session-File-Format.md=

** M11–M14: Matrix Expansion
   :PROPERTIES:
   :status: pending
   :prerequisites: M7, M8, M9, M10
   :END:

   Extend ACP, Native TUI, launcher/sandbox, resume/fault matrices.
   See guide section 16 and [[file:Grok-Build-Integration.milestones.org][Grok campaign M11–M14]].

** M15: Nix, Health, Catalog, UI
   :PROPERTIES:
   :status: pending
   :prerequisites: M5, M6
   :END:

   Devshell binary, health probe, models CLI, TUI/REST/WebUI catalog.
   See guide section 14.

** M17: MITM and AHR Event Fusion
   :PROPERTIES:
   :status: pending
   :prerequisites: M5, M6, M8
   :END:

   Transparent request capture, fusion correlation, =just test-mitm-<agent>=.
   See guide section 12 and [[file:AHR-Event-Fusion.md][AHR Event Fusion]].

** M18: Full Credentials Management
   :PROPERTIES:
   :status: pending
   :prerequisites: M3, M5, M6, M17
   :END:

   Tier-1 =ah credentials=* parity. See guide section 13.

** M19: REST and Production Wiring
   :PROPERTIES:
   :status: pending
   :prerequisites: M6, M7, M10
   :END:

   Task executor, ACP bridge, =ah task= / =ah implement=. See guide section 15.

** M20: Extended E2E Closure
   :PROPERTIES:
   :status: pending
   :prerequisites: M11, M12, M13, M14
   :END:

   Audit remaining agent vectors; optional live smoke tests. See guide sections 16–17.

** M16: Documentation and Campaign Sign-off
   :PROPERTIES:
   :status: pending
   :prerequisites: M11, M12, M13, M14, M15, M17, M18, M19, M20
   :END:

   Final documentation, parity checklist closure, lint/test gates.
   Depends on all implementation milestones (M16 is sign-off, not M10).

*** Deliverables
    - [ ] Architecture tables updated; agent spec finalized
    - [ ] Parity checklist: every Integration Surface Map row complete
    - [ ] =just lint-rust=, =prek run= clean; =ah lint <milestones.org>= clean

* Cross-Spec Dependencies

  - [[file:Credentials-Management.md][Credentials-Management.md]]: Credential storage architecture and CLI commands
  - [[file:../../docs/architecture/agent-integration-architecture.md][Agent Integration Architecture]]: Native TUI mode event capture pipeline (M7-M8)
  - [[file:Scenario-Format.md][Scenario-Format.md]]: YAML scenario format for E2E tests
  - [[file:../../tests/e2e-tests/acp-client-runs-scenario/ACP-Scenario-Test-Design.md][ACP Client Runs Scenario DESIGN.md]]: "Mock only the LLM" testing approach
  - [[file:3rd-Party-Agents/3rd-Party-Agent-Description-Template.md][Agent Description Template]]: Template for agent spec documents

* Key Implementation References

  - =crates/ah-agents/src/traits.rs=: AgentExecutor trait definition
  - =crates/ah-agents/src/output_matchers/mod.rs=: AgentOutputMatcher trait
  - =crates/ah-agents/src/session_watchers/mod.rs=: SessionFileWatcher trait
  - =crates/ah-agents/src/claude.rs=: Reference implementation (well-documented agent)
  - =crates/ah-agents/src/codex.rs=: Another reference implementation
```

## Using the Template

### For a New Agent

1. **Copy** [Grok-Build-Integration.milestones.org](../../milestones/Grok-Build-Integration.milestones.org)
   to `specs/<Agent-Name>-Integration.milestones.org` (or use the org template above)
2. **Update placeholders** (`<Agent-Name>`, URLs, agent-specific env vars, parity table rows)
3. **Begin with research** (M0): vendor source, ACP decision, template questions
4. **Validate through PoC** (M1) against LLM API Proxy and MITM smoke
5. **Mark milestones** `planned` → `in_progress` → `done` per [Milestones-Files.md](../../ah-lib/specs/Milestones-Files.md)
6. **Update `:last_updated:` and `:current_milestone:`** as you progress
7. **Add verification blocks** with `test_name`, `status`, and `file` paths
8. **Adjust milestones** for agent-specific gaps (e.g. skip `matrix_thinking` if no thinking blocks)

### For Improving an Existing Agent

When improving support for an agent that already has partial implementation:

1. **Create campaign file if none exists** — copy Grok campaign or template to
   `specs/<Agent-Name>-Integration.milestones.org`
2. **Audit current state** against the milestones:
   - Check `crates/ah-agents/src/<agent>.rs` — AgentExecutor? (M5)
   - Check `crates/ah-cli/src/agent_launchers.rs` — direct launcher? (M6)
   - Check acp-client-runs-scenario — `AgentType` and matrix vectors? (M7, M11)
   - Check output matcher + session watcher + session writer (M8–M10)
   - Check MITM routes and `just test-mitm-<agent>` (M17)
   - Check `ah credentials` support (M18)
   - Check spec + parity table rows (M0–M4, M16)
   - Run existing tests to verify what works
3. **Mark completed milestones** as `done` with `:completed: YYYY-MM-DD`
4. **Identify gaps** - which milestones are partially done or missing?
5. **Set `:current_milestone:`** to the first incomplete milestone
6. **Document blockers** - note any issues discovered during audit
7. **Proceed from current state** - no need to redo completed work

Example audit for an existing agent:

```
M0: done (spec exists)
M1: done (we've run the agent before)
M2: in_progress (onboarding bypass partially documented)
M3: done (credentials documented)
M4: pending (session file format not yet documented)
M5: done (AgentExecutor implemented)
M6: done (Grok CLI integration complete — ah grok launcher, start.rs wiring, common_agent_flags)
M7: pending (no output matcher yet)
M8: pending (no session watcher yet)
M9: pending (no E2E tests yet)
```

## Status Values

- `pending` - Not yet started
- `in_progress` - Currently being worked on
- `done` - Completed (add `:completed: YYYY-MM-DD` property)
- `blocked` - Waiting on external dependency

## Tips

- **Research first**: M0-M1 establish the foundation - don't skip to implementation
- **PoC validates research**: M1 experimentation often reveals undocumented behavior
- Use sub-agents to implement milestones systematically
- Verify each milestone with automated tests before marking complete
- Reference existing implementations (Claude Code, Codex, Goose) for patterns
- Keep the agent spec document updated as you discover new information
- Link to related specs and key files in milestone descriptions
