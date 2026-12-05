<!-- cspell:disable -->

# Gap-record fixes for three spec commits (2026-11-29)

No spec was edited. Every record was landed by a fast-forward push to `latest` in its spec or pm repository, with a path-limited commit and no trailers. The work was done in fresh clones, at reprobuild-pm `cf17228b`, metacraft-pm `f297bef`, metacraft-dev-guidelines `82dce5b`, reprobuild `agents` `6944f8080` / `dev` `fc789981f`, and nim-stackable-hooks `stable` `74ee521` / `dev` `d715806`.

The pre-commit hooks were not installed in these fresh clones, so no hook ran and `--no-verify` was not used. In its place I ran the checks those hooks configure on the changed files. reprobuild-pm: `markdownlint-cli2` (0 errors), `typos` (clean) and `just shell_hook_prompt_check_gap_is_stated` (OK). metacraft-pm: `markdownlint-cli2 --no-globs` (0 errors) and `typos` (clean). No `repro check` was needed, because nothing was committed to a product repository.

## 1. reprobuild-pm `cdf5c5a5` (Config-Architecture §6.2 item 3; rbx-b5 finding 3)

Result: **the code conforms. No implementation change is owed.** The evidence is a dated section, "Code against the corrected §6.2 item 3, 2026-11-29", appended to the record that owns the change:

- `reprobuild-pm/issues/2026-11-29-the-installer-prd-promises-a-filesystem-change-by-re-applying-system-nim-and-no-specified-operation-can-make-it.md`, commit **`fc27c937`**.
- Evidence at reprobuild `agents` `6944f8080`:
  - `InstallerState::install` runs `repro disk apply --confirm` once, in Phase 2, before `repro infra install-root`.
  - Outside the library and its tests, only `repro_cli_support/disk` (the `repro disk` command) and `infra_install_root` import `disk_tools` / `disk_apply`. `infra_install_root` never calls `applyDiskLayout`.
  - `libs/repro_infra/src` and `runInfraApply` have no disk-layout code. `dev` gives the same result.
  - All of this comes from reading and `git grep`. Nothing was run.
- Noted, not filed: the older clause "captures the resulting UUIDs into `hardware.nim`" is not implemented. It is already recorded as decision A of `issues/2026-11-16-the-installer-discards-its-hardware-probe-...md`, which the entry links to.

## 2. metacraft-dev-guidelines `c9fb7a5` (Full Log Preservation; mdg-b2 F09)

The spec commit is in metacraft-dev-guidelines, and its closed record was in metacraft-pm. Two cross-referenced records were filed, each in the pm repository that governs its half (`repos/nim-stackable-hooks.md`: "Governed by reprobuild-pm"):

- **nim-stackable-hooks `stable`**: `reprobuild-pm/issues/2026-11-29-nim-stackable-hooks-stable-still-pipes-its-ci-steps-into-tee-without-pipefail.md`, commit **`88858af1`**, status open.
  - Measured: the "Run lint", "Run build" and "Run tests" steps pipe into `tee` with no `shell:` and no `defaults:`. A bash probe shows that `bash -e` returns exit 0 where `-eo pipefail` returns 1.
  - `dev` has carried the fix since `ed4ad3d` (2026-08-16).
  - `stable` has **diverged**: it holds `4a2e65b` and `74ee521`, which `dev` lacks, and `dev` is 190 commits ahead. So the fix is the branching policy's reconcile step (merge `stable` into `dev`) followed by a `dev` → `stable` promotion. A plain promotion will not do.
- **Unsearched branches**: `metacraft-pm/issues/2026-11-29-the-full-log-preservation-conformance-search-skipped-every-non-default-branch.md`, commit **`26b23de`**, status provisional. It records that the org code search covered default branches only, so `dev`, `agents` and release branches were never checked. It also gives the scan that would confirm or close the record.

## 3. reprobuild-pm `b1225a1a` (direnv comparison; r2rb-b1 F9)

Result: **`repro shell hook` conforms to the comparison and to Shell-Direnv-Hook.md §"`repro shell hook <shell>`".** The one divergence from the spec is the root short-circuit, which was already recorded. A dated section, "Re-check, 2026-11-29 (direnv comparison)", was appended to that record:

- `reprobuild-pm/issues/2026-11-16-the-shell-hook-skips-the-prompt-key-check-inside-an-active-project.md`, commit **`a323049f`**.
- Measured with the installed `repro 0.2.35`:
  - All five shells emit a hook with exit 0, and `tcsh` gives exit 2 with a usage message.
  - bash installs `__repro_shell_hook` in `PROMPT_COMMAND`, and the hook calls `dev-env export` / `dev-env deactivate`.
  - `dev-env export`, `allow` and `deny` exist.
  - A counting probe shows that a prompt inside an already-active root spawns no `repro`, which is the recorded gap.
  - The same template guard is still present at `agents` `6944f8080` (by reading).
- The record's status stays provisional. The probe is not the confirmation test that the record specifies.
