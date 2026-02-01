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
  - Add to `CliAgentType`
  - Add to `From<CliAgentType> for AgentType`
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

    fn is_tool_start(&self, line: &str) -> bool {
        // Return true if this line indicates tool execution start
    }

    fn is_tool_end(&self, line: &str) -> bool {
        // Return true if this line indicates tool execution end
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

If the agent writes session files (JSONL conversation logs), implement a session file watcher. This provides structured message data that complements PTY parsing.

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
    parser: IncrementalJsonlParser,
    agent_type: AgentType,
}

impl SessionFileWatcher for YourAgentSessionWatcher {
    fn agent_type(&self) -> AgentType {
        self.agent_type.clone()
    }

    async fn start_watching(&mut self, session_file_path: &Path) -> SessionWatcherResult<()> {
        self.parser.open(session_file_path)?;
        Ok(())
    }

    async fn next_event(&mut self) -> Option<SessionFileEvent> {
        // Read new entries from parser, convert to SessionFileEvent
    }

    fn parse_entry(&self, json: &str, offset: u64) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        // Parse agent-specific JSONL entry
        // Return Vec<SessionFileEvent> (some entries may produce multiple events)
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
        let watcher = YourAgentSessionWatcher::new();
        let json = r#"{"type": "assistant", "content": "Hello"}"#;
        let events = watcher.parse_entry(json, 0).unwrap();

        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0].entry_type,
            SessionEntryType::AgentMessage { content, .. } if content == "Hello"
        ));
    }

    #[tokio::test]
    async fn test_incremental_parsing() {
        // Test that watcher correctly handles file appends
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

Use this template as a starting point:

```org
#+TITLE: <Agent-Name> Integration Status

* Document
  :PROPERTIES:
  :next_steps: Research agent capabilities and document spec
  :last_updated: YYYY-MM-DD
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Integrate <Agent-Name> into Agent Harbor with full Native TUI mode support
  :related_specs: [[file:3rd-Party-Agents/<Agent-Name>.md][Agent Spec]], [[file:E2E-Infrastructure-Unification.status.org][E2E Infrastructure]]
  :END:

  This initiative tracks the integration of <Agent-Name> into Agent Harbor.

** Agent Overview

   - Website: <URL>
   - Documentation: <URL>
   - Version: <version>
   - License: <license>

* Milestones

** M0: Research and Specification
   :PROPERTIES:
   :status: pending
   :prerequisites: none
   :END:

   Create comprehensive agent specification document.

*** Deliverables
    - [ ] Create `specs/Public/3rd-Party-Agents/<Agent-Name>.md`
    - [ ] Document CLI invocation patterns
    - [ ] Document session file location and format
    - [ ] Document credential storage paths
    - [ ] Document how to skip onboarding screens
    - [ ] Document output format patterns (for message detection)

*** Verification
    - Agent spec document reviewed and complete
    - Can run agent manually with custom API endpoint

** M1: Skip Onboarding and First Launch Setup
   :PROPERTIES:
   :status: pending
   :prerequisites: M0
   :END:

   Configure agent to bypass initial setup screens for automated testing.

*** Deliverables
    - [ ] Identify required config files/env vars to skip onboarding
    - [ ] Document minimal config for clean launch
    - [ ] Test automated launch without human intervention

*** Verification
    - Agent starts without interactive prompts
    - API calls route to custom endpoint

** M2: Credential Management
   :PROPERTIES:
   :status: pending
   :prerequisites: M1
   :END:

   Implement credential handling for synthetic HOME environments.

*** Deliverables
    - [ ] Identify credential file paths
    - [ ] Implement `credential_paths()` method
    - [ ] Implement `get_user_api_key()` method
    - [ ] Test credential copying to synthetic HOME

*** Verification
    - Credentials resolve correctly in isolated environment
    - No credential leakage between sessions

** M3: Core AgentExecutor Implementation
   :PROPERTIES:
   :status: pending
   :prerequisites: M2
   :END:

   Implement the AgentExecutor trait for launching the agent.

*** Deliverables
    - [ ] Create `crates/ah-agents/src/<agent>.rs`
    - [ ] Implement `name()`, `detect_version()`, `config_dir()`
    - [ ] Implement `prepare_launch()` with env vars, flags
    - [ ] Implement `export_session()`, `import_session()`
    - [ ] Add feature flag to Cargo.toml
    - [ ] Wire into agent registry

*** Verification
    - `cargo run --bin ah agent start --agent <agent> --prompt "hello"` works
    - Agent appears in `--help` output

** M4: CLI Integration
   :PROPERTIES:
   :status: pending
   :prerequisites: M3
   :END:

   Complete CLI integration with model selection and output options.

*** Deliverables
    - [ ] Add to CliAgentType enum
    - [ ] Add model selection flag
    - [ ] Add output format mapping
    - [ ] Add to build_home_dir()

*** Verification
    - All output format options work
    - Model selection works

** M5: Session File Discovery and Format Documentation
   :PROPERTIES:
   :status: pending
   :prerequisites: M1
   :END:

   Document and test session file handling.

*** Deliverables
    - [ ] Identify session file path pattern
    - [ ] Document JSONL/JSON schema
    - [ ] Provide example session entries
    - [ ] Document message vs tool entry formats

*** Verification
    - Session file location correctly identified
    - Can parse session entries manually

** M6: Output Matcher Implementation
   :PROPERTIES:
   :status: pending
   :prerequisites: M0, M3
   :END:

   Implement AgentOutputMatcher for detecting messages from PTY output.

*** Deliverables
    - [ ] Create `crates/ah-agents/src/output_matchers/<agent>.rs`
    - [ ] Implement `is_agent_message()` - detect message lines
    - [ ] Implement `extract_message_content()` - extract clean text
    - [ ] Implement `is_tool_output()` - distinguish tool output
    - [ ] Handle ANSI escape codes
    - [ ] Handle multi-line messages
    - [ ] Add unit tests

*** Verification
    - Unit tests pass for message detection patterns
    - Messages correctly distinguished from tool output

** M7: Session File Watcher Implementation
   :PROPERTIES:
   :status: pending
   :prerequisites: M5
   :END:

   Implement SessionFileWatcher for parsing agent session files.

*** Deliverables
    - [ ] Create `crates/ah-agents/src/session_watchers/<agent>.rs`
    - [ ] Implement `parse_entry()` for agent's JSONL format
    - [ ] Handle AgentMessage, ToolUse, ToolResult entry types
    - [ ] Update `infer_agent_type_from_path()`
    - [ ] Add unit tests

*** Verification
    - Unit tests pass for JSONL parsing
    - All entry types correctly parsed

** M8: E2E Tests with Scenario Files
   :PROPERTIES:
   :status: pending
   :prerequisites: M6, M7
   :END:

   Create E2E tests using LLM API Proxy with scenario files.

*** Deliverables
    - [ ] Create scenario files for agent
    - [ ] Create E2E test for message detection via scenario
    - [ ] Verify detected messages match scenario expectations
    - [ ] Test message vs tool output classification

*** Verification
    - E2E tests pass against LLM API Proxy
    - Message count and content match scenarios

** M9: Documentation and Final Review
   :PROPERTIES:
   :status: pending
   :prerequisites: M8
   :END:

   Complete documentation and final integration review.

*** Deliverables
    - [ ] Update agent spec with any new findings
    - [ ] Ensure all tests pass (`just test-rust`)
    - [ ] No clippy warnings
    - [ ] Code review complete

*** Verification
    - Full test suite passes
    - Documentation complete and accurate

* References

  - [[file:../../../docs/architecture/agent-integration-architecture.md][Agent Integration Architecture]]
  - [[file:../../../docs/contributors/how-to-add-support-for-new-agents.md][How to Add Support for New Agents]]
  - [[file:E2E-Infrastructure-Unification.status.org][E2E Infrastructure Unification]] - Reference for testing approach
```

## Using the Template

1. **Copy the template** to create a new status file for your agent
2. **Update placeholders** (`<Agent-Name>`, URLs, etc.)
3. **Mark milestones** as `done`, `in_progress`, or `pending`
4. **Update `:last_updated:` and `:current_milestone:`** as you progress
5. **Add verification results** with test names and completion dates
6. **Adjust milestones** based on agent-specific needs (some agents may not have session files, etc.)

## Status Values

- `pending` - Not yet started
- `in_progress` - Currently being worked on
- `done` - Completed (add `:completed: YYYY-MM-DD` property)
- `blocked` - Waiting on external dependency

## Tips

- Keep the status file updated as you work
- Use sub-agents to implement milestones systematically
- Verify each milestone with automated tests before marking complete
- Reference existing implementations (Claude Code, Codex, Goose) for patterns
