# How to Add Support for New Agents

This guide explains the steps to integrate a third‑party agent into Agent Harbor (AH): documenting the agent, running it locally, understanding AH CLI's abstraction, implementing the adapter in `ah-agents`, and adding Native TUI mode support (output parsing and session file monitoring).

> Paths below are relative to the repo root.
>
> For the big picture of how agents integrate with Agent Harbor, see [Agent Integration Architecture](../architecture/agent-integration-architecture.md).

---

## Definition of Done (DoD)

An agent is “done” when:

- Can be started via: `cargo run --bin ah agent start --agent <your-agent> --prompt "write simple hello world python program" < --additional-flags>`.
- Adapter runs with a synthetic HOME directory for isolation and security (see [Appendix 2: Synthetic HOME Environment](#appendix-2-synthetic-home-environment)).
- Credentials resolve without leaking secrets; session export/import works.
- `agent_by_name("your-agent")` and `available_agents()` return it.
- Appears in CLI help `cargo run --bin ah agent start --help`.
- Unit tests pass; no clippy warnings; code is rustfmt-clean.
- Spec document exists under `specs/Public/3rd-Party-Agents/`.

## 1) Research the new agent and write its spec

Create a new document in:

```
specs/Public/3rd-Party-Agents/<Agent-Name>.md
```

Use the template at: [3rd-Party-Agent-Description-Template.md](../../specs/Public/3rd-Party-Agents/3rd-Party-Agent-Description-Template.md)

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
- `export_session(home_dir)` / `import_session(archive, home_dir)` → tar.gz round‑trip of the agent’s config dir for portability.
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

**ah-core**

- `crates/ah-core/src/agent_types.rs`: add enum variant (if missing).
- Optional binary detection: `crates/ah-core/src/agent_binary.rs` (binary name + tools profile).

**ah-cli**

- `crates/ah-cli/src/agent/start.rs` (8 points):
  - Add to `AgentSoftware`
  - Add to `From<AgentSoftware> for AgentType`
  - `--your-agent-model` flag
  - Agent executor creation
  - Proxy configuration
  - Model selection logic
  - `build_home_dir()` naming
  - Ensure not in `run_legacy_agent()` fallback

> Advice
>
> This step too can be performed by local agent.

---

## 7) Implement Output Matcher for Native TUI Mode (M6)

If the agent runs in Native TUI mode (not ACP), you need to implement an output matcher to detect agent messages from terminal output. This enables Agent Harbor to capture the agent's explanations and reasoning for the ObservedEventTimeline.

### 7.1 Files to create/modify

- `crates/ah-agents/src/output_matchers/your_agent.rs` — new matcher implementation
- `crates/ah-agents/src/output_matchers/mod.rs` — add module and factory function

### 7.2 Implementation requirements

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

### 7.3 Tests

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

## 8) Implement Session File Watcher (M8)

If the agent writes session files (JSONL or JSON conversation logs), implement a session file watcher. This is **required** for full Agent Harbor integration, even if the agent supports ACP.

The session file watcher enables:

- **Session forking**: Reading existing sessions to fork from a specific point
- **Time travel**: Navigating session history for replay and debugging
- **E2E testing**: Delivering events to LocalTaskManager/RemoteTaskManager
- **Session import/export**: Reading session files for migration between machines

> **Note**: Do NOT skip this milestone just because ACP is supported. ACP provides
> real-time events, but the session watcher enables offline session access.

### 8.1 Research session file location and format

1. Find where the agent stores session files:
   - Check agent documentation
   - Run agent and search `~/.config/`, `~/.local/share/`, `~/.<agent>/`
   - Look for JSONL, JSON, or SQLite files created during sessions

2. Document in your agent spec (`specs/Public/3rd-Party-Agents/YourAgent.md`):
   - Session file path pattern (with placeholders like `<session-id>`)
   - File format (JSONL, JSON, etc.)
   - Entry structure (fields, types, message format)

### 8.2 Files to create/modify

- `crates/ah-agents/src/session_watchers/your_agent.rs` — new watcher implementation
- `crates/ah-agents/src/session_watchers/mod.rs` — add module and update `infer_agent_type_from_path()`

### 8.3 Implementation requirements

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

### 8.4 Tests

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

## 9) Add E2E Tests with Scenario Files

E2E tests verify that output matchers and session watchers correctly detect messages when running real agents against the LLM API Proxy.

### 9.1 Create scenario files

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

### 9.2 Create E2E tests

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

### 9.3 Test checklist

- [ ] Message detection matches scenario's `llmResponse.assistant` count
- [ ] Message content matches (allowing for formatting differences)
- [ ] Tool output is NOT detected as agent messages
- [ ] Multi-turn conversations work correctly
- [ ] Unicode and special characters handled properly

---

# Appendix 1: Quick Implementation Checklist

This appendix provides a condensed checklist for agent integration. Refer to the relevant sections for detailed implementation guidance.

## Phase 1: Research & Specification

### Files to Create

- [ ] `specs/Public/3rd-Party-Agents/YourAgent.md` (see section 1)

### Research Tasks

- [ ] Document session file location and format
- [ ] Document credential storage paths
- [ ] Document how to skip onboarding screens
- [ ] Document output format patterns (for Native TUI mode)

## Phase 2: Core Implementation (Sections 4-6)

### Files to Create

- [ ] `crates/ah-agents/src/your_agent.rs` (see section 5.2)

### Files to Modify

- [ ] `crates/ah-agents/Cargo.toml` - Add feature flag
- [ ] `crates/ah-agents/src/lib.rs` - Add registry integration (5 points)
- [ ] `crates/ah-cli/src/agent/start.rs` - Add CLI integration (8 points)
- [ ] `crates/ah-core/src/agent_types.rs` - Add enum variant (if needed)

### AgentExecutor Trait (9 required methods)

- [ ] Basic methods: `name()`, `detect_version()`, `config_dir()`
- [ ] Launch: `prepare_launch()` with env vars, stdio, flags
- [ ] Credentials: `credential_paths()`, `get_user_api_key()`
- [ ] Sessions: `export_session()`, `import_session()`
- [ ] Output: `parse_output()`

## Phase 3: Native TUI Mode Support (Sections 7-9)

### Output Matcher (M6)

- [ ] `crates/ah-agents/src/output_matchers/your_agent.rs` - AgentOutputMatcher impl
- [ ] `crates/ah-agents/src/output_matchers/mod.rs` - Register matcher
- [ ] Unit tests for message detection patterns

### Session File Watcher (M8)

- [ ] `crates/ah-agents/src/session_watchers/your_agent.rs` - SessionFileWatcher impl
- [ ] `crates/ah-agents/src/session_watchers/mod.rs` - Register watcher, update path inference
- [ ] Unit tests for JSONL parsing

### E2E Tests (Section 9)

- [ ] Scenario files in `tests/scenarios/e2e/` or `tests/e2e-tests/native-tui-mode/scenarios/`
- [ ] E2E tests that run agent against LLM API Proxy
- [ ] Verify message detection matches scenario expectations

## Phase 4: Verification

### Quick Commands

```bash
just test-rust              # Run all tests
just lint-rust              # Verify no clippy warnings
cargo run --bin ah agent start --agent your-agent --prompt "hello"
```

### Definition of Done

- [ ] Agent starts: `cargo run --bin ah agent start --agent your-agent --prompt "hello"`
- [ ] Appears in help: `cargo run --bin ah agent start --help`
- [ ] All tests pass, no clippy warnings, rustfmt clean
- [ ] Output matcher detects messages correctly (Native TUI mode)
- [ ] Session watcher parses JSONL correctly (if agent has session files)

## References

- **Architecture overview**: [Agent Integration Architecture](../architecture/agent-integration-architecture.md)
- **Implementation details**: Sections 5-9 of this document
- **Code examples**: `crates/ah-agents/src/{gemini,claude,codex}.rs`
- **AgentExecutor trait**: `crates/ah-agents/src/traits.rs`
- **Output matchers**: `crates/ah-agents/src/output_matchers/`
- **Session watchers**: `crates/ah-agents/src/session_watchers/`

---

# Appendix 2: Synthetic HOME Environment

Agent Harbor can run third-party agents with a **synthetic HOME directory** instead of the user's real `$HOME` when isolation and security are required. This design choice provides several critical benefits:

## Why Synthetic HOME?

1. **Security Isolation**: Prevents agents from accessing or modifying sensitive files in the user's actual home directory (SSH keys, browser data, personal documents, etc.).

2. **Reproducible Sessions**: Each agent invocation gets a clean, controlled environment that can be exported/imported for debugging and collaboration.

3. **Credential Management**: Agent Harbor can precisely control which credentials and configuration files are available to each agent, preventing credential leakage between different tools.

4. **Sandboxing**: Limits the attack surface by containing agent file system access to a controlled directory tree.

5. **Session Portability**: The synthetic HOME can be packaged and transferred between machines, enabling consistent agent behavior across environments.

## Implementation Requirements

When implementing an agent adapter to support synthetic HOME environments, you should:

- **Respect the synthetic HOME**: When `AgentLaunchConfig.home_dir` is provided, ensure all file operations use this directory instead of the real `$HOME`.
- **Handle credential copying**: Use the credential management APIs to selectively copy required auth files to the synthetic HOME when `copy_credentials` is enabled.
- **Support config isolation**: Allow the agent to read configuration from the synthetic environment when isolation is requested.
- **Implement session export/import**: Provide `export_session()` and `import_session()` methods to package the synthetic HOME for portability.

While not all cases require this level of isolation, supporting synthetic HOME environments enables Agent Harbor's advanced security features like workspace sharing and reproducible agent sessions.

> TODO: Add examples of how to run the agents with `just manual-test-agent-start` once it is stable

---

# Appendix 3: Status.org Milestone Template for New Agent Integration

When integrating a new agent, create a status.org file to track progress systematically:

```
specs/Public/<Agent-Name>-Integration.status.org
```

Use this template as a starting point. The primary deliverable of the research phase (M0-M1)
is to fill out the [3rd-Party-Agent-Description-Template.md](../../specs/Public/3rd-Party-Agents/3rd-Party-Agent-Description-Template.md)
for your agent.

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
    - [ ] Create =specs/Public/3rd-Party-Agents/<Agent-Name>.md= from template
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
    - =specs/Public/Credentials-Management.md=: Overall credential architecture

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
    - =specs/Public/3rd-Party-Agents/Claude-Code.md=: Session file documentation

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
    - =crates/ah-core/src/agent_types.rs=: Add AgentType variant (if needed)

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

** M6: CLI Integration
   :PROPERTIES:
   :status: pending
   :prerequisites: M5
   :END:

   Complete CLI integration with model selection and output options.
   See [[file:../../crates/ah-cli/src/agent/start.rs][start.rs]] for integration points.

*** Deliverables
    - [ ] Add to =AgentSoftware= enum
    - [ ] Add =From<AgentSoftware> for AgentType= conversion
    - [ ] Add =--<agent>-model= flag (if agent supports model selection)
    - [ ] Add output format mapping (text, json, stream-json)
    - [ ] Add to =build_home_dir()= naming
    - [ ] Ensure not in =run_legacy_agent()= fallback

*** Files to Modify
    - =crates/ah-cli/src/agent/start.rs=: 8 integration points (see guide section 6)

*** Verification
    - =cargo run --bin ah agent start --agent <agent> --prompt "hello"= works
    - Agent appears in =cargo run --bin ah agent start --help=
    - Output format options produce expected results

** M7: Output Matcher Implementation (Native TUI Mode Only)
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

** M8: Session File Watcher Implementation
   :PROPERTIES:
   :status: pending
   :prerequisites: M4
   :END:

   Implement SessionFileWatcher for parsing agent session files.
   This is required for multiple Agent Harbor features beyond Native TUI mode.

   *Important*: Do NOT skip this milestone even if ACP is supported.
   The session file watcher is needed for:
   - Session forking (reading existing sessions to fork from)
   - Time travel and session navigation
   - LocalTaskManager/RemoteTaskManager event delivery for E2E testing
   - Session import/export operations

   The watcher complements ACP by enabling offline session access.

   See [[file:../../docs/architecture/agent-integration-architecture.md][Agent Integration Architecture]] for the session watcher role
   and [[file:../../crates/ah-agents/src/session_watchers/mod.rs][session_watchers/mod.rs]] for trait definition.

*** Deliverables
    - [ ] Create =crates/ah-agents/src/session_watchers/<agent>.rs=
    - [ ] Implement =SessionFileWatcher= trait (=start()=, =stop()=, =is_running()=, etc.)
    - [ ] Implement internal parsing logic for agent's JSONL format
    - [ ] Handle =SessionEntryType::AgentMessage= entries
    - [ ] Handle =SessionEntryType::ToolUse= entries (note: =tool_id= is =Option<String>=, field is =args= not =input=)
    - [ ] Handle =SessionEntryType::ToolResult= entries (if output in same entry, emit both)
    - [ ] Update =infer_agent_type_from_path()= in =mod.rs=
    - [ ] Add unit tests with sample session entries from M4

*** Files to Reference
    - =crates/ah-agents/src/session_watchers/claude_code.rs=: Claude JSONL parsing
    - =crates/ah-agents/src/session_watchers/codex.rs=: Codex format with ToolResult handling
    - =crates/ah-agents/src/session_watchers/goose.rs=: Goose format

*** Verification
    - test_name: test_<agent>_parse_assistant_message
      description: Parses assistant message entries correctly
      status: pending
      location: crates/ah-agents/src/session_watchers/<agent>.rs

    - test_name: test_<agent>_parse_tool_use
      description: Parses tool use entries with name, id, args
      status: pending
      location: crates/ah-agents/src/session_watchers/<agent>.rs

    - test_name: test_<agent>_infer_agent_type
      description: infer_agent_type_from_path() recognizes agent's session paths
      status: pending
      location: crates/ah-agents/src/session_watchers/mod.rs

** M9: E2E Tests with Scenario Files
   :PROPERTIES:
   :status: pending
   :prerequisites: M7, M8
   :END:

   Create E2E tests using LLM API Proxy with scenario files.
   Validates that message detection works correctly with real agent execution.

   See [[file:../../tests/e2e-tests/acp-client-runs-scenario/E2E-Test-Design.md][ACP Client Runs Scenario E2E-Test-Design.md]] for testing architecture
   and [[file:Scenario-Format.md][Scenario-Format.md]] for scenario file format.

*** Deliverables
    - [ ] Create scenario files in =tests/e2e-tests/native-tui-mode/scenarios/<agent>/=
    - [ ] Create =<agent>-simple-message.yaml= (single message, single tool)
    - [ ] Create =<agent>-multi-message.yaml= (interleaved messages and tools)
    - [ ] Create E2E tests in =tests/e2e-tests/native-tui-mode/tests/=
    - [ ] Test output matcher message detection against scenario expectations
    - [ ] Test session watcher parsing against scenario expectations

*** Files to Reference
    - =tests/e2e-tests/acp-client-runs-scenario/tests/real_agent_integration.rs=
    - =tests/e2e-tests/native-tui-mode/tests/agent_message_detection.rs=
    - =tests/scenarios/e2e/simple_text.yaml=: Example scenario

*** Verification
    - test_name: test_<agent>_message_detection_via_scenario
      description: E2E test with real agent, message count matches scenario
      status: pending
      location: tests/e2e-tests/native-tui-mode/tests/agent_message_detection.rs

    - test_name: test_<agent>_session_file_parsing_e2e
      description: Session watcher detects same messages as scenario defines
      status: pending
      location: tests/e2e-tests/native-tui-mode/tests/session_file_monitoring.rs

** M10: Documentation and Final Review
   :PROPERTIES:
   :status: pending
   :prerequisites: M9
   :END:

   Complete documentation and final integration review.

*** Deliverables
    - [ ] Update agent spec with all findings from implementation
    - [ ] Add agent to =docs/architecture/agent-integration-architecture.md= tables
    - [ ] Ensure all tests pass (=just test-rust=)
    - [ ] Ensure lints pass (=just lint-rust=)
    - [ ] Run =pre-commit run= with no issues
    - [ ] Code review complete

*** Verification
    - Full test suite passes
    - Documentation complete and accurate
    - Agent appears in all relevant registry functions

* Cross-Spec Dependencies

  - [[file:Credentials-Management.md][Credentials-Management.md]]: Credential storage architecture and CLI commands
  - [[file:../../docs/architecture/agent-integration-architecture.md][Agent Integration Architecture]]: Native TUI mode event capture pipeline (M7-M8)
  - [[file:Scenario-Format.md][Scenario-Format.md]]: YAML scenario format for E2E tests
  - [[file:../../tests/e2e-tests/acp-client-runs-scenario/E2E-Test-Design.md][ACP Client Runs Scenario E2E-Test-Design.md]]: "Mock only the LLM" testing approach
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

1. **Copy the template** to `specs/Public/<Agent-Name>-Integration.status.org`
2. **Update placeholders** (`<Agent-Name>`, URLs, agent-specific env vars)
3. **Begin with research** (M0) using web search and official documentation
4. **Validate through PoC** (M1) by running agent against LLM API Proxy
5. **Mark milestones** as `done`, `in_progress`, or `pending`
6. **Update `:last_updated:` and `:current_milestone:`** as you progress
7. **Add verification results** with test names and completion dates
8. **Adjust milestones** based on agent-specific needs (some agents may not have session files)

### For Improving an Existing Agent

When improving support for an agent that already has partial implementation:

1. **Create status file if none exists** - Copy template to `specs/Public/<Agent-Name>-Integration.status.org`
2. **Audit current state** against the milestones:
   - Check `crates/ah-agents/src/<agent>.rs` - is AgentExecutor implemented? (M5)
   - Check `crates/ah-agents/src/output_matchers/<agent>.rs` - exists? (M7)
   - Check `crates/ah-agents/src/session_watchers/<agent>.rs` - exists? (M8)
   - Check `specs/Public/3rd-Party-Agents/<Agent-Name>.md` - exists and complete? (M0-M4)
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
M6: done (CLI integration complete)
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
