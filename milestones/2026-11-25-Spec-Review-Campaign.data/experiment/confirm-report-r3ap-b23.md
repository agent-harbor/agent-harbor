<!-- cspell:disable -->

# Report: spec-review batch r3ap-b23 (agent-harbor\_\_platform)

Session confirm-r3ap-b23@spec-review, 2026-11-29. Clusters: agent-harbor notes, tests/native-linux-package-upgrade, Design-System WebUI s2, specs s2. No `file_first` finding came from specs s1 or s3.

## Counts

| Measure                                                  | Count                                                                                                        |
| -------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| Findings checked                                         | 10 (all of `file_first`, split over two independent checkers, 5 each)                                        |
| Held as written                                          | 0                                                                                                            |
| Held in part                                             | 4 (F1, F3, F7, F8)                                                                                           |
| Rejected (does not hold)                                 | 6 (F0, F2, F4, F5, F6, F9)                                                                                   |
| Already fixed or specified                               | 0 counted separately (F2, F6, F9 were rejected because the normative spec already settles them; see reasons) |
| Already planned / pending decision                       | 1 (F7)                                                                                                       |
| Duplicates                                               | 0                                                                                                            |
| Filed as provisional                                     | 0 (the bound was already exceeded: 11 provisional records before the batch)                                  |
| Filed `open` (demonstrated by comparison or a cheap run) | 2 (F1; F3 as `open (awaiting decision)`)                                                                     |
| Specs changed                                            | 1 commit (`3357e41d4f`, F3 part 2)                                                                           |
| Plans filed                                              | 0 (the spec change needs no plan, because the code already matches; see below)                               |
| Waiting in the ledger                                    | 1 (F8, `ledger-waiting.json`)                                                                                |

Precision: held (in full or in part) ÷ checked = 4/10 = **0.4**. Filed ÷ checked = 2/10 = **0.2**.

## Preflight

- Owner: every cited document is in `agent-harbor/agent-harbor` (INTERNAL, viewer ADMIN). Its tracker is its own `issues/` (org records, `ah lint`), branch `agents`, per `precedent/filing-report-ah-platform.md`. The private `agent-harbor-pm` (`latest` `2121109`) was searched too. Nothing was written to a public repository, and no record cites a private document.
- Clone: `work/ah`, blobless with full history (`is-shallow-repository` false) and the local reprobuild pool as an object alternate. Tip `1281895a2f`. `git diff --stat f75b7d7ab6 1281895a2f` over every cited file prints nothing, so the reviewer's snapshot equals the tip.
- Duplicate search: live `grep -ril` over `issues/` in both repositories, and `git log -i -S<term> --diff-filter=D -- issues/` (3343 commits) for 22 terms. There are no duplicates. The related resolved packaging records (2026-11-19 activation and payload records) concern other defects.
- Bound: 11 `provisional` records were already in agent-harbor `issues/`.

## Records and spec change (agent-harbor `agents`, pushed; tip `553997e998`)

| Finding   | Record (`issues/`)                                                                                                                                              | Status                                                        | Commit                          |
| --------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------- | ------------------------------- |
| F1        | `2026-11-29-the-nfpm-postinstall-copies-split-package-files-into-an-existing-version-without-staging-or-verification-so-a-truncated-copy-is-never-replaced.org` | open                                                          | `db0670dd61`                    |
| F3        | `2026-11-29-the-sessions-sidebar-keeps-showing-sessions-after-a-403-or-step-up-refusal-and-its-401-rule-disagrees-with-the-sign-in-gate.org`                    | open (awaiting decision: what a 403 or step-up refusal hides) | `9aafc2dedc`, note `553997e998` |
| F3 part 2 | spec `specs/WebUI-Task-Details-Page.md` TDP-AREQ12 _Design_: on a server that requires sign-in, a 401 now defers to WebUI-PRD WSIGN-AREQ1                       | spec change                                                   | `3357e41d4f`                    |

- **F1 demonstration.** I extracted `merge_missing_package_files` from `packaging/nfpm/scripts/postinstall.sh` and ran it in scratch against a 5-byte truncated `bin/codex` (source 34 bytes). It exited 0, added the missing file and kept the truncated one (`cmp: EOF on dst/bin/codex after byte 5`). The record compares that with `specs/Packaging.md` § Activation Procedure steps 1–3 (stage, verify, atomic rename) and with `validate_installed_version_dir`. A package manager killed mid-copy on a guest was not run; the record's Confirmation section plans that test.
- **F3 demonstration.** A `grep` comparison over TDP-AREQ12, PLB-AREQ4 and WebUI-PRD's Sign-in Gate and WSIGN-AREQ1, plus the view model's `forbidden` message ("Showing the last list."). The command and its output are in the record.
- **Gap record for `3357e41d4f`:** none is needed, because the code already matches. `createAuthAwareFetch` (`webui/app/src/lib/api.ts`) sends the viewer to sign-in on any 401 when the redirect is on, and `session-list-state-vm.ts` keeps its `unauthorized` stale state for servers where sign-in is not required. The F3 record names the commit. The file's status line ("Operator decisions of 2026-11-05, ☐ not yet implemented") was left untouched, and nothing says Approved.
- **Gate:** `repro check --mode pre-push` exited 2 in the standalone clone. It failed because the sibling checkout `reprobuild-llm-agent-packages` is missing, which has nothing to do with these commits. **No gate ran.** No hook is installed in the clone, and all four commits are docs-only (`issues/*.org` and one `specs/*.md` hunk), so `--no-verify` was not used or needed. `ah lint` passed on both records. Prettier is not installed, but the config uses the default `proseWrap: preserve`, so the edit is not rewrapped. No commit carries a trailer.

