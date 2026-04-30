# Cross-Agent Context Swapping

Status: WIP

## Overview

Cross-agent context swapping lets a user continue work started in one agent, such as Claude Code, in another agent, such as Codex or Cursor. The goal is not to migrate a native session byte-for-byte. The goal is to export the useful state from one session into an agent-neutral handoff bundle that another agent can consume as normal startup context.

This distinction matters because native agent sessions contain provider-specific and client-specific state that is not portable:

- hidden reasoning and summarization state;
- opaque session IDs and resume tokens;
- terminal UI state;
- model-specific tool call formats;
- provider-specific authentication state;
- client-specific local storage, caches, and conversation databases.

Agent Harbor should treat these native details as inputs to summarize, not state to replay into another agent.

## Goals

- Let users move active work between Claude, Codex, Cursor, and future agents.
- Preserve enough task context for the target agent to continue effectively.
- Avoid depending on fragile native transcript or session formats.
- Keep exported context human-readable and editable.
- Support both one-shot handoff files and direct `ah agent start` integration.
- Make the handoff auditable by including sources such as commits, changed files, commands, and test results.

## Non-Goals

- Do not attempt to resume a Claude session ID in Codex, Cursor, or another agent.
- Do not replay native terminal recordings as the primary transfer mechanism.
- Do not depend on hidden chain-of-thought, provider-private summaries, or internal native client databases.
- Do not require every target agent to support the same tools or sandbox model.
- Do not treat ANSI terminal recordings as authoritative task state.

## User Experience

The user-facing workflow should be explicit:

```bash
ah agent export-context \
  --session <session-id-or-recording> \
  --out handoff.md
```

Then the user can start another agent with the exported context:

```bash
ah agent start \
  --agent codex \
  --account my-codex \
  --working-copy in-place \
  --context handoff.md
```

The command should also support direct cross-agent continuation:

```bash
ah agent continue-with \
  --from-session <session-id-or-recording> \
  --agent codex \
  --account my-codex \
  --working-copy in-place
```

This direct form should internally generate the same context bundle that `export-context` would have produced. The generated bundle should be saved or referenced in logs so the user can inspect what was transferred.

## Context Bundle

The core artifact should be an `AgentContextBundle`: an agent-neutral, versioned summary of the current work.

Required fields:

- bundle schema version;
- source agent and source session identifier;
- repository path and branch;
- original user request;
- current goal;
- completed work;
- outstanding work;
- important decisions;
- files changed;
- commits created;
- commands run;
- test and verification results;
- known failures and blockers;
- next recommended action;
- source references used to build the bundle.

Recommended machine-readable shape:

```json
{
  "schema_version": 1,
  "source": {
    "agent": "claude",
    "session_id": "abc123",
    "recording": "/path/to/session.ahr"
  },
  "workspace": {
    "repo": "/Users/example/project",
    "branch": "credential-manager",
    "head": "7f28d21d1"
  },
  "task": {
    "original_request": "Implement native credential failover.",
    "current_goal": "Finish documentation and validation."
  },
  "progress": {
    "completed": [],
    "remaining": [],
    "decisions": [],
    "blockers": []
  },
  "git": {
    "commits": [],
    "dirty_files": []
  },
  "verification": {
    "commands": [],
    "results": []
  },
  "next_action": "Continue from the pending documentation task."
}
```

The Markdown rendering should be the default user-facing format because every target agent can consume it and the user can edit it before continuing.

## Markdown Handoff Format

The default exported file should be concise and structured:

```md
# Session Handoff

## Goal

Implement native credential failover.

## Current Status

Completed:
- Claude rate-limit detection while the native process is running.
- Claude restart failover.
- Codex interactive terminal failover.

Remaining:
- Update customer-facing docs.

## Decisions

- Treat cross-agent transfer as context translation, not session migration.
- Use Markdown as the portable handoff format.

## Changed Files

- crates/ah-cli/src/agent/start.rs
- crates/ah-recorder/src/passthrough_recorder.rs

## Verification

- cargo build -p ah-cli passed.
- Full tests were intentionally skipped at user request.

## Next Action

Update the docs site with credential manager workflow guidance.
```

