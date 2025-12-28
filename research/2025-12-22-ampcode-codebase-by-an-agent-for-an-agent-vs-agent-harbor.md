# Amp “A Codebase by an Agent for an Agent” — Implications for Agent Harbor

Source: https://ampcode.com/by-an-agent-for-an-agent (Tim Culverhouse, Dec 18, 2025)

This note summarizes Amp’s argument that letting an agent choose naming/structure can make a codebase much easier for that agent to evolve, then maps it to Agent Harbor’s harness + memory + safe autonomy direction.

## Agent Harbor context (relevant anchors)

- **Harness-first reliability**: tests/linters/benchmarks as verifiers; iterate quickly and safely.
- **Long-horizon autonomy**: agents run for hours; continuity failures (drift, thrash) dominate cost.
- **Artifacts for continuity**: progress files + “working set” indices prevent repeated re-discovery.
- **Time-travel**: rollback/fork when long runs go wrong; audit “what changed” over time.

## What the post claims (post-first summary)

### Problem framing: humans pay “cognitive overhead” for codebase decisions

The author points out that programming involves many “navigation decisions” (naming, file placement, directory layout). Humans must both:

- make these choices, and
- remember them later (“what would past-me have called/put this?”).

He argues agents can offload most of this overhead.

### The concrete case: Amp wrote a large chunk of Amp’s TUI framework

He describes building the TUI framework behind the Amp CLI as a port of his Zig TUI library to TypeScript, ~90% written by Amp. The team observed Amp is unusually effective at working in this part of the CLI, leading to the question: “why is Amp so good at working on our CLI?”

His answer: because he eventually **stopped overriding the agent’s naming/structure decisions**, letting the agent build a codebase aligned with its own priors.

### Key failure mode: human “taste” breaks the agent’s navigation priors → thrash

Early on, he frequently intervened to rename functions or move types/files to match his preferences.

Example:

- The framework uses a double-buffered screen update with a function the agent named `present()`.
- He renamed it to `swapScreens()` because it “felt” clearer.
- Later, Amp repeatedly searched for `present()`, failed, tried alternatives, and only eventually found the renamed function.

His interpretation: the agent’s reach for `present()` was guided by training data and the local context; the rename pushed the codebase away from “statistically likely” conventions, forcing the agent to emulate **his** idiosyncratic choices rather than rely on its own learned patterns.

### The reversal: give the agent full control over naming/structure

He changed approach: stop telling the agent how to name things or where to put them; “the agent gets to decide.”

The resulting codebase looked odd relative to the rest of the repo (more OOP/classes, unusual generics/TypeScript primitives), but the outcome was clear: “it rips.” The agent could:

- add UI features quickly (e.g., scrollbars, modals),
- reason about internal subsystems (animations, shortcuts, event handlers),
- and even fill missing framework behavior by extending the framework.

He notes the framework is not documented and doesn’t fit into one context window, yet the agent is still highly effective at modifying it.

### Hypothesis: recognizable patterns + conventional choices create “agent equilibrium”

He suspects the agent recognizes a Flutter-like architecture (widgets/stateful widgets/intents/bindings). By letting the agent choose the most probable names and layout, the framework becomes:

- aligned with patterns the model already has “in its weights,” and
- easy for the model to re-locate concepts across edits.

He calls this outcome “a codebase by an agent for an agent”: a structure in equilibrium between the conceptual design and the agent’s learned expectations.

## Why this works (mechanism)

- **Agents navigate by priors**: when names and layouts match common conventions, the agent can “guess where things are” and be right often.
- **Idiosyncratic drift increases search**: human taste interventions create local conventions the agent can’t easily predict, increasing tool calls and loops (“tokens per task” rises).
- **Consistency beats perfection**: the agent doesn’t need the “best” names; it needs stable, predictable naming/placement across time.
- **Pattern recognition transfers across languages**: recognizable architectures (e.g., Flutter-like patterns) can anchor the agent’s mental map even when implementation language differs.

## Mapping to Agent Harbor: alignment, gaps, and opportunities

### 1) “Don’t fight the agent” is a continuity tactic

This post complements the continuity-ledger / durable-artifacts story:

- A large source of long-horizon failure is not just forgetting “the plan,” but forgetting “where things live” after churny renames/restructures.
- If humans continually reshape code to their personal preferences during agent work, the agent’s internal map becomes unreliable and it thrashes.

**AH opportunity:** encode a guideline for agent-driven work: minimize unforced renames and preference-driven restructuring; prioritize predictability.

### 2) Agent Harbor can make “agent-friendly conventions” auditable and safe

Even if we accept “agent-native” naming/layout, we still want:

- verification gates (tests/linters/benchmarks),
- review loops (agentic review or human review),
- and rollback/forking when experiments go sideways.

AH’s substrate primitives (isolation + time-travel + audit trails) reduce the risk of letting agents take stronger ownership within a branch/module.

### 3) Product idea: “agent-owned module” boundaries

A practical hybrid for teams:

- Allow agent autonomy inside specific modules (or a generated subsystem) where agent-friendly conventions can dominate,
- Keep stable boundaries at integration points (APIs/tests), and
- Use review/verifiers to ensure maintainability.

This aligns with SDD: correctness remains test-defined; style/structure can be optimized for iteration speed when it’s locally contained.

### 4) Tooling idea: preserve naming/structure continuity explicitly

If renames/restructures are necessary, Agent Harbor can reduce thrash by persisting an “artifact map”:

- track renames and moved files as first-class events,
- keep an explicit “working set” index (files/ids/symbols),
- and surface rename maps in time-travel playback.

This makes inevitable drift legible and recoverable.

## Competitive read

This is an “app-layer” insight from a coding-agent product (Amp), but it is not a competing infrastructure direction for Agent Harbor. It’s a strong signal about a real bottleneck:

- after correctness, the next limiter is **navigation efficiency** across long sessions and big diffs.

Agent Harbor can incorporate this as guidance and as product artifacts (diff/rename tracking, module boundaries, review loops).

## Practical takeaways to test in Agent Harbor

- When optimizing for agent throughput, prefer conventional, statistically common naming/layout; avoid bespoke “taste” changes that create agent thrash.
- Treat “minimize unforced renames/moves” as a reliability heuristic; when you must rename/move, record it explicitly (ledger + artifact map).
- Consider “agent-owned subsystems”: let agents control internal structure while enforcing verifiable contracts at the boundaries.
- Pair increased autonomy with verifiers + review + time-travel so the system stays safe and maintainable.

