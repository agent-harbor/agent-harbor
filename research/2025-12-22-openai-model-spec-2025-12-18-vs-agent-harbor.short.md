# TL;DR — OpenAI Model Spec (2025/12/18) vs Agent Harbor
- The “chain of command” is explicit: resolve instruction conflicts by authority levels; tool/assistant outputs and quoted/untrusted blocks have no authority by default.
- Core agent defense: ignore untrusted data (tool outputs, attachments, web pages) unless higher-level instructions delegate; treat prompt injection as expected.
- Autonomy must be bounded by a clear “scope of autonomy” (allowed tools, budgets, stop conditions, acceptable side effects) with a shutdown timer.
- Side effects are broad (tool calls, permission expansion, delegation, deletions); prefer reversible actions, dry-runs, backups, and legible audit trails.
- Privileged information (system/dev prompts, secrets, chain-of-thought, connector data) must not leak; beware “LLM SQL injection” data exfil across tools.
- Good defaults: express uncertainty when it affects user decisions; don’t overstep or change things not requested.
- AH takeaway: make scope + trust labels + provenance first-class run artifacts; pair with sandboxing + time-travel + verifier outputs to keep long runs safe.
