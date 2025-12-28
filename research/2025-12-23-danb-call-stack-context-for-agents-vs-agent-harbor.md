# danB: “Agents need a call-stack (flame graph) context, not a linear chat log” — Implications for Agent Harbor

Sources:
- https://x.com/irl_danB/status/2003223600195625356
- https://x.com/irl_danB/status/2003231243635421285

This note summarizes the tweets *on their own terms* (post-first), then maps them to Agent Harbor (AH): long-horizon autonomy, time-travel, and durable memory artifacts.

## Post-first: what the tweets are trying to convey

### Core claim

“Context window/compaction” is often framed as a model limitation problem, but danB argues much of the pain is **an agent harness architecture problem**: most coding agents treat work as a **single linear chat history**, while real engineering work is naturally hierarchical (you “push” subtasks and “pop” them when done). If the harness represented context as a **call stack / flame graph**, compaction would be needed less often, and would be less lossy when it is needed.

### Key points (tweet 1)

- Attention being quadratic implies context windows won’t be “solved” purely by scaling context.
- Compaction failures in long-running agents (e.g., Claude Code) are downstream of a deeper issue:
  - the harness uses a linear “chat-like” history,
  - but engineering progress resembles a call stack: nested subtasks, returns, and “active frame” locality.
- A call-stack/flame-graph organization would:
  - keep the active subtask’s context “hot”,
  - allow completed frames to be compacted/archived as summaries (“return values”),
  - reduce global compaction events and their collateral memory loss.

The tweet’s attached image uses a **flame graph** as the metaphor for the “shape” of progress.

### Key point (tweet 2): you need a meta-agent

danB adds that you can’t get a dynamic task call stack via static if/else logic; you need an **intelligent meta-agent** that orchestrates subagents and manages the evolving task stack.

## Mapping to Agent Harbor: alignment and opportunities

### 1) This maps directly to AH’s “time-travel + artifacts” worldview

Agent Harbor already treats agent work as:

- a sequence of tool boundaries (commands, edits, tests),
- plus durable artifacts (diffs, logs, traces),
- plus recoverability (seek → inspect → branch → continue).

The call-stack idea adds a missing “middle layer” between raw events and long-form memory:

- a structured task model that explains *why* a sequence of actions happened,
- and *which subproblem* each action belonged to.

### 2) “Compaction” becomes “frame management”

Instead of “summarize the whole chat”, the call-stack approach suggests:

- keep **only the active frame** in full detail (goal, constraints, working set),
- keep parent frames as higher-level summaries,
- archive completed frames as concise “return values” (what changed + why + verification outcome),
- reopen frames when needed (load the archived summary + key artifacts).

This is naturally compatible with AH’s snapshot/time-travel semantics:

- each snapshot can record the active frame id,
- branching from a snapshot can fork the task stack state as well.

### 3) Multi-agent orchestration becomes “structured parallel call stacks”

AH already positions “spawn dozens of agents in parallel”. A task-stack model gives each agent run a clearer contract:

- per-agent task stack (or per-branch),
- per-frame ownership (which agent is responsible),
- and deterministic handoffs (“return values” to the supervisor).

This reduces “multi-agent chaos” by making partial results composable.

### 4) The “meta-agent” concept matches AH’s supervisor agent direction

AH already anticipates a supervisor agent that:

- demands quality,
- pushes targeted research,
- and keeps long-horizon tasks moving.

The danB tweets sharpen the design: the supervisor should also be the **task-stack manager**:

- decide when to spawn a subagent (push a frame),
- decide when a frame is complete (pop + summarize),
- decide what to keep “hot” vs archived to reduce context pressure.

### 5) UI opportunity: show agent work as a flame graph, not a transcript

AH’s timeline playback is excellent for “what happened”. The call-stack view would add:

- “what were we doing?” at each moment,
- a flame-graph-like visualization of nested subtasks over time,
- the ability to seek not only by time but by “frame” (task).

This can also improve intervention: “rewind to the start of subtask X” becomes a first-class operation.

## Risks / open questions (what danB’s framing doesn’t fully solve)

- **Work isn’t always LIFO**: real engineering often has DAG dependencies and concurrent open loops; we likely need a “task graph” with an “active stack” view.
- **Frame boundaries must be grounded**: the meta-agent can hallucinate task structure; we need verifiers, artifacts, and human overrides.
- **Security and prompt-injection**: stack-based retrieval increases the surface area for “which context do we load”; AH should continue treating retrieved text as untrusted input.

## Practical takeaways for Agent Harbor

- Treat “agent memory” as a **structured task stack / graph**, not a linear chat transcript.
- Make “compaction” an incremental operation: summarize and archive completed frames; keep the active frame high-fidelity.
- Couple every frame to objective artifacts: files changed, tests run, outcomes; use those as the durable “return values”.
- Let the supervisor/meta-agent manage frames and subagents dynamically, but gate with verifiers and time-travel.

