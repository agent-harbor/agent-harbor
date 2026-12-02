# New questions (confirm-re042, 2026-11-30)

## new:1 — agent-harbor: how is a user-started GUI protected from a second extract-and-run start deleting its extraction directory?

- **Project / documents:** agent-harbor `specs/Agent-Harbor-GUI.md` (fact A16, rule 6); `upstream-patches/type2-runtime-remove-extract-and-run-directory/PR.md`.
- **Finding:** batch d032 F16, cluster `cov-agent-harbor-misc-part-4`, "Newly effective deletion has no specified lifetime protection for the shared extraction directory". Checked: holds in part, clears the bar. The PR.md half landed as `71fd7ff57`. The project-side gap waits in `reports/d032/ledger-waiting.json`.

**Question.** Rule 6 of `Agent-Harbor-GUI.md` protects only the login start (`NO_CLEANUP=1`, private `TMPDIR`). On a host without FUSE, a second user start under `--appimage-extract-and-run` exits on Electron's single-instance lock, and its runtime then removes the `appimage_extracted_<md5>` directory that the first GUI still uses. Which protection should the spec require?

**Options.**

1. The launcher sets `NO_CLEANUP=1` whenever a running instance holds the single-instance lock.
2. Every extract-and-run start uses a private `TMPDIR`, as the login start already does.
3. Accept and state the limitation (extract-and-run is a no-FUSE fallback) and plan nothing.

**The report, quoted** (`reports/d032/report.md` § Proposed amendments):

> - **F16, project side.** `specs/Agent-Harbor-GUI.md` protects only the login start (rule 6). A user's second `--appimage-extract-and-run` start removes the first GUI's extraction directory when it exits on the single-instance lock.
>   - Option 1: the launcher sets `NO_CLEANUP=1` whenever a running instance holds the lock.
>   - Option 2: every extract-and-run start uses a private `TMPDIR`.
>   - I am not sure which fits design D, so I made no edit. It is in the ledger.

and § What only a live run or an operator decision can settle: "Operator decisions: Q1 (F25). The F16 design choice."
