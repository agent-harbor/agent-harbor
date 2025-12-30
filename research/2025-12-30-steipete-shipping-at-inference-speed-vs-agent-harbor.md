# Peter Steinberger: “Shipping at Inference-Speed” (Codex workflow update) — Implications for Agent Harbor

<!-- cspell:ignore Steinberger Terragon steipete VibeTunnel vibetunnel Clawdis xhigh ultrathink -->

Sources (fetched 2025-12-30):

- Post: <https://steipete.me/posts/2025/shipping-at-inference-speed>
- Post source (GitHub): <https://github.com/steipete/steipete.me/edit/main/src/content/blog/2025/shipping-at-inference-speed.md>

## Essence

Steinberger claims “vibe coding” has matured enough that “working code out of the box” is now his expectation, and that his personal throughput is primarily limited by **inference time** and the (smaller) subset of problems that require genuine design thinking. He describes a Codex CLI-centric workflow that minimizes ceremony (no “plan mode”), relies on queueing + long-running runs with compaction, and leans on CLI verifiers + on-disk docs as the durable context substrate.

## What the post says (post-first)

### Core claims

- **Models changed the bottleneck**: the limiting factors are now inference time and “hard thinking”; lots of app work is “plumbing” that doesn’t need deep design.
- **Codex vs Opus**: Codex is slower on some tasks but reads more code up front (sometimes 10–15 minutes) and is more reliable on large refactors/features; Opus is faster/eager but more likely to miss context.
- **Less code reading**: he watches tool streams and inspects only key parts; he emphasizes language/ecosystem and dependency choice as the “important decisions”.
- **CLI-first as verification**: start most ideas as a CLI so the agent can run it directly and verify output (“closing the loop”).

### Workflow (as described)

1. Run multiple projects in parallel (3–8), using Codex CLI as the daily driver.
2. Use **Codex queueing** heavily; as new ideas appear, enqueue follow-ups.
3. Replace “plan mode” with a conversation: discuss → explore → co-create a plan → then “build”.
4. Use images frequently when iterating on UI, and keep prompts short.
5. Keep project docs in `docs/`; use a script/instructions to force the model to read relevant docs.
6. Prefer linear iteration: rarely revert/checkpoint; often commits directly to `main` (solo workflow).

## Orchestration primitives (explicit)

- **Queueing / follow-up pipeline**: primary concurrency primitive is “I’m the bottleneck → queue work”, not a manager-agent or automatic task router.
- **Long-running single task runs**: multi-hour refactors and conversions that span multiple compactions.
- **Cross-project retrieval**: asks Codex to inspect sibling repos (`../project-folder`) to transfer patterns.
- **Multi-machine execution**: runs tasks across two Macs (local + remote desktop) so agents keep running when he travels.
- **Skills as automation glue**: relies on skills for infra tasks (domains/DNS, remote machine access) rather than slash commands.

## Reliability primitives (explicit)

- **Compaction as a first-class mechanism**: relies on “native compaction” to keep multi-hour runs alive; notes it slows down runs but often acts like a review pass.
- **Tool-output budgeting**: increases `tool_output_token_limit` to avoid silent truncation and leaves headroom for compaction near the context window limit.
- **Unified command execution**: `unified_exec = true` as a replacement for tmux/runner scripts for long-lived command management.
- **Trust + safety knobs**: per-project `trust_level = "trusted"` plus explicit feature toggles (skills, web search request, shell snapshotting).
- **Fast-feedback languages**: finds Go’s simpler type system + fast linting/test feedback particularly agent-friendly.
- **Human-in-the-loop dependency/system design**: frames dependency selection and system decomposition as still “hard”, requiring real thinking and research.

## Concrete evidence / examples cited

- A “two sentence prompt” conversion of VibeTunnel’s forwarding subsystem to Zig took ~5 hours across multiple compactions and produced a working result (links to a GitHub compare in the post).
- “Oracle” CLI: a sidecar tool to run GPT-5 Pro for deep research and store/retrieve session answers; used frequently when agents were stuck (now less needed with GPT-5.2).
- Shares a concrete Codex CLI config snippet, including:
  - `model_reasoning_effort = "high"`
  - `tool_output_token_limit = 25000`
  - `model_auto_compact_token_limit = 233000`
  - feature flags like `unified_exec`, `apply_patch_freeform`, `web_search_request`, `skills`, `shell_snapshot`

## Failure modes / assumptions

- **Solo workflow bias**: “commit to main” and “rarely revert” may not translate to teams, shared codebases, or high-risk domains.
- **Missing file-change events**: he notes Codex lacks Claude Code-style system events for “this file changed”, which increases multi-session coordination hazards.
- **Reliance on strong models + compaction quality**: this workflow assumes compaction preserves the right invariants and the model can recover across compactions without drifting.
- **Hard problems remain hard**: dependency selection, system design boundaries, and complex coordination still require explicit human thinking.

## Mapping to Agent Harbor

### Strong alignment

- **Artifacts-first context**: “docs in `docs/` + force-read scripts” aligns with AH’s “durable workflow memory on disk” thesis (status files, checklists, ledgers).
- **Follow-up queues**: his heavy use of queueing matches the “follow-up message queue” primitive seen in Terragon, and complements AH’s long-horizon orchestration goals.
- **Long-run survivability via compaction**: reinforces that compaction is not just a summary step; it’s a reliability mechanism that should be surfaced/controlled in the product.

### Gaps / opportunities for AH

1. **Make queueing a first-class operator surface**
   - Expose a durable follow-up queue with visibility into “why this is queued” + budget/cost controls.
2. **Treat tool-output budgets as policy**
   - Provide explicit limits, truncation policies, and “tool output overflow” recovery that writes raw outputs to files and links them in the artifact index.
3. **Promote “CLI-first verifiers” as the default**
   - Encourage users/agents to scaffold a CLI harness early, then expand to UI after verification loops exist.
4. **Cross-workspace/cross-repo retrieval with safe boundaries**
   - Provide an ergonomic way to reference sibling repos/workspaces while maintaining isolation and audit trails.

### Competitive read

- Not a competitor; this is a power-user workflow report and a snapshot of how frontier users are configuring Codex CLI.
- Classification: `workflow/harness patterns`.

## Actionable takeaway

“Shipping at inference speed” is a product target: reduce human overhead (ceremony, babysitting, manual context packaging) and make long runs safe/recoverable via queueing, durable on-disk docs, explicit output/context budgets, and verifier-driven loops.
