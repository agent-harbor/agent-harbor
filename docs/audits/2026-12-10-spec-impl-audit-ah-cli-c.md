# Spec/implementation audit: `specs/CLI/` P–Z against `crates/ah-cli` (2026-12-10)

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
items and the audit sessions' shared claim list (the audit manager's
ledger). Each was re-checked at
the tip named in its section.

The pickaxe search of the issue archive (`git log -S … -- issues/`) was not
run, because it timed out in the partial clone. Duplicates were looked for
by `git grep` and among the file names of resolved issues.

| Spec              | Audited at                           | Status |
| ----------------- | ------------------------------------ | ------ |
| `profile.md`      | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `proposals.md`    | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `README.md`       | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `repo.md`         | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `review-bench.md` | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `review.md`       | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `runtime.md`      | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `sandbox.md`      | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `search.md`       | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `server.md`       | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `session.md`      | 0abed1535a, re-checked at 5aef63e176 | done   |
| `snapshot.md`     | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `ssh.md`          | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `system.md`       | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `task.md`         | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `team.md`         | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `telemetry.md`    | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `tui.md`          | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `vm.md`           | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `voice.md`        | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `webui.md`        | 0abed1535a, re-checked at 70a2eb2cae | done   |
| `workspace.md`    | 0abed1535a, re-checked at 70a2eb2cae | done   |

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

## `repo.md` and `task.md`

Audited at 0abed1535a and re-checked at 70a2eb2cae; none of the cited files
changed in between.

Covered: all of repo.md (repo list/scan/show/add/remove, repo branch, the
workspace commands, repo init, health and `HLTH-AREQ1`–`3`, the provisional and
planned blocks) and all of task.md (§2 the task branch, workspace allocation,
ssh/winrm, the `--remote` alias, get/sessions/pause/resume/stop/cancel/diff;
§2.1 scheduled tasks; §4.1 options, multiple agents, cloud agents, behaviour,
the push step, exit codes).

