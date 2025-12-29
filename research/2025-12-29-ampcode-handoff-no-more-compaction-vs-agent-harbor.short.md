# Amp “Handoff (No More Compaction)” — TL;DR

Source: <https://ampcode.com/news/handoff> (fetched 2025-12-29)

- Amp removed `/compact` and introduced `/handoff`: instead of replacing history with a summary, you start a new focused thread by giving a goal.
- Amp generates a **draft new prompt** + a **relevant files list**; the user reviews/edits the draft before sending.
- Core bet: focused threads + explicit goals beat “meandering until context breaks, then compact”.
- AH mapping: implement “Handoff → New Task/Session” anchored to a chosen `FsSnapshot`, seeded by an artifact index (files touched/tests/logs), not a lossy summary.
- This fits AH’s time-travel + artifacts-first posture and naturally composes with a continuity ledger and a task-stack (“frame”) view.
