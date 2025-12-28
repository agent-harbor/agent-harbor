# Anthropic “Introducing advanced tool use” — Implications for Agent Harbor

Source: https://www.anthropic.com/engineering/advanced-tool-use

This note summarizes Anthropic’s three “advanced tool use” features (Tool Search Tool, Programmatic Tool Calling, Tool Use Examples) and maps them to Agent Harbor’s product direction (sandboxed execution, long-horizon autonomy, time-travel, auditability).

## What the post says (post-first)

Anthropic is targeting the next stage of agent scale: models using **hundreds to thousands of tools** across many MCP servers, while still being usable (correct tool selection, correct parameters) and economical (context and latency).

They ship three complementary primitives:

### 1) Tool Search Tool (on-demand tool definitions)

**The problem:** Tool definitions (especially from MCP servers) can dominate the context window before any user request is processed. Their example five-server setup totals ~58 tools and ~55K tokens (GitHub ~26K, Slack ~21K, Sentry/Grafana/Splunk ~8K). They note Jira alone can be ~17K tokens and cite internal cases where tool definitions consumed **134K tokens**. Beyond cost, they observe frequent failures from **wrong tool selection** and **confusing similar tool names**.

**The solution:** Keep only a single “Tool Search Tool” loaded initially and mark most tools as **deferred** (`defer_loading: true`). When Claude needs capability, it first searches; only the returned references are expanded into full tool definitions in context.

**Key mechanics:**

- Tools are provided to the API but excluded from initial context if `defer_loading: true`.
- Claude searches (regex/BM25/custom embedding approaches) and only then loads a small set of matching tool definitions.
- Prompt caching is preserved because deferred tools are excluded from the initial prompt; they are only added after search.

**Reported impact:**

- “Traditional” approach: ~77K tokens consumed before work begins (tool defs + prompt/history).
- With Tool Search Tool: ~8.7K tokens consumed (search tool ~500 tokens + 3–5 tools ~3K tokens).
- Accuracy improvements on MCP evaluations with large tool libraries:
  - Opus 4: **49% → 74%**
  - Opus 4.5: **79.5% → 88.1%**

**When to use:** tool definitions >10K tokens, 10+ tools, multiple MCP servers, or tool selection issues; less useful for small libraries (<10) where tools are always needed anyway.

### 2) Programmatic Tool Calling (PTC) (tool orchestration in code, not in chat)

**The problem:** As tool workflows get more complex, two issues dominate:

1. **Context pollution** from intermediate results (e.g., large logs, many records, many line items) that the model doesn’t need verbatim.
2. **Inference overhead** (one inference pass per tool call) and error-prone “manual synthesis” in natural language.

**The solution:** Let Claude write orchestration code (Python in their examples) inside a **code execution environment**, which calls tools, processes intermediate results, and only returns the final output back to Claude’s context.

**Key mechanics:**

- You include the Code Execution tool and opt tools into programmatic calling via `allowed_callers: ["code_execution_…"]`.
- The API converts tool definitions into Python-callable functions for that code environment.
- Tool request/response loops happen between your app and the code runner; **tool outputs are processed by the code runner**, not appended to Claude’s conversational context.
- Only the **final stdout/result** from the code execution enters Claude’s context.

**Concrete example:** “Who exceeded Q3 travel budget?” is implemented as a single script that:

- fetches team members,
- fetches budgets by level,
- fetches expenses for each user **in parallel**,
- computes totals, filters down to just the offenders,
- prints a small JSON output (e.g., 1KB instead of ~200KB of raw data).

**Reported impact:**

- Average usage dropped from **43,588 → 27,297 tokens** (37% reduction) on complex research tasks.
- Latency improves by eliminating many model round-trips (19+ inference passes avoided in their example).
- Accuracy metrics improve in their internal benchmarks:
  - Internal knowledge retrieval: **25.6% → 28.5%**
  - GIA benchmark: **46.5% → 51.2%**

**When to use:** large datasets that only need aggregates/summaries, 3+ dependent tool calls, filtering/sorting/transformations before the model sees results, parallel operations, and cases where intermediate data shouldn’t influence reasoning; less useful for single simple calls or tasks where the model should see intermediates.

