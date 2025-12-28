# TL;DR — Numman “Continuity Ledger” (compaction-safe) vs Agent Harbor
- Long-running Codex sessions drift unless continuity is explicit; put a continuity rule in `AGENTS.md` to run for hours coherently.
- Maintain one canonical `CONTINUITY.md` per workspace; don’t trust chat history unless it’s reflected there.
- At the start of every turn: read/update the ledger (goal, constraints, decisions, Done/Now/Next, key tool outcomes).
- Keep it short/stable (facts + bullets); mark missing info as `UNCONFIRMED` (never guess).
- On compaction/missing recall: rebuild from visible context, mark gaps, ask 1–3 targeted questions, continue.
- `functions.update_plan` is short-term scaffolding; the ledger is long-term “what/why/current state”.
- AH takeaway: treat a continuity ledger + artifact “working set” as a first-class, time-travelable run artifact to prevent drift.
