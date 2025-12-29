# TL;DR — Peter Steinberger “Just Talk To It” vs Agent Harbor

<!-- cspell:ignore Steinberger steipete Vercel Ghostty Wispr Tauri Expo ultrathink -->

- Thesis: stop doing harness “charades”; run multiple Codex sessions in parallel, keep prompts short, and steer by interrupting early when scope (“blast radius”) grows.
- Core primitives: **blast-radius budgeting**, interrupt→status checkpoints, **atomic commits**, message queueing, and screenshots-as-context.
- Strong claim: many “hooks/plugins/subagents/MCPs” are mostly overhead; prefer CLIs + filesystem artifacts to avoid context/schema tax.
- AH mapping: productize cheap steering (interrupt+status+rollback), add blast-radius estimation + scope-creep detection, and make background task/stuck-process handling first-class.
- Tension to resolve: author prefers many agents in one folder (single dev server); AH defaults to isolated workspaces → needs a fast “shared feedback loop” story.
