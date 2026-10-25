# Usage body fixtures (milestone AL24)

One file per known variant of each usage-body surface
(`crates/ah-account-limits/src/bodies.rs`, `UsageEndpoint::variant_ids`),
named `<surface>/<variant>.json`, and one `<surface>/unknown*.json` per
surface that no variant recognises. The shapes are the ones the parsers cite
(Claude Code's `/api/oauth/usage` schema, Codex's `RateLimitStatusPayload`,
Gemini CLI's `RetrieveUserQuotaResponse` and `LoadCodeAssistResponse`, the
community `copilot-api`'s `CopilotUsageResponse`, OpenRouter's documented
`/api/v1/key`). Every value is invented: no real account, email, organization
or project. `tests/variants.rs` reads them.