## Rejected, with reasons

- **F0** (T7.4 crash recovery). `notes/fuse_stress_plan.md` is a Nov 2025 working note. The milestone T7.4 (`milestones/AgentHarborFS/FUSE.status.md`) is, by design, a no-corruption restart test ("understanding that in-memory data may be lost"). Durable recovery is specified and tested separately (`AgentHarborFS-Persistence.md` Testing 1, "Survives a kill"). `scripts/test-fuse-stress.sh` now fails on partial or altered state.
- **F2** (capability approval as a release gate). `specs/Extensions.md` already makes approval the gate: enabling an Extra never creates a grant, and an ungranted part is `grant-blocked` and never loaded. The cited files are visual-review briefs.
- **F4** (per-handle write queues). The note is stale. `adapter.rs` `fn write` applies `self.core.write` before `reply.written`, and no queue exists.
- **F5** (`bin/ah` as the readiness condition). The stable launcher falls back, tool by tool, to the package-source payload. Same-version Depends put every component's files in the shared package source before core stages.
- **F6** (stale diff across a session switch). TDP-AREQ14 rebuilds per-session resources for each id and cancels the leaving page's requests. `ChangesSidebar.tsx` clears data on a scope change and drops late responses.
- **F9** (cleanup protection for direct launches). `specs/Packaging.md` counts every process executing or mapping a file under the version (`/proc/<pid>/exe`, `maps`) as a cleanup blocker. That is approved, not implemented (BPP-M2q), and the milestone plans the test (`l3_cleanup_refuses_a_version_a_running_process_executes`). The checker noted a narrower claim that was not made: interpreted payloads (a Node module tree) would escape an exe/maps probe.

## Held but not filed

- **F7** (the Manager wake bypasses the interim ambient rule). The quotes hold. The carve-out is a recorded pending decision: `Voice-Apps.md` "☐ Pending (D4, voice-apps question 3)", tracked in `milestones/2026-11-27-Voice-Apps.milestones.org`, which waits on question 3. Per the guide's "already planned" rule, it is not filed. **For question 3:** while D4 is pending, ambient input at the desktop Manager wake can reach a session that is waiting in the focused window. Read-back is no barrier, because `auto_submit` or the immediate closing phrases ("go ahead right away", with `override_phrases` defaulting to `true`) send the input without an OK. I did not edit the milestone, which voice-mgr owns.
- **F8** (passthrough writes after a snapshot). The gap is real. `AgentHarborFS-Persistence.md` § Copy-on-write model records it only as an "Open question". `FsCore::snapshot_create_inner` does nothing about open writable passthrough descriptors, and no milestone plans it. The note's copy-up TODO is stale, because eager upperization now happens at writable open. Demonstrating the gap needs a kernel passthrough run, and the provisional bound is full, so F8 is in `ledger-waiting.json` with its confirmation plan.

## Proposed amendments (not applied)

- **F1**, `specs/Packaging.md` § Activation Procedure and `AI-Tools-Upgrade-Test-Design.md` § Required Activation Behavior. Each split package's hook should either stage a complete, verified candidate and rename it, or write per-file temporaries plus a per-package completion marker carrying manifest hashes, so that a rerun replaces mismatched files. The test-design sentence would then read "correct existing files are left in place". I did not apply it because picking between the two shapes, and deciding what happens to a version that is already current, is the packaging owner's design call. The F1 record is the gap record.
- **F3 part 1** waits on the operator's decision: options (a), (b) and (c) are in the record.

## What only a live run or an operator decision can settle

- F3 part 1: whether a 403 or an unanswered step-up hides the sidebar and cached details (operator, record § Decision needed). The operator also accepts or reverts `3357e41d4f`, because an agent does not approve specs.
- F1: an interrupted package-manager configure on DEB/RPM/APK/Pacman guests (record § Confirmation).
- F7: D4 in voice-apps question 3.
- F8: a Linux ≥ 6.9 FUSE passthrough run on a HostFs backstore.
- Whether `repro check` passes these commits from a workspace checkout. It did not run here.

## Files

`checks.json` (10 verdicts with each checker's full answer), `ledger.md`, `ledger-waiting.json` (1), `friction-notes-r3ap-b23.md` (5 entries). The clones stay in `work/` (`ah`, `pm`), and the checker worktrees were removed.

STAGE F DONE
