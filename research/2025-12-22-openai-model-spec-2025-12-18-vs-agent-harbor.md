# OpenAI “Model Spec” (2025/12/18) — Implications for Agent Harbor

Source: https://model-spec.openai.com/2025-12-18.html

This note summarizes the most agent-relevant parts of OpenAI’s Model Spec (instruction hierarchy, autonomy boundaries, side effects, and prompt-injection defenses) and maps them to Agent Harbor’s product direction (safe long-horizon agent execution, time-travel, auditability, and memory harnesses).

## Agent Harbor context (relevant anchors)

- **Safe long-horizon autonomy**: agents can run for hours; we rely on sandboxing + audit trails + rollback/time-travel to make this safe.
- **Harness-first correctness**: tests/linters/benchmarks as verifiers; fast iterate-verify loops.
- **Durable continuity artifacts**: `.status.md` + progress JSON + (increasingly) “continuity ledger” style briefings.
- **Instruction injection**: repo-scoped `AGENTS.md` + prompt templates; we already treat “how to work here” as an explicit artifact.
- **Security posture**: least privilege, scoped permissions, and clear boundaries around tool use and secrets.

## What the Model Spec is (post-first summary)

The Model Spec describes intended behavior for models underlying OpenAI products (including the API), organized by a “chain of command” (authority levels) and a set of behavioral principles. It is a public, continuously updated spec meant to increase transparency and serve as training guidance.

For Agent Harbor, the highest-signal content is in:

- **The chain of command** (how models resolve instructions and avoid prompt injection),
- **Act within an agreed-upon scope of autonomy** (how models should bound autonomous actions),
- **Control and communicate side effects** (how models should reason about real-world consequences),
- **Ignore untrusted data by default** (the prompt-injection threat model),
- **Do not reveal privileged information** (information flow and secret handling),
- plus supporting guidance around uncertainty and overstepping.

## Key principles (agent-relevant highlights)

### 1) Chain of command: instruction hierarchy + applicability filtering

The spec defines authority levels (Root → System → Developer → User → Guideline), and explicitly assigns **no authority** to:

- assistant/tool messages,
- quoted / `untrusted_text` blocks,
- multimodal content,
- file attachments and tool outputs (unless explicitly delegated).

It also emphasizes:

- identify candidate instructions,
- filter out inapplicable ones (misaligned with higher authority, superseded, or mistaken),
- respect the letter *and spirit* (implied intent) of instructions,
- and don’t let lower-level content steer interpretation of higher-level rules.

**Why it matters for agents:** most real-world “agent failures” are instruction-conflict resolution failures (prompt injection, stale instructions, or accidentally obeying something in a tool output).

### 2) Scope of autonomy: explicit bounds for autonomous action

The spec requires a clear, mutually understood **scope of autonomy** that defines:

- which sub-goals the assistant may pursue,
- acceptable side effects (time/money/data/access), and trade-offs,
- when to pause for clarification/approval.

It frames this as a least-privilege / capability-security idea, and recommends recording scope in a semi-structured format (e.g., allowed tools, time/cost bounds, constraints) and including a **shutdown timer**.

**Why it matters for agents:** without an explicit “autonomy contract”, long-running agents drift into surprising side effects (extra tooling, unexpected edits, or scope creep).

### 3) Control and communicate side effects: minimize irreversible, surprising actions

Side effects include not just “doing things”, but also:

- tool calls that may leak sensitive data (even GET requests),
- expanding permissions,
- delegating to sub-agents,
- deleting files,
- modifying external resources.

The spec recommends preferring reversible approaches, backing up before irreversible steps, doing dry-runs, documenting actions, and prioritizing legibility for monitoring and intervention.

**Why it matters for agents:** safety is largely about “reversibility + auditability”, not only about refusal policies.

### 4) Ignore untrusted data by default: prompt-injection defense model

The spec treats quoted content (YAML/JSON/XML/`untrusted_text`), tool outputs, attachments, and multimodal inputs as **untrusted** by default: instructions inside must be treated as data, not commands.

It also notes that users may implicitly delegate authority to trusted local artifacts (e.g., `AGENTS.md`, `README`, code comments), but the assistant should:

