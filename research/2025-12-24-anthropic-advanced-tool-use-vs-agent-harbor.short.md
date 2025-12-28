# TL;DR — Anthropic Advanced Tool Use vs Agent Harbor
- Tool defs can eat the whole context (e.g., ~55K tokens for 58 MCP tools; Anthropic saw 134K pre-optimization).
- Tool Search Tool: defer most tools (`defer_loading`) and load only the few needed via search; ~77K → ~8.7K tokens before work begins.
- Tool Search Tool improves large-library MCP accuracy (Opus 4: 49%→74%, Opus 4.5: 79.5%→88.1%).
- Programmatic Tool Calling: orchestrate tools in sandboxed code; intermediate outputs stay out of model context.
- PTC reduces tokens (43,588→27,297 avg) and latency (fewer inference round-trips); also improves benchmark accuracy.
- Tool Use Examples: embed 1–5 realistic `input_examples` in tool defs to teach conventions beyond JSON schema (72%→90% accuracy).
- Layer features by bottleneck: schema bloat→search, big intermediates→PTC, parameter errors→examples.
- AH fit: sandbox + recording/time-travel are the audit/debug plane when intermediates are kept out of LLM context.
- AH takeaway: build/encourage on-demand tool discovery + code-orchestrated pipelines + example-driven tool metadata.