| Requirement (spec line @0abed1535a)                                                                                 | Class                                                            | Record                                                                                                            |
| ------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| repo list `--local`, `--provider`, default sort (repo.md:21–24)                                                     | DIFFERS                                                          | `issues/2026-12-10-ah-repo-list-filters-local-by-missing-remote-ignores-provider-and-sorts-by-last-accessed.org`  |
| repo scan `--max-depth` (no limit) and default exclusions (repo.md:51–63)                                           | DIFFERS                                                          | `issues/2026-12-10-ah-repo-scan-stops-at-depth-three-and-uses-another-default-exclusion-list.org`                 |
| scan and add derive different ids for the same path (repo.md:47, 108)                                               | DIFFERS                                                          | `issues/2026-12-10-ah-repo-scan-reports-a-repository-added-by-ah-repo-add-as-a-failure.org`                       |
| remove and branch delete confirm unless `--yes` (repo.md:116, 226)                                                  | DIFFERS                                                          | `issues/2026-12-10-json-skips-the-confirmation-of-ah-repo-remove-and-ah-repo-branch-delete.org`                   |
| branch create `-c/--checkout` (repo.md:206–208)                                                                     | DIFFERS                                                          | `issues/2026-12-10-ah-repo-branch-create-checks-out-the-new-branch-without-checkout.org`                          |
| branch names with a slash (repo.md:202–217)                                                                         | DIFFERS                                                          | `issues/2026-12-10-ah-repo-branch-rejects-branch-names-with-a-slash.org`                                          |
| branch delete `--remote` (repo.md:232)                                                                              | MISSING                                                          | `issues/2026-12-10-ah-repo-branch-delete-remote-deletes-no-remote-branch.org`                                     |
| workspace list/create (repo.md:245–273) against workspace.md                                                        | CONTRADICTS                                                      | `issues/2026-12-10-repo-md-documents-ah-workspace-list-and-create-differently-from-workspace-md.org`              |
| repo init prompt contents; approval against non-interactive (repo.md:314–322)                                       | DIFFERS + CONTRADICTS                                            | `issues/2026-12-10-the-repo-init-workflow-prompt-omits-the-steps-repo-md-says-it-instructs.org`                   |
| health `--supported-agents all` and the config key (repo.md:538–573)                                                | DIFFERS                                                          | `issues/2026-12-10-ah-health-supported-agents-all-probes-an-agent-named-all-and-ignores-the-config.org`           |
| health `--check-agent-credentials skip` (repo.md:576)                                                               | DIFFERS                                                          | `issues/2026-12-10-ah-health-check-agent-credentials-skip-still-runs-the-credential-probes.org`                   |
| health registry and fix commands still marked proposed (repo.md:600–656)                                            | DIFFERS (stale status)                                           | `issues/2026-12-10-repo-md-still-marks-the-implemented-ah-health-registry-and-fix-commands-as-proposed.org`       |
| `--prompt`/`--prompt-file` used verbatim (task.md:780–781)                                                          | DIFFERS                                                          | `issues/2026-12-10-ah-task-create-strips-comment-lines-from-a-prompt-given-with-prompt-or-prompt-file.org`        |
| the push prompt's text (task.md:889–893)                                                                            | DIFFERS                                                          | `issues/2026-12-10-ah-task-create-waits-for-the-push-answer-without-printing-the-push-prompt.org`                 |
| branch cleanup on errors; exit 10 aborts (task.md:897–935)                                                          | DIFFERS                                                          | `issues/2026-12-10-ah-task-create-leaves-the-new-branch-behind-on-exit-10-and-devshell-errors.org`                |
| exit codes 2–9 (task.md:937–953)                                                                                    | MISSING                                                          | `issues/2026-12-10-ah-task-create-never-returns-the-documented-exit-codes-2-to-9.org`                             |
| `--model`/`--instances` bind to the preceding `--agent` (task.md:523–536)                                           | DIFFERS                                                          | `issues/2026-12-10-ah-task-create-applies-model-and-instances-to-the-last-agent-regardless-of-their-position.org` |
| `--repo`, `--branch`, `--crate-metadata-commits`, the per-provider workspace flags, `ah task --remote`              | MISSING                                                          | `issues/2026-12-10-ah-task-create-refuses-documented-options-and-the-ah-task-remote-alias-needs-create.org`       |
| `--follow` opens the TUI/WebUI (task.md:452, 519, 762)                                                              | MISSING                                                          | `issues/2026-12-10-ah-task-create-follow-prints-a-hint-instead-of-opening-the-ui.org`                             |
| a server-routed task prints its task id (task.md:729, 762, 918)                                                     | DIFFERS                                                          | `issues/2026-12-10-ah-task-create-on-a-server-prints-no-task-id-without-json.org`                                 |
| scheduled-task list `--workspace`; show the next 5 fire times (task.md:361–373)                                     | MISSING                                                          | `issues/2026-12-10-ah-scheduled-task-list-has-no-workspace-filter-and-show-omits-the-next-fire-times.org`         |
| `--remote-server` "not wired" (snapshot.md:581, API.md) against task.md:43–60                                       | CONTRADICTS                                                      | `issues/2026-12-10-the-cli-rest-parity-table-still-says-ah-task-create-remote-server-is-not-wired.org`            |
| the editor hint and the empty-prompt abort (task.md:624–628, 789–798)                                               | CONTRADICTS + DIFFERS                                            | `issues/2026-12-10-the-task-editor-hint-and-empty-prompt-abort-differ-from-the-spec.org`                          |
| `task-template` relative to its config file (task.md:621–622)                                                       | DIFFERS                                                          | `issues/2026-12-10-the-task-template-setting-is-read-relative-to-the-repository-root.org`                         |
| `--auto-answer continue` (task.md:483)                                                                              | already recorded                                                 | `issues/2026-11-30-the-evaluation-scheduler-lets-the-manager-continue-a-session-with-no-manager-block-…`          |
| `ah ssh --sandbox` fails closed (task.md:184–188)                                                                   | already recorded                                                 | `issues/2026-11-30-a-remote-sandbox-request-runs-the-agent-without-its-sandbox-profile.org`                       |
| branch create's protected-pattern check (repo.md:203)                                                               | MISSING (minor; not filed, the spec does not say what it checks) | —                                                                                                                 |
| task-branch delivery; repo init `--json`; repo instructions; Enabled Practices; ISO/RRULE schedules; WinRM sessions | planned                                                          | —                                                                                                                 |

OK: about 40 repo.md items and 55 task.md items, including execution routing
(`--execution`, `--remote-server`), the detach flags, the task
get/sessions/pause/resume/stop/cancel/diff commands, and the `--schedule`
flags and defaults.

UNSPECIFIED:

- **`ah repo show`:** `--commits N` prints "(Not yet implemented …)".
- **`ah repo add` / `remove`:** `repo add --name`, and the `-y` short forms.
- **`ah repo init`:**
  - it forces `--execution local` and defaults `--fs-snapshots` to disable;
  - it does not validate `--vcs` or `--devenv`.
- **`ah health`:** `--skip-browser-profiles`, `--fuse-preflight`, `--caches`, and extra JSON keys.
- **`ah task create`:** about 20 unlisted flags (`--working-copy`, `--seccomp`, `--mcp-config`, the desktop and voice flags, the REST target flags, …).
- **`$EDITOR`:** run as a single program name, so `EDITOR="code --wait"` fails.

