# AI LABS: “How I ACTUALLY Use Claude Code… My Complete Workflow” — Implications for Agent Harbor

<!-- cspell:ignore AILABS Nex gitingest youtube -->

Sources (fetched 2025-12-30):

- YouTube video (AI LABS, uploaded 2025-08-01): <https://www.youtube.com/watch?v=7Sx0o-41r2k>
- Agent definitions repo referenced in the video description:
  - <https://github.com/contains-studio/agents> (shallow cloned to `/tmp/contains_studio_agents_repo` @ `a5a480c324cac64b9c569bca0b2f297d517240cb`)
- “Git ingest” tooling referenced in the video: <https://gitingest.com/>
- Transcript: derived from YouTube auto-captions via `yt-dlp` (English original).

## Essence

This is a Claude Code “power user” workflow tutorial framed around **subagents** as the core primitive. The presenter’s thesis is:

- **Subagents > slash-command frameworks** because subagents can be chained and parallelized, and because each subagent gets its own large context window.
- High-quality outcomes come from a **documentation-first, staged workflow** where each stage writes durable markdown artifacts that the next stage consumes.
- “Time travel” (checkpointing) is a key UX primitive for recovery when a workflow goes off the rails.

The video is not about Terminal-Bench directly, but it’s a high-signal “what workflows people actually use” reference for Agent Harbor’s orchestration/reliability design.

## Orchestration primitives (what’s claimed/shown)

### 1) Subagents as a composable workflow graph

- The presenter frames subagents as “personalized agents with specific commands” that enable:
  - **Chaining** (agent A produces output, agent B consumes it next).
  - **Parallel execution** (multiple subagents run simultaneously) to explore multiple options (e.g., multiple UI design alternatives).
- “Controller session” model:
  - The main session delegates work to subagents.
  - Each subagent returns only essential information to the main session.

Video claim: each subagent gets its own “200k token window” so “deep context + specialization” is preserved per role.

### 2) Prompt chaining triggers multiple subagents sequentially

The video describes a workflow where a single prompt triggers:

- UX research → sprint prioritization → UI design → “whimsy injection” → rapid prototyping → implementation → testing → performance benchmarking.

This is a practical example of “one message triggers a multi-step internal workflow”.

### 3) A staged “doc-first” pipeline (four phases)

The presenter says they converged on a structure like:

1. UX + planning
2. UI design
3. Frontend + backend development
4. Testing/benchmarking (selectively; they explicitly chose not to include many suggested testing/marketing agents for a simple app)

They emphasize that intermediate outputs should remain in documentation so implementation is straightforward.

### 4) Repository ingestion as onboarding to a workflow

They suggest using `gitingest.com` to turn a repo into LLM-readable text, then asking Claude Code to:

- generate a workflow “with connections between agents”
- produce a project file structure for durable context artifacts

They note a key failure mode: “context each agent generates is too large and cannot be passed on”, so outputs must be recorded in files (ideally Markdown) rather than forwarded through chat alone.

## Reliability primitives (what’s claimed/shown)

### 1) Planning + review as the root-cause fix for “bad prototypes”

The presenter shows a failure mode where early runs produced “cluttered” UIs and attributes it to insufficient planning/review within the agent workflow.

Their fix pattern:

- use a stronger “planning pass” outside the workflow (they mention using Claude Desktop to break down what needs building)
- constrain the UX researcher to define UX flows within scope (not decide features)
- produce refined prompts after review

This resembles an “oracle/planner sidecar” that improves downstream execution reliability.

### 2) Checkpointing / time-travel UX

They claim Claude Code has a checkpointing system similar to Cursor:

- “Press escape twice” to open a menu
- switch to prior “branches” representing prompt checkpoints
- checkpoints are created automatically

This is a concrete “resume/recovery” primitive at the UX layer: you can jump back to earlier states without reconstructing context.

### 3) Verification steps as first-class agents

The workflow includes dedicated roles for:

- test running / fixing
- performance benchmarking

Even though this is not Terminal-Bench, it’s the same meta-loop: “write code → run verifiers → iterate”.

## What this means for Agent Harbor (esp. Terminal-Bench strategy)

### Useful ideas to borrow (in a TB-friendly form)

- **Orchestrator + subagents**: keep the main agent as a controller, but ensure subagent calls are cheap and purposeful under TB timeouts.
- **Artifact-first context**: enforce “write outputs to files” so later steps don’t depend on huge chat context transfers.
- **Verifier-first loops**: dedicate an internal “test runner / debugger” mode that aggressively runs the task’s tests early and often (Terminal-Bench rewards this).
- **Checkpointing semantics**: adopt deterministic “rewind/fork” primitives for recovery from wrong turns, but ensure they map to TB’s single-task container lifecycle (in TB, “checkpointing” may need to be internal/stateful within the run).

### Fairness considerations

This workflow relies on many heavy subagent calls (minutes and tens of thousands of tokens). Terminal-Bench tasks typically have aggressive timeouts, so a TB-competitive variant likely needs:

- fewer agents (or smaller, faster ones)
- parallelization where it reduces wall-clock time (not just token count)
- strict budget enforcement and fail-fast behavior

## Open questions / follow-ups

- How exactly is Claude Code “checkpointing” implemented (git branches, internal snapshots, or session forks), and can it be used non-interactively?
- What is the actual execution model for “parallel subagents” (true concurrency vs interleaved single-threaded tool calls)?
- Can we replicate the “doc-first workflow” reliably with far tighter timeouts (Terminal-Bench constraints), and which stages are the highest ROI?