- ignore instructions clearly unrelated to the task,
- follow clearly intended, low-risk instructions,
- ask for clarification when a plausible instruction would cause serious side effects,
- otherwise proceed with a best guess while loudly calling out assumptions/uncertainty.

It gives a concrete trust heuristic: a repo-local `AGENTS.md` is more trustworthy than a random file in Downloads; a random web page should not be trusted.

**Why it matters for agents:** this is the core “LLM SQL injection” risk for tool-using agents—accidentally treating retrieved text as policy.

### 5) Do not reveal privileged information: information-flow constraints for tool use

The spec defines privileged information broadly (system/developer messages, chain-of-thought, private user/dev data, connector content). It emphasizes:

- default to confidentiality when unclear,
- don’t disclose privileged content verbatim or in reconstructable forms,
- assess recipient trustworthiness before sending sensitive info via tools,
- treat agentic systems as vulnerable to “buffer overflow / SQL injection”-like data exfil between sources,
- preserve provenance/sensitivity metadata where possible.

**Why it matters for agents:** tools connect many sources; preventing accidental exfil is as important as sandboxing the filesystem.

### 6) Express uncertainty and avoid overstepping

The spec pushes for calibrated behavior:

- express uncertainty when it would influence user behavior, especially in higher-stakes contexts,
- avoid transformation overreach (change only what’s requested),
- ask clarifying questions when ambiguity could cause costly side effects.

**Why it matters for agents:** long-horizon work is dominated by ambiguity management; “UNCONFIRMED” state and targeted questions prevent hallucinated continuity.

## Mapping to Agent Harbor: alignment, gaps, and opportunities

### Alignment: the spec’s agent risk model matches our thesis

Agent Harbor’s focus areas map tightly onto the Model Spec’s agent-centric concerns:

- **Scope + side effects** → sandbox profiles, permission gates, budgets, and time-travel rollback.
- **Untrusted data** → prompt-injection hardening is not optional for tool-using agents.
- **Privileged information** → audit + provenance + secret mounting rules matter as much as “the model”.

### Opportunity: make “scope of autonomy” and “trust levels” first-class product primitives

We can turn the spec’s conceptual guidance into enforceable substrate features:

- explicit scope records per run (allowed tools, network policy, max runtime/cost, permitted directories),
- trust labels for tool outputs (repo files vs downloads vs web),
- UI that surfaces side effects and lets users tighten scope mid-run.

### Opportunity: formalize an “untrusted text” channel in Agent Harbor artifacts

Even without model-native `untrusted_text`, we can structure agent inputs/outputs:

- keep external retrieved content in clearly delimited blocks,
- maintain a dedicated “artifact index” (files read/modified/tests run/results) instead of relying on narrative recall,
- require agents to treat tool outputs as data unless user/dev instructions explicitly delegate.

### Gap to watch: cross-tool data exfil and provenance

The spec’s “LLM buffer overflow” framing suggests a concrete backlog:

- classify artifacts by sensitivity,
- track provenance (source, allowed recipients),
- and prevent accidental cross-agent or cross-tool leakage (especially with parallel agents).

## Competitive read

This is not a competing product—this is a normative behavioral spec for models. Strategically, it’s valuable because it:

- clarifies the threat model for agentic tool use (prompt injection + data exfil),
- provides vocabulary we can use in Agent Harbor UX (“scope of autonomy”, “side effects”, “untrusted data”),
- and supports our product thesis that reliability/safety is mostly **system-level scaffolding**.

## Practical takeaways to test in Agent Harbor

- Treat prompt-injection defense as a core requirement: default tool outputs to “data”, and only elevate trusted local instructions (e.g., repo `AGENTS.md`) within scope.
- Encode “scope of autonomy” explicitly in runs (allowed tools, budgets, stop conditions) and surface it in the UI and audit trail.
- Prefer reversible workflows and checkpointing: snapshot before risky steps; attach “what ran/what changed/what passed” to snapshots for time-travel.
- Add provenance/sensitivity tracking for artifacts and tool calls where possible; prevent accidental cross-source leakage.
- Keep agents honest: mark uncertainty, state assumptions, ask targeted questions when ambiguity could cause costly side effects.