Not checked:

- **Needs a running system:** the inline editor, the `--detach --json` payload, the fleet, cloud and browser paths, and the macOS proxy-trust fixes.
- **Not traced:** whether workspace planning allocates nothing (only a code comment says so).

## `review.md`, `review-bench.md`, `snapshot.md`, `proposals.md`, `profile.md`

Audited at 0abed1535a and re-checked at 70a2eb2cae.

The `ah branch` part of snapshot.md (lines 40–546) was audited by a helper
whose model was not set explicitly. A verifier then re-traced its
five findings independently: all five are confirmed, and three had their
citations corrected.

| Requirement (spec line @0abed1535a)                                                                                                                                                     | Class                 | Record                                                                                                                                                                                                                                                         |
| --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `review changes <COMMIT\|BRANCH>` reviews that commit (review.md:20–23)                                                                                                                 | DIFFERS               | `issues/2026-12-10-ah-review-changes-with-a-commit-or-branch-reviews-its-diff-to-the-working-tree-not-the-commit.org`                                                                                                                                          |
| isolated runs start every reviewer at once (review.md:13–17, 110–112)                                                                                                                   | DIFFERS               | `issues/2026-12-10-ah-review-isolated-runs-default-to-two-concurrent-claude-reviewers-not-all-selected.org`                                                                                                                                                    |
| `--multiplexer ah` (review.md:170–173)                                                                                                                                                  | DIFFERS               | `issues/2026-12-10-ah-review-multiplexer-refuses-the-ah-value-the-spec-lists.org`                                                                                                                                                                              |
| `ah snapshot` honours `--server`/`AH_REMOTE_SERVER` as `ah branch` does (snapshot.md:20–22)                                                                                             | DIFFERS               | `issues/2026-12-10-ah-snapshot-answers-from-the-local-store-when-the-server-is-named-by-server-or-ah-remote-server.org`                                                                                                                                        |
| snapshot list `--workspace-path` (snapshot.md:29–36)                                                                                                                                    | DIFFERS               | `issues/2026-12-10-ah-snapshot-list-workspace-path-matches-only-the-exact-canonical-path-string.org`                                                                                                                                                           |
| branch delete refuses while a live session uses the branch (snapshot.md:258–262)                                                                                                        | MISSING (high)        | `issues/2026-12-10-ah-branch-delete-reclaims-a-branch-while-a-live-session-works-in-it.org`                                                                                                                                                                    |
| branch create's `fs-snapshots`/`working-copy` config fallback (snapshot.md:91–92)                                                                                                       | MISSING               | `issues/2026-12-10-ah-branch-create-ignores-the-fs-snapshots-and-working-copy-config-keys.org`                                                                                                                                                                 |
| local against remote routing of create and of list/show/delete (snapshot.md:46–49, 222–227)                                                                                             | DIFFERS + CONTRADICTS | `issues/2026-12-10-ah-branch-create-provisions-locally-under-a-configured-rest-target-that-list-show-and-delete-follow.org`                                                                                                                                    |
| where `post-create` runs (snapshot.md:128–130; Configuration.md)                                                                                                                        | CONTRADICTS           | `issues/2026-12-10-the-branch-post-create-hook-runs-at-the-clone-path-not-in-the-view-ah-branch-exec-builds.org`                                                                                                                                               |
| `--cwd` lies inside branch B's working copy (snapshot.md:96–100)                                                                                                                        | MISSING               | `issues/2026-12-10-ah-branch-create-inside-a-branch-records-it-as-parent-for-a-cwd-outside-its-working-copy.org`                                                                                                                                               |
| smart resolution limited to the conflicting paths; `review milestone --run-tests`; the `--working-copy` default; badge PUT revision; snapshot over FSKit; AgentHarborFS snapshot delete | already recorded      | `issues/2026-12-06-a-smart-loop-…`, `2026-11-29-milestone-complete-run-tests-…`, `2026-09-26-review-working-copy-default-…`, `2026-11-30-a-badge-configuration-put-…`, `2026-11-27-ah-snapshot-create-…-fskit`, `2026-11-25-the-agentharborfs-control-plane-…` |
| all of review-bench.md; `--shared-context-fork`; `review milestone --diff-base`; proposals.md's "not built" items                                                                       | planned               | —                                                                                                                                                                                                                                                              |

OK:

- **review.md:** about 35 requirement groups: reviewer selection, `--loop`, merge and push policies, detach precedence, project-loop trust, the prompt rules, the submodule guard, cleanup, and `ah review milestone`.
- **snapshot.md:**
  - `ah snapshot` local create/list/show/delete;
  - all of `ah feedback`;
  - about 22 `ah branch` groups.
