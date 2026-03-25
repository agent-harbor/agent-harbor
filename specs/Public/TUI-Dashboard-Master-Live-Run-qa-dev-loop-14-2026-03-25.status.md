# TUI Dashboard Live Run `qa-dev-loop-14` 2026-03-25

Scope: attached live-dashboard verification against named instance `qa-dev-loop-14` on branch `live-qa-contract-probe`, keeping the dashboard running in place for end-to-end observation and screen recording.

Primary attached-run summary:

- output directory: `/tmp/ah-dashboard-qa-20260325-075354/`
- summary: `PASS=90`, `FAIL=0`, `SKIP=6`, `Total runs=96`

Exact attached runner command:

```bash
./scripts/qa-dashboard-live.sh \
  --attach-name qa-dev-loop-14 \
  --agent both \
  --iterations 1 \
  --skip-build \
  --skip-scenario DS-065 \
  --skip-scenario DS-109 \
  --skip-scenario DS-140 \
  --skip-scenario DS-147 \
  --skip-scenario DS-148 \
  --skip-scenario DS-149 \
  --skip-scenario DS-247
```

## Scope Note

This pass intentionally did not exit the dashboard. Scenarios that require quitting the dashboard remained skipped. The attached runner exercised the stable automated live set first, then manual live probing continued on the same running dashboard to cover selectors, settings, arena mode, task info, branch creation, and keyboard help behavior that were not yet fully covered by the runner.

## Attached Live Result

- `PASS=90`
- `FAIL=0`
- `SKIP=6`

Runner-level skips in this pass:

- `DS-022` skipped in both provider runs because attached named dashboards retain persisted agent selection, so the fresh-user default-selection contract is not verifiable in this mode.
- `DS-065` skipped by request.
- `DS-109` skipped by request.

Requested explicit skips outside the current attached-run section set remained unevaluated in this pass:

- `DS-140`
- `DS-147`
- `DS-148`
- `DS-149`
- `DS-247`

## Manual Live Follow-Up

After the attached runner completed, the same live dashboard remained open and was manually exercised for additional master-list behavior:

- branch selector and create-branch flow
- advanced launch options and settings navigation
- task info modal
- arena launch, open, and winner selection
- keyboard help shortcut path

Two product bugs were reproduced live during this follow-up:

1. Help shortcut path opened task search instead of keyboard help.
   - Reproduced by sending `Shift+/` or `Ctrl+/` while focused on the dashboard.
   - Observed result: `task_search` opened instead of a help dialog.
   - Master-list impact: `DS-249`.

2. Branch creation lost the loaded base-branch list when opened from branch selector.
   - Reproduced by opening branch selector and then triggering `Ctrl+N`.
   - Observed result: create-branch dialog showed `Base Branch (0 available)` and `No branches available` even though the selector already had live branch data.
   - Master-list impact: `DS-264`.

## Fixes Landed After The Live Run

- Added a dedicated shortcut-help modal in the primary dashboard view-model path, with automation-visible modal kind `shortcut_help`.
- Routed `?`, `Shift+/`, and `Ctrl+/` to shortcut help instead of task search, while preserving the existing task-search path for its own shortcuts.
- Added read-only help rendering and modal navigation support.
- Preserved branch-selector branch data when opening create-branch so the branch creation dialog can reuse already-loaded branches even when `available_branches` is empty at modal-open time.

## Automated Verification For These Fixes

- `just test-rust-single question_mark_opens_shortcut_help_instead_of_task_search`
- `just test-rust-single shift_slash_opens_shortcut_help_instead_of_task_search`
- `just test-rust-single ctrl_slash_opens_shortcut_help_from_textarea_focus`
- `just test-rust-single test_branch_creation_uses_loaded_branch_selector_items_when_available_branches_are_empty`
- `just lint-rust`
- `prek run`

## Current Live State

The currently running `qa-dev-loop-14` dashboard still reflects the pre-rebuild behavior from the observed session. A rebuild/restart is required before the help-dialog and create-branch fixes can be reverified live on the dashboard.
