# Spec/implementation audit: `specs/CLI/` P–Z against `crates/ah-cli` (2026-12-10)

<!-- cspell:ignore blobless -->

Ledger of the `audit-ah-cli-c` session. It audits every requirement of the
`specs/CLI/*.md` files whose names start with P–Z (AREQs, MUST/SHALL
statements, documented behaviour, flags, defaults, formats, error codes)
against the code at the tip of `origin/agents`. The audit is code reading
only: nothing was built or run. Read it before you audit the same files, so
you do not repeat this work.

Classes: **OK** (as specified), **DIFFERS**, **MISSING** (specified, not
built), **UNSPECIFIED** (built behaviour that matters but no spec states it),
**CONTRADICTS** (the spec contradicts itself or another spec), and
**planned** (the spec itself marks the behaviour as not built yet, so it is
not a finding). Every DIFFERS/MISSING/CONTRADICTS finding without an existing
record has one file under `issues/`. Each was searched first in `issues/`
(open, and the names of resolved ones), `milestones/`, the spec's own open
items and the audit sessions' shared claim list
(`~/audit-mgr/bin/audit-claim` on high-mem-server). Each was re-checked at
the tip named in its section.

The pickaxe search of the issue archive (`git log -S … -- issues/`) was not
run, because it timed out in the blobless clone. Duplicates were looked for
by `git grep` and among the file names of resolved issues.

| Spec              | Audited at                           | Status  |
| ----------------- | ------------------------------------ | ------- |
| `profile.md`      |                                      | pending |
| `proposals.md`    |                                      | pending |
| `README.md`       |                                      | pending |
| `repo.md`         |                                      | pending |
| `review-bench.md` |                                      | pending |
| `review.md`       |                                      | pending |
| `runtime.md`      |                                      | pending |
| `sandbox.md`      |                                      | pending |
| `search.md`       |                                      | pending |
| `server.md`       |                                      | pending |
| `session.md`      | 0abed1535a, re-checked at 5aef63e176 | done    |
| `snapshot.md`     |                                      | pending |
| `ssh.md`          |                                      | pending |
| `system.md`       |                                      | pending |
| `task.md`         |                                      | pending |
| `team.md`         |                                      | pending |
| `telemetry.md`    |                                      | pending |
| `tui.md`          |                                      | pending |
| `vm.md`           |                                      | pending |
| `voice.md`        |                                      | pending |
| `webui.md`        |                                      | pending |
| `workspace.md`    |                                      | pending |

## `session.md`

Covered: the Planned Changes block; § 3 in full (new, priority, rename,
list and the id prefixes, attach, run, report and the shape line, cost,
traffic, migrate, logs, watch, pause/resume/resume-ahr/cancel,
files/diff/snapshots, import, session-file); § 4.2 in full; and the
planned blocks (names, questions, manager visibility, fleet monitoring).

Findings:

| Requirement (spec line @0abed1535a)                                                                                                                      | Class                                                             | Code                                                       | Record                                                                                                                                           |
| -------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------- | ---------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| `ah session list --workspace`, `--repo` (229–248)                                                                                                        | MISSING                                                           | `session_cmd.rs` `SessionListArgs`; contract `FilterQuery` | `issues/2026-12-10-ah-session-list-has-no-workspace-or-repo-filter-that-its-reference-lists.org`                                                 |
| The report's shape line, the `shape` JSON object and the `session.finished` shape clause (740–866)                                                       | MISSING                                                           | `session_report.rs` `SessionReport`, `render`              | `issues/2026-12-10-ah-session-report-prints-no-shape-line-and-session-finished-carries-no-shape-clause.org`                                      |
| `diff --full/--format/--files`, `--context` maximum 10, `snapshots --format`, `files` line counts and timestamps (1384–1451) against § 4.2 (2147–2151)   | DIFFERS + CONTRADICTS                                             | `session_cmd.rs` diff/files/snapshots args                 | `issues/2026-12-10-ah-session-files-diff-and-snapshots-lack-the-flags-and-columns-their-section-3-reference-lists.org`                           |
| "a review run … registers no session" (684–685) against `Agent-Notification-Channel.md:1109`                                                             | CONTRADICTS                                                       | `review/run.rs` `ReviewRun::begin`                         | `issues/2026-12-10-session-md-says-a-review-run-registers-no-session-but-ah-review-registers-a-parent-session.org`                               |
| `resume --message` and `session run` still called planned (2109–2110; `snapshot.md:674–676`) although both are built                                     | CONTRADICTS                                                       | `session_cmd.rs` resume arm; `session_run.rs`              | `issues/2026-12-10-session-md-and-the-cli-rest-parity-table-still-call-session-resume-message-and-session-run-unbuilt.org`                       |
| The list section's branch-name session id and its repo-name and creation-time columns (318–321)                                                          | CONTRADICTS                                                       | `session_cmd.rs` `format_session_list_row`                 | `issues/2026-12-10-session-md-list-section-keeps-a-branch-name-session-id-scheme-and-repo-and-creation-time-columns-the-list-does-not-print.org` |
| `ah session audit` (2084–2098)                                                                                                                           | not built, and sits under the § 4.2 "historical notes" disclaimer | no subcommand or route                                     | no issue; the spec should mark it planned or drop it                                                                                             |
| `ah session search`; branch `--agent`/`--no-snapshot-warning`/`--yes`; `session run` in devcontainers, VMs and remote sessions; the `ah sessions` rename | planned                                                           | —                                                          | Federated-Session-Search status table; `milestones/2026-09-25-Federated-Session-Search.milestones.org`                                           |
| status, transcript, rewind, complete                                                                                                                     | planned or already recorded                                       | —                                                          | `issues/2026-11-24-session-rewind-session-transcript-and-manager-assign-are-specced-but-unbuilt.org`                                             |

OK: every documented flag and default of new, priority, rename, the rest of
list, the id prefixes (4-character minimum, 10 candidates, 3 s), attach
(back-off, timeouts, `AH_ATTACH_CONNECT_TIMEOUT`), the rest of report, cost,
traffic, migrate, logs, watch, pause/stop/cancel, resume, resume-ahr,
import and session-file. In § 4.2: show, prompt, participants, share, view,
delivery, the timeline/seek/branch commands, children/tree and contract. The
inspection time limits and environment variables in `session_git.rs` also
match (10 s answer deadline, SESSEND-AREQ1's 120 s end bound).

UNSPECIFIED:

- **`ah session list` flags:** `--agent`, `--project-id`, `--tenant-id`, `--task`.
- **`ah session list` columns:** `unregistered (…)` and `name:`.
- **Flags of other subcommands:** `files --page/--per-page`, `seek --mount-readonly/--pause-player`, `recording --output`.
- **Subcommands this spec does not describe:** `popup`, `switch-account`, `export`, `plan`, `goal`, `loop`, `mode`, `responsibility`, `branches`.

Not checked:

- **Server side, spot checks only:** the share policy, the resolver's ordering, how attach is authorized, the server-sent event broadcasts, and the report's contents once a session settles.
- **Not exercised:** how attach places panes in each terminal multiplexer, and live reconnection.
