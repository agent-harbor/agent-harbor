# Frontier Feature Inspirations (Agent Harbor)

<!-- cspell:ignore BMAD TermStation termstation PTY PTYs WebSocket WebSockets RBAC bmad steipete -->

This file is a scratchpad of feature primitives observed in research/competitor notes that seem worth prototyping.

## 2025-12-30 — TermStation

Source: `competitors/termstation.md`

- Idle-triggered stop prompts (“stop_inputs”): inject prompts when a session becomes inactive, with a grace window and rearm counter.
- Deferred stdin injection: queue injected input while output is active (`activity_policy: "defer"`), then deliver when the session becomes inactive (with dedupe + inspection APIs).
- Interactive notifications as approvals: notifications with actions + required inputs (including secret fields) and a callback URL.
- Reverse-tunnel service proxy: expose services running in a container at stable UI URLs/tabs (useful for “preview” and verifier surfaces).
- Template-only command execution: constrain execution via templates/command-tabs (no arbitrary client-supplied commands), with child sessions as an execution unit.

## 2025-12-30 — BMad Method / BMad Core (BMAD-METHOD)

Source: `competitors/bmad-method.md`

- Workflow “OS” as an explicit interpreter: a canonical workflow runner enforces step order, mandatory checkpoints (`template-output`), and interactive gating (with a scoped YOLO escape hatch).
- Step-file architecture: load only the current step micro-file; forbid looking ahead; persist `stepsCompleted` in output frontmatter for resumption.
- Status-file router: create a durable “what next?” status file (`workflow-init` → `workflow-status`) to route users across phases/tracks.
- Document sharding + discovery protocol: shard large docs into folders + `index.md`, then use index-guided selective loading strategies.
- Checklist validators + cold-start adversarial reviewers: generate validation reports from checklists and run skeptical review as a separate no-context pass.

## 2025-12-30 — Codex CLI power-user workflow (steipete)

Source: `research/2025-12-30-steipete-shipping-at-inference-speed-vs-agent-harbor.md`

- “Oracle” sidecar for deep research when stuck: a separate high-reasoning agent/tool (often a stronger model) specialized for research + design answers, with stored/retrievable results to unblock the main run.
- Artifact-backed compaction/recovery: treat compaction as “state checkpointing” by persisting an artifact index (files changed, commands run, outcomes) plus pointers to raw tool output; resumption loads artifacts first, not chat history.
- Multi-machine runs: detach/attach long-running work across machines (e.g., travel setup) so tasks keep progressing; requires robust session persistence + remote control plane UX.

## 2025-12-30 — Factory Droid (Terminal-Bench top performer)

Source: `competitors/droid.md`

- System-notification injection: a harness tier for re-injecting low-level guidance at the right moments (recency-bias countermeasure).
- Stop/idle hooks as anti-halting: idle-triggered notifications and stop hooks that can block termination and force continuation with a reason.
- Model-specific tool scaffolding: per-model adaptations for edit formats and path handling rather than one-size-fits-all tools.
- System-notification triggers (doc-backed): custom slash commands render into system notifications; hooks can inject context at `SessionStart` (`source`: startup/resume/clear/compact) and `UserPromptSubmit`.
- Resume primitives (doc-backed): `session_id` continuation + JSONL `tool_call`/`tool_result` streams + `/rewind`/fork points + persistent background process state tracking.

## 2025-08-01 — Claude Code “subagent workflows” (AI LABS)

Source: `research/2025-08-01-ai-labs-claude-code-workflow-vs-agent-harbor.md`

- Subagents as a workflow graph: chain specialized agents and (claimed) run them in parallel, with each agent maintaining its own large context window.
- Doc-first context passing: avoid “context too large to pass” by writing intermediate outputs to Markdown artifacts and having later agents consume files.
- Checkpointing/time-travel UX: “escape twice” menu to jump between prompt checkpoints represented as “branches”.
- “Verifier agents” as workflow stages: dedicated test runner + performance benchmarking steps after implementation.
