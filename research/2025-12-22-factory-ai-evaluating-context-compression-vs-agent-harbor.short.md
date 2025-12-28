# TL;DR — Factory.ai Evaluating Context Compression vs Agent Harbor
- Optimize for tokens-per-task: low-quality compaction causes re-fetch/retry thrash that dominates savings.
- ROUGE/embedding similarity miss what matters; probe-based tests measure functional continuation after truncation.
- Probes: recall (facts), artifact (files/changes), continuation (next steps), decision (rationale).
- Judge rubric: accuracy, context awareness, artifact trail, completeness, continuity, instruction following (0–5 each).
- Structured “anchored iterative summarization” scored best overall (3.70 vs Anthropic 3.44 vs OpenAI 3.35) at similar compression ratios.
- Artifact trail stayed weak for all methods (~2.2–2.5/5): summarization alone won’t reliably track file state.
- Practical fix: maintain a dedicated artifact index (files read/modified, commands/tests run, outcomes) separate from summary text.
- AH takeaway: add probe-based “memory regression” eval + tokens-per-task KPIs; pair with time-travel/recording for audit and recovery.