- **proposals.md and profile.md:** all of proposals.md list/show/approve/reject and the gateway flags; all of profile.md.

UNSPECIFIED:

- **`ah review` flags with no spec text:** `--accounts-strategy`, `--sandbox-type`, `--allow-containers`, `--allow-vms`, `--allow-kvm`, the `--vm-*` flags, `--starting-point`, `--slow-threshold`, `cleanup --dry-run`, `merge --resolver-timeout` and `AH_REVIEW_RESOLVER_TIMEOUT`.
- **Defaults and environment:** `AH_AGENT` supplies the default `--agent`; panes are suppressed by `AH_REVIEW_NO_MUX`, `IN_AGENT_SHELL` or a non-TTY stdout.
- **Merge policy:** `--push-policy on-pass` needs `--merge-policy on-pass`.
- **`ah branch create`:**
  - `--session` is ignored on the local path;
  - the local-only flags are ignored on the remote path;
  - `branch diff` and `branch file` have no local form, although the synopsis marks `--remote-server` optional.

Not checked:

- **Daemon side of `ah review`:** launch-envelope enforcement, nudge budgets, held-resource disposition.
- **Connector gateway:** the `tools/list` filtering, traced only in part.
- **`ah snapshot delete`:** per-provider semantics.
- **`ah branch`:** the view internals, ZFS promote, and the Windows and macOS paths.

## `sandbox.md`, `vm.md`, `workspace.md`, `search.md`

Audited at 0abed1535a and re-checked at 70a2eb2cae.

| Requirement (spec line @0abed1535a)                                                                                                                                                                                                               | Class                                                                                                                      | Record                                                                                                                                                                                                        |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| flags rejected under `--via-daemon` exit 2 (sandbox.md:354–360, 402)                                                                                                                                                                              | DIFFERS (exits 1)                                                                                                          | `issues/2026-12-10-ah-sandbox-via-daemon-exits-1-not-2-for-the-flags-it-rejects.org`                                                                                                                          |
| mmap-exec policy values (sandbox.md:282) against sandbox.md:283, Configuration.md and Sandbox-Profile-Catalog.md                                                                                                                                  | CONTRADICTS                                                                                                                | `issues/2026-12-10-sandbox-md-names-mmap-exec-policy-values-the-cli-does-not-accept.org`                                                                                                                      |
| `--orchestrator` azure-vm/oci-compute/ovh-cloud/openstack (vm.md:26–49)                                                                                                                                                                           | DIFFERS (refused)                                                                                                          | `issues/2026-12-10-ah-vm-refuses-the-azure-oci-ovh-and-openstack-orchestrators-its-spec-lists.org`                                                                                                            |
| `--cache-from` (vm.md:185–186)                                                                                                                                                                                                                    | MISSING (parsed and ignored)                                                                                               | `issues/2026-12-10-ah-vm-build-accepts-cache-from-and-ignores-it.org`                                                                                                                                         |
| the default backend follows the recipe family (vm.md:181–183)                                                                                                                                                                                     | DIFFERS                                                                                                                    | `issues/2026-12-10-ah-vm-recipe-commands-pick-the-first-available-backend-not-the-one-the-recipe-family-selects.org`                                                                                          |
| `--backend tart\|kubevirt` (vm.md:179–180)                                                                                                                                                                                                        | DIFFERS                                                                                                                    | `issues/2026-12-10-ah-vm-backend-rejects-the-backend-names-its-spec-documents.org`                                                                                                                            |
| a dirty starting point excludes untracked files (vm.md:461–466; Session-Starting-Points.md:749–751)                                                                                                                                               | DIFFERS                                                                                                                    | `issues/2026-12-10-a-dirty-vm-starting-point-copies-untracked-files-that-the-spec-excludes.org`                                                                                                               |
| the starting-point tag format (vm.md:431–438)                                                                                                                                                                                                     | DIFFERS                                                                                                                    | `issues/2026-12-10-ah-vm-starting-point-tags-images-differently-than-its-spec-says.org`                                                                                                                       |
| shell/gc/promote/inspect take `--backend` (vm.md:20–22 against 241–382)                                                                                                                                                                           | CONTRADICTS                                                                                                                | `issues/2026-12-10-vm-md-says-shell-gc-promote-and-inspect-honour-backend-but-none-takes-it.org`                                                                                                              |
| `--from-stage K --verbose` (vm.md:187–199)                                                                                                                                                                                                        | MISSING                                                                                                                    | `issues/2026-12-10-ah-vm-build-has-no-verbose-flag-for-the-from-stage-invalidation-log-its-spec-describes.org`                                                                                                |
| `ah workspace init --replace`; `index_pending` in the search JSON; Linux local launchers ignore `--allow-vms`/`--mmap-exec-*`/`--no-escape`                                                                                                       | already recorded                                                                                                           | `issues/2026-11-30-applying-another-workspace-template-…`, `2026-12-05-the-session-index-backlog-drains-only-when-a-search-arrives-…`, `2026-12-09-no-linux-local-launcher-reads-vms-mmap-exec-or-escape.org` |
| non-local kinds and `--starting-point` (SBP-M11); `--docker-api`; `--allow-kvm no`; Linux exit-status propagation; brokered egress in `ah sandbox`; `search --mode grep`; the federated `--server all\|none` fan-out; inspect's provider metadata | planned (in this spec or the one it defers to); sandbox.md's egress-broker text and search.md's fan-out text do not say so | —                                                                                                                                                                                                             |

