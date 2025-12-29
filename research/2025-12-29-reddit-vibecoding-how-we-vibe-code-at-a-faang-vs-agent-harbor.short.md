# TL;DR — “How we vibe code at a FAANG” vs Agent Harbor

<!-- cspell:ignore FAANG SDLC -->

- OP’s “vibe coding” for prod is basically **standard SDLC + AI**: design doc → senior design review → subsystem docs → sprint tickets → **TDD (agent writes tests first)** → 2-person code review → staging → prod.
- Claimed impact: ~**30% faster** from proposal to production (anecdotal).
- Comments mostly argue this is **AI-assisted coding, not vibe coding**; OP clarifies “~80% of writing is AI” but the “vibes” are grounded in a design doc.
- AH implication: productize **design-review gates + tests-first harness phases** and use time-travel/forking to recover when reviews find a wrong architectural path.
