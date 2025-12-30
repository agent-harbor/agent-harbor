# TL;DR — Peter Steinberger “Shipping at Inference-Speed” vs Agent Harbor

<!-- cspell:ignore Steinberger steipete VibeTunnel vibetunnel Clawdis xhigh ultrathink -->

- Claim: with GPT-5.2 Codex, output quality is high enough that his bottleneck is mostly **inference time** + “hard thinking”.
- Workflow: Codex CLI as daily driver; heavy **queueing** of follow-ups; minimal “plan mode” ceremony; short prompts + images for UI.
- Orchestration primitives: queueing, long-running multi-hour tasks across compactions, cross-project pattern transfer (`../project-folder`), multi-machine runs.
- Reliability primitives: explicit **tool-output budgets** + **auto-compaction thresholds**, `unified_exec`, and per-project `trust_level`.
- Concrete evidence: a ~5h Zig conversion (VibeTunnel) completed across multiple compactions; “Oracle” sidecar for deep research when stuck.
- AH takeaway: productize “shipping at inference speed” via first-class follow-up queues, artifact-backed compaction/recovery, and verifier-first (CLI-first) loops.