## Inputs

Context export should combine multiple sources instead of trusting any one source:

- `.ahr` recordings when present;
- native agent transcript files when available;
- AH session metadata;
- AH command logs;
- git commits and diffs;
- working tree status;
- task/status files in the repo;
- test result summaries;
- user-provided notes.

Each source should be optional. A useful bundle should still be possible from only git state plus an explicit user prompt.

## Brittleness Risks

Raw transcript export is brittle because native agents render status updates, terminal control sequences, retries, tool progress, and partial prompts differently. These artifacts can cause the target agent to overfit to noise or misread the state.

Native session files are also brittle. Claude, Codex, Cursor, and other agents can change their on-disk formats without notice. AH may parse these files opportunistically, but the exported bundle must not expose native schemas as a stable public contract.

The stable contract should be AH's normalized bundle schema and Markdown rendering.

## Implementation Plan

### M0. Manual Handoff File

- Document the recommended manual handoff structure.
- Allow users to pass an existing handoff file to `ah agent start`.
- Keep this path independent of native session parsing.

### M1. Context Bundle Data Model

- Add a versioned `AgentContextBundle` type in a library crate.
- Add Markdown and JSON renderers.
- Add redaction helpers for secrets, account identifiers, and auth tokens.
- Add tests for stable rendering and redaction.

### M2. Git and Workspace Collector

- Collect branch, head commit, dirty files, recent commits, and selected diffs.
- Summarize changed files without dumping large generated files.
- Detect whether the working tree is clean, dirty, or conflicted.

### M3. Recording and Transcript Collector

- Read `.ahr` recordings where available.
- Extract user prompts, assistant summaries, command invocations, and terminal output summaries.
- Strip ANSI and terminal control sequences before summarization.
- Treat native transcript parsers as best-effort adapters.

### M4. Export Command

Add:

```bash
ah agent export-context --session <id-or-path> --out handoff.md
```

The command should:

- resolve the source session or recording;
- collect available context sources;
- create a bundle;
- write Markdown by default;
- optionally write JSON with `--format json`;
- report which sources were used and which were unavailable.

### M5. Start Integration

Add:

```bash
ah agent start --context handoff.md
```

The context file should be prepended to or combined with the user prompt in a target-agent-safe way. AH should avoid agent-specific claims in the injected prompt unless the target adapter explicitly needs them.

### M6. Continue-With Command

Add:

```bash
ah agent continue-with --from-session <id-or-path> --agent <agent> --account <account>
```

This should be syntactic sugar over export plus start. It should preserve the generated context bundle for later inspection.

## Security and Privacy

Context bundles must be treated as potentially sensitive. They can contain source code, file paths, commit messages, command output, and user prompts.

Requirements:

- redact credentials and tokens before writing bundles;
- avoid exporting full environment variables by default;
- avoid dumping entire files unless explicitly requested;
- mark bundles with source repository and timestamp;
- support `--redaction strict` for customer-safe sharing;
- support `--include-diff` only as an explicit option.

## Open Questions

- Should exported bundles live under AH's session directory by default, or only where the user asks with `--out`?
- Should `ah agent start --context` accept multiple context files?
- Should AH keep a context-bundle history for each task?
- How much transcript summarization should be local deterministic extraction versus model-generated summarization?
- Should Cursor receive the bundle through a file, clipboard, command-line launch, or editor integration?

## Recommended Direction

Implement context swapping as a normalized handoff bundle with Markdown as the primary surface and JSON as the stable machine contract. Use native recordings and transcript files as optional inputs, but never as the portability boundary.

This gives users the practical outcome they want: continue useful work across agents without depending on native session internals that can change or fail silently.