OK:

- **sandbox.md:** about 45 items, including the selection and override flags, the `AH_SANDBOX_*` table, exit 2 for conflicting selections, and the `--via-daemon` job behaviour.
- **vm.md:** about 25 items.
- **workspace.md:** about 30 items (all 17 subcommands).
- **search.md:** about 25 items (exit codes 0–3 and the output forms).

UNSPECIFIED:

- **`ah sandbox` branch handling:** `$AH_BRANCH_ID` fallback for `--branch`; runs in place inside an inherited branch view.
- **`ah sandbox` flags:**
  - `--tmpfs-size 0`;
  - `--ttl`, `--job-name` and `--label` are silently ignored without `--via-daemon`;
  - extra `--fs-snapshots` values.
- **`ah vm`:** a selectable `docker` orchestrator, cloud region defaults, a hidden `cleanup-watchdog`, `gc --prune-stopped-executors`.
- **`ah search`:** `--count` conflicts with `--ids-only`.

Not checked:

- **Platforms:** macOS and Windows runtime behaviour, and the Tart/Lima/Hyper-V import paths.
- **Server side:** the server-side workspace endpoints and the hub's query handling.
- **Defaults:** the built-in profile's defaults as they reach `SandboxSpec`.

## `README.md`, `runtime.md`, `ssh.md`, `system.md`, `team.md`, `telemetry.md`, `tui.md`, `voice.md`, `webui.md`

Audited at 0abed1535a and re-checked at 70a2eb2cae.

| Requirement (spec line @0abed1535a)                                                                                                          | Class                                           | Record                                                                                                                              |
| -------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| `ah remote agents\|runtimes\|executors` (runtime.md:9–29)                                                                                    | MISSING                                         | `issues/2026-12-10-ah-remote-agents-runtimes-and-executors-are-specified-but-ah-has-no-remote-command.org`                          |
| README index rows `ah project`, `ah runtime`, `ah service`; about 30 commands not indexed                                                    | DIFFERS + CONTRADICTS                           | `issues/2026-12-10-the-cli-readme-subcommand-index-names-commands-ah-does-not-have-and-omits-many-it-has.org`                       |
| global `--quiet` (README:27, 74)                                                                                                             | MISSING                                         | `issues/2026-12-10-the-global-quiet-flag-the-cli-readme-lists-does-not-exist.org`                                                   |
| `--experimental-features managed-sandbox` (README:77)                                                                                        | MISSING                                         | `issues/2026-12-10-experimental-features-rejects-managed-sandbox-which-the-cli-readme-lists-as-supported.org`                       |
| multiplexer auto-detection tmux > zellij > screen on PATH (README:167)                                                                       | DIFFERS                                         | `issues/2026-12-10-multiplexer-auto-detection-always-picks-tmux-instead-of-the-first-of-tmux-zellij-screen-on-path.org`             |
| README examples (README:215–286)                                                                                                             | DIFFERS                                         | `issues/2026-12-10-the-cli-readme-examples-use-commands-and-flags-ah-rejects.org`                                                   |
| `ah ssh -i/--identity`, `--workspace`, `-- AGENT_COMMAND`; winrm `--auth` (ssh.md:16–47)                                                     | DIFFERS / MISSING                               | `issues/2026-12-10-ssh-md-documents-identity-workspace-agent-command-and-winrm-auth-options-ah-ssh-and-ah-winrm-do-not-take.org`    |
| `ah ssh` with the global `--non-interactive`/`--json` (ssh.md:27–28)                                                                         | DIFFERS (ignored)                               | `issues/2026-12-10-ah-ssh-ignores-the-global-non-interactive-and-json-flags.org`                                                    |
| `ah team members`/`workspaces`, the `--org` default (team.md:22–27)                                                                          | MISSING / DIFFERS                               | `issues/2026-12-10-ah-team-has-no-members-or-workspaces-subcommand-and-cannot-list-a-teams-workspace-ownership.org`                 |
| `ah grants revoke --force` and its confirmation (team.md:42)                                                                                 | MISSING                                         | `issues/2026-12-10-ah-grants-revoke-has-no-force-flag-and-revokes-without-asking-for-confirmation.org`                              |
| `unmount-fskit` falls back to `-f` (system.md:99)                                                                                            | DIFFERS (refused on purpose; the spec is stale) | `issues/2026-12-10-system-md-says-unmount-fskit-falls-back-to-umount-f-which-the-command-deliberately-never-does.org`               |
| voice transcribe/voices use the configured provider (voice.md:29, 56)                                                                        | DIFFERS                                         | `issues/2026-12-10-ah-voice-transcribe-and-ah-voice-voices-ignore-the-users-voice-configuration.org`                                |
| `voice rebuild-dictionary` (voice.md:47)                                                                                                     | DIFFERS                                         | `issues/2026-12-10-ah-voice-rebuild-dictionary-only-prints-the-vocabulary-and-rebuilds-nothing.org`                                 |
| arena non-interactive default (tui.md:64–65; TUI-PRD.md:1543 against 1568)                                                                   | DIFFERS + CONTRADICTS                           | `issues/2026-12-10-the-arena-non-interactive-default-is-false-in-code-while-tui-md-says-true-and-the-tui-specs-disagree.org`        |
| `--agent-arena-non-interactive`, `AH_AGENT_ARENA_NON_INTERACTIVE` (tui.md:68)                                                                | MISSING                                         | `issues/2026-12-10-the-agent-arena-non-interactive-flag-and-env-var-tui-md-names-do-not-reach-the-setting.org`                      |
| `ah chat`, `ah cloud-agent`, `ah session audit`; `ah fleet`, `ah db`; `ah agent ui`; the `ah inbox` verbs; winrm sessions; `ah task --arena` | already recorded or planned                     | `crates/ah-cli/tests/cli_doc_flag_parity.rs` `DOCUMENTED_BUT_UNIMPLEMENTED`; the specs; UI-Introspection M4; SSH-Remote-Sessions M6 |