### 3) Tool Use Examples (encode conventions beyond JSON Schema)

**The problem:** JSON Schema defines structural validity, but not *usage conventions* (date formats, ID conventions, nested-object patterns, correlations between optional parameters).

**The solution:** Add concise, realistic `input_examples` directly to tool definitions (they suggest 1–5).

**Reported impact:** Tool Use Examples improved accuracy from **72% → 90%** on complex parameter handling.

**When to use:** tools with complex nested structures and many optional parameters, domain conventions, and families of similar tools; less useful for simple tools or universally understood formats.

### How Anthropic suggests layering these features

Pick the biggest bottleneck first:

- **Context bloat from tool definitions** → Tool Search Tool
- **Large intermediate results** → Programmatic Tool Calling
- **Parameter errors** → Tool Use Examples

Then layer more as needed. They also emphasize: good tool names/descriptions improve tool search, return-format documentation helps programmatic parsing, and examples should be realistic and focus on ambiguity.

## Mapping to Agent Harbor

Agent Harbor’s core thesis is that **system scaffolding** (sandboxing, traceability, replay, time-travel, verification) is what makes long-horizon agents usable. Anthropic’s post is about the complementary scaffolding needed on the **tooling/context** axis.

### Where this strongly aligns with Agent Harbor

- **Long-horizon autonomy needs context hygiene.** If agents are allowed to run “for hours” (AH’s secure YOLO mode), tool definitions and tool outputs are often the first thing that destroys reliability. The post’s primitives are basically “context budget controls for tool-heavy agents”.
- **Programmatic orchestration pairs with sandboxing.** PTC assumes a code runner that can safely execute orchestration logic and handle tool I/O. AH’s sandbox + per-session workspaces provide exactly the isolation and audit requirements for running such orchestration code.
- **Time-travel/audit become more important as you hide intermediates from the model.** PTC intentionally keeps intermediate data out of the model context. That’s good for tokens, but it means humans still need traceability when things go wrong. AH’s session recording, command traces, and snapshot/branch mechanics are an ideal “second plane of truth” for debugging and review.

### Practical patterns Agent Harbor can adopt (even beyond Claude)

1) **Treat tool definitions as a retrieval corpus, not a static prompt appendix**

- Create/maintain a canonical tool catalog (across MCP servers and any built-in tools).
- Introduce on-demand discovery once tool schemas/descriptions exceed a token budget threshold.
- Keep a small always-loaded “hot set” of 3–5 tools and defer everything else.

2) **Default to “intermediates as artifacts; summaries as context”**

- When tool outputs are large, use code-in-sandbox orchestration to compute aggregates and print a compact JSON “return value”.
- Store raw outputs as files/artifacts inside the workspace so they remain inspectable and time-travel-friendly without polluting the model context.

3) **Make tool docs example-driven**

- For complex tools, add a handful of realistic examples that encode conventions (formats, IDs, optional parameter patterns).
- Document return formats explicitly so programmatic orchestration is robust and less “guessy”.

### Competitive read

Anthropic’s features reduce the need for bespoke, Claude-specific context engineering in large tool libraries, but they don’t replace Agent Harbor’s differentiators:

- provider-agnostic execution substrate (multiple agent runners, multiple model providers),
- strong isolation and reproducibility,
- time-travel + branch-from-moment workflows,
- multi-OS verification and audit trails.

If anything, these platform features raise the baseline expectations for tool scale and reliability. Agent Harbor can treat them as “best practice primitives” to support (and mirror provider-agnostically) rather than as direct competition.

## Actionable takeaways for Agent Harbor

- Track and surface **tool-definition token budgets** (schemas + descriptions + examples) as a first-class constraint.
- Prefer **on-demand tool discovery** (search + defer loading) once tool libraries are non-trivial.
- For multi-step workflows or large tool outputs, push orchestration into **sandboxed code execution**, return only compact summaries to the model, and keep full intermediates as recorded artifacts.
- Treat tool metadata as versioned code: clear names/descriptions, explicit return formats, and 1–5 realistic examples when schema alone is ambiguous.

