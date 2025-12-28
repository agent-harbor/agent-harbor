# TL;DR — Amp “Agentic Review” vs Agent Harbor
- Code review becomes the bottleneck once agents write code quickly; Amp ships a dedicated review agent + UI.
- Key UX: pre-scan diff, recommend file review order, and summarize per-file + whole changeset (“where do I start?” solved).
- Keep diffs editable + navigable in-place (open full file diff with code navigation, including working changes).
- Split roles: writer agent generates code; reviewer agent produces actionable findings; feed comments back to close the loop.
- Multi-step/tool-backed review outperforms single-shot review by surfacing more bugs and filtering noise.
- Open questions mirror AH: review spans multiple threads; how to persist accepted/rejected feedback into long-term memory/rules (e.g., `AGENTS.md`).
- AH takeaway: make “review” a first-class harness phase (writer→reviewer→fixer→verify) with durable review artifacts tied to snapshots/time-travel.
