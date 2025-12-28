# TL;DR — Abseil “Performance Hints” vs Agent Harbor
- Performance is a design constraint: pick faster options when they don’t add meaningful complexity; “profile later” can yield flat/slow systems.
- Use back-of-the-envelope estimation (operation cost intuition) to discard bad designs early.
- Measurement is the #1 tool: profile/measure before and during optimization.
- Library/API design matters: bulk APIs, view types (avoid copies), precomputed arguments, and clear thread-safety contracts.
- Main tactic buckets: algorithmic wins, better memory layout, fewer allocations, avoid unnecessary work, manage code size, and reduce lock contention.
- AH takeaway: treat performance as a verifier (bench/regression gates), not vibes; persist perf artifacts per run/snapshot.
- AH product angle: time-travel/forking makes performance experiments safer and more reproducible; keep harness overhead low to improve “tokens per task”.