OK:

- **README.md:** 8 items, including bare `ah`, the global flags, `--fs-snapshots`, `--log-level` and shell completion.
- **Fully OK:** system.md apart from the one finding; all of telemetry.md and webui.md.
- **Mostly OK:** team.md list and grants; tui.md flags and naming; voice.md record and correct.

UNSPECIFIED:

- **Global flags:**
  - `--log-format`, `--log-dir`, `--log-file`;
  - `--repo`, `--config`, `--log-level` and `--experimental-features` are refused after a subcommand.
- **`ah ssh`:** about 11 unlisted flags.
- **`ah team`:** create/rename/delete, the member verbs, `workspace move`, executor enroll/revoke.
- **`ah grants`:** ignores the global `--json`.
- **`ah system`:** four extra subcommands.
- **`ah voice`:** synthesize, say, vad, samples, bench, budget.
- **`ah webui`:** a mismatched `--port` is an error while a mismatched `--host` only warns.

Not checked:

- **Owned by other specs:** README sections whose behaviour another spec owns (only the flags' presence was checked).
- **Runtime behaviour:** ssh PTY and recording behaviour.
- **Multiplexer backends:** the zellij, screen and ah backends' window references.
- **Daemon side:** what happens behind telemetry, grants and the WebUI cookies.

## `server.md`

Audited at 0abed1535a and re-checked at 70a2eb2cae; none of the cited files
changed in between. The spec was split into five line ranges, each audited by
a helper whose model was not set explicitly. Two verifiers then
re-traced all 33 findings independently at 70a2eb2cae: all are confirmed, and
ten had their citations or wording corrected.

Covered: the intro (Planned Changes, §10 Server & Executor, package hooks);
`ah server` activate/cleanup-installed-version, start (every option, the flat
form, the environment, performance), status, footprint, set-password
(SETPW-AREQ1–4), bootstrap-token, healthcheck, tls-internal, hub-select,
show-launcher, autostart, remote-tasks, enrollment-agent, install; `ah enroll`;
`ah executors mint-token`; `ah servers proxy`; `ah executor enroll`; every
`ah agent` subcommand the page documents (command, evidence, issue,
notifications, the background commands, ask-user, start with REC-AREQ1,
models, workspace prepare, fs, followers, record, follow-cloud-task,
ask-expert, branch); `ah sandbox`; `ah show-sandbox-execution`.

Findings (one issue each, under `issues/2026-12-10-<name>.org`):

| Requirement (server.md line @0abed1535a)                                                                 | Class           | Issue name                                                                                                                                       |
| -------------------------------------------------------------------------------------------------------- | --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| `server status --json` shape (780)                                                                       | DIFFERS         | `ah-server-status-json-has-not-running-and-a-rest-object-not-the-stopped-stale-and-rest-port-the-spec-documents`                                 |
| the timing log lines are both planned (751) and shipped (669)                                            | CONTRADICTS     | `server-md-marks-the-slow-request-and-slow-job-log-lines-planned-though-the-same-page-documents-them-as-shipped`                                 |
| `remote-tasks --json` action field (1246)                                                                | DIFFERS         | `ah-server-remote-tasks-json-carries-no-action-field`                                                                                            |
| `enrollment-agent` described as the M9 skeleton (1291)                                                   | DIFFERS (stale) | `ah-server-enrollment-agent-is-still-described-as-the-m9-skeleton-that-only-logs-would-connect`                                                  |
| `server install` Linux units (1343)                                                                      | DIFFERS         | `ah-server-install-points-linux-users-at-systemd-units-under-packaging-linux-that-do-not-exist`                                                  |
| `mint-token` credential order (1393) against login.md:175                                                | CONTRADICTS     | `server-md-says-mint-token-prefers-the-catalog-api-key-but-login-md-and-the-code-prefer-the-stored-session`                                      |
| `executor enroll` options (1540)                                                                         | DIFFERS         | `ah-executor-enroll-documents-a-flag-set-its-parser-does-not-accept`                                                                             |
| `command message --message-file` and stdin (1698)                                                        | MISSING         | `ah-agent-command-message-has-no-message-file-and-does-not-read-stdin`                                                                           |
| `message` to a bare session id (1694)                                                                    | DIFFERS         | `a-bare-session-id-recipient-is-resolved-as-a-responsibility-label-though-the-spec-lists-it-unprefixed`                                          |
| `message` route (1717) against ANC-AREQ7                                                                 | CONTRADICTS     | `server-md-says-ah-agent-command-message-posts-only-to-ah-api-base-url-or-ah-remote-server-but-it-sends-to-the-sessions-own-daemon-first`        |
| `notifications` terminal statuses (2091)                                                                 | DIFFERS         | `ah-agent-notifications-ends-its-stream-on-interrupted-which-server-md-does-not-list-as-terminal`                                                |
| the `ah sandbox` section (2312) against sandbox.md                                                       | CONTRADICTS     | `server-mds-ah-sandbox-section-documents-flags-and-a-tui-launch-that-contradict-specs-cli-sandbox-md-and-the-cli`                                |
| `agent start` `--repo/--devcontainer/--env/--timeout/--output-dir/--follow`, `--agent X@VER` (2510–2577) | MISSING         | `ah-agent-start-lacks-the-env-timeout-output-dir-follow-devcontainer-and-repo-options-server-md-lists`                                           |
| `agent start --sandbox <KIND>`, `--allow-egress` (2539) against sandbox.md:78                            | CONTRADICTS     | `server-md-lists-superseded-sandbox-flags-for-ah-agent-start-that-contradict-sandbox-md-and-its-own-example-fails`                               |
| `--non-interactive` requires `--prompt` (2511)                                                           | DIFFERS (stale) | `server-md-says-ah-agent-start-non-interactive-requires-a-prompt-but-the-command-accepts-an-empty-start`                                         |
| `--llm-api` aliases and presets (2527)                                                                   | DIFFERS         | `ah-agent-start-passes-an-llm-api-alias-or-preset-name-to-the-agent-as-its-api-url`                                                              |
| the in-VM `ah webui` flow (2719)                                                                         | DIFFERS         | `server-md-describes-the-removed-in-vm-ah-webui-and-post-tasks-flow-for-the-vm-sandbox`                                                          |
| `--agent-ui-style` spellings (2523)                                                                      | DIFFERS         | `agent-ui-style-refuses-the-agent-harbor-spelling-and-upper-case-values-server-md-documents`                                                     |
| `ACP_OUTPUT` forwarded (2757)                                                                            | MISSING         | `the-acp-client-launch-never-sets-acp-output-which-server-md-says-it-forwards`                                                                   |
| Codex MCP `CODEX_CONFIG_DIR` (2939) against Codex.md:393                                                 | CONTRADICTS     | already recorded: `codex-md-says-agent-harbor-sets-codex-config-dir`                                                                             |
| scope `SIGKILL` after 250 ms (3238)                                                                      | DIFFERS         | `server-md-says-a-sandbox-launch-kills-its-scope-250-ms-after-a-stop-but-it-waits-up-to-10-s-for-the-inner-launcher`                             |
| `fs status [PATH]` (3513)                                                                                | DIFFERS         | `ah-agent-fs-status-accepts-no-positional-path`                                                                                                  |
| `fs status --detect-only` (3507)                                                                         | DIFFERS         | `ah-agent-fs-status-detect-only-still-runs-provider-selection-and-fails-with-it`                                                                 |
| `fs init-session` removed (3584)                                                                         | DIFFERS         | `ah-agent-fs-init-session-still-ships-as-a-stub-though-the-spec-says-it-was-removed`                                                             |
| `followers accept-connections` (3587)                                                                    | MISSING         | `ah-agent-followers-accept-connections-is-not-implemented`                                                                                       |
| `followers sync-fence` selectors (3619)                                                                  | MISSING         | `ah-agent-followers-sync-fence-accepts-no-tag-host-or-all-selector`                                                                              |
| the recorder's exit message (3717)                                                                       | DIFFERS         | `the-passthrough-recorder-reports-a-non-zero-exit-as-some-n-instead-of-n`                                                                        |
| `record export --include-snapshot=none` (3686)                                                           | DIFFERS         | `ah-agent-record-export-include-snapshot-none-writes-an-empty-ahr-and-ignores-the-session`                                                       |
| `branch enter/delete <name>` (3966, 4025)                                                                | DIFFERS         | `ah-agent-branch-stores-names-with-an-owner-stamp-so-enter-and-delete-by-name-never-match`                                                       |
| branch lifecycle hooks (3890)                                                                            | MISSING         | `ah-agent-branch-create-runs-no-branch-lifecycle-hooks`                                                                                          |
| `branch create --dry-run` with `--fs-snapshots` (3929)                                                   | DIFFERS         | `ah-agent-branch-create-dry-run-ignores-fs-snapshots`                                                                                            |
| `fs snapshot` fails when its provider is unusable (4107)                                                 | DIFFERS         | `ah-agent-fs-snapshot-exits-0-silently-when-the-provider-it-was-told-to-use-is-unusable`                                                         |
| `fs snapshot` notifies the recorder first (4088) against ah-agent-record.md:1718                         | CONTRADICTS     | `server-md-says-fs-snapshot-notifies-the-recorder-before-the-snapshot-and-fails-on-ipc-errors-but-ah-agent-record-md-says-after-and-best-effort` |

Already recorded or planned:

- **`--rest-host`/`--rest-port` precedence:** recorded in `issues/2026-11-03-test-daemons-share-the-default-rest-port-range-…`.
- **`--rest-tls-client-ca`:** planned, with its own issue.
- **SETPW-AREQ1–4:** proposed.
- **`follow-cloud-task` flags:** planned in `milestones/Cloud-Automation.status.md`.
- **`fs snapshots` and `fs branch bind/exec`:** AgentHarborFS M10.4.
- **Provisional commands:** get-task, get-setup-env, instructions, starting-cloud-task, network get-keys, relay, follow-remote-task, inject-into-parent.

OK: everything else in the sections above. That includes every `server start`
option, the activation commands, `status`/`footprint`/`set-password`/
`bootstrap-token`/`healthcheck`/`tls-internal`/`hub-select`/`show-launcher`,
mint-token, servers proxy, switch-os/fork/reply/evidence/issue, the
background commands, ask-user, REC-AREQ1 (128+N, first signal wins, four
named tests), models, `followers list/run`, `record`, show-sandbox-execution
and ask-expert.

UNSPECIFIED:

- **Activation:** env fallbacks for `--runtime-channel`/`--runtime-pin`.
- **`server start` environment:** an invalid `AH_REST_PORT` is silently ignored while an invalid `AH_REST_HOST` errors.
- **Network binding:** a non-loopback REST bind needs `AH_API_KEY` or `AH_JWT_SECRET`.
- **Startup job labels:** `server install` registers `com.agent-harbor.server` while `autostart` uses `com.agent-harbor.daemon`, so the two can leave two login jobs.
- **Hidden commands:** `ah agent enroll` still runs the old QUIC follower.
- **`notifications`:** without `--since` it skips events already delivered.
- **`agent start` defaults:** `--agent` defaults to codex.
- **`ah agent models`:** prefers an ACP probe over the catalog.

Not checked:

- **Runtime behaviour:** timing-line rate limits, TLS reload, recorder resize and Brotli, browser flows.
- **Other platforms:** the macOS and Windows paths.
- **Server-side handlers:** mint-token gating, proxy scopes, `message --await` routing.
- **Daemon side of the branch-name finding:** read through the client and the protocol only.

<!-- cspell:ignore HLTH -->
