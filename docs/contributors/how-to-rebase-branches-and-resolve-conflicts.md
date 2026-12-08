# How To Rebase Branches And Resolve Conflicts

<!-- cspell:ignore rerere oneline -->

This guide distills our house rules (see `AGENTS.md`) plus battle‑tested techniques for keeping rebases safe, fast, and correct. It is intentionally general—follow it for any branch you rebase.

## Preparation

- **Sync first and pick the base:** `git fetch origin`. The base is `origin/agents`, the mainline every branch lands on (`AGENTS.md`, "Landing on `agents`"), unless the branch was cut from another branch such as `origin/dev`; then use that branch wherever this guide writes `origin/agents`. A branch registered with the landing queue is never rebased (rule R1 there): merge the base into it instead and resolve conflicts as below. Check divergence with `git status -sb`.
- **Review history:** Skim `git log --oneline --decorate --graph` to understand what the branch adds and what the base recently changed.
- **See the whole branch diff:** Before touching conflicts, inspect everything that will be replayed:  
  `git diff "$(git merge-base HEAD origin/agents)"..HEAD --stat` for an overview, and `git diff "$(git merge-base HEAD origin/agents)"..HEAD` when you need full context. This keeps conflict decisions consistent with the branch’s intent.
- **Workspace hygiene:** Ensure your working tree is clean before starting (`git status`). If not, stash or commit with `--gpg-no-sign`.
- **Know policies:** Apply project rules—high code quality, defensive coding, thorough tests, no disabling lints, unique log files per test, and always prefer automated tests over ad‑hoc manual steps.

## Start the Rebase (agent-friendly)

- Prefer non-interactive commands to avoid getting stuck in editors:  
  `git rebase origin/agents` (simple replay) or  
  `git rebase --rebase-merges origin/agents` (preserve merges).
- Keep signing off: add `--gpg-no-sign` to any fixup commits if your setup signs by default.
- Need to drop or move a commit without an editor? Use non-interactive patterns:
  - **Drop one commit** (linear branch): `git rebase --onto <commit-to-drop>^ <commit-to-drop>` removes only that commit from the current branch; then rebase onto `origin/agents` as usual.
  - **Reorder/squash a few commits:** make a temporary branch and cherry-pick in the desired order:  
    `git switch -c tmp-reorder origin/agents && git cherry-pick <hash1> <hash2> ...` then fast‑forward your feature branch to `tmp-reorder`.

## Navigating Conflicts

- **Pause and read:** Let Git stop; inspect conflicts with `git status` and `git diff`.
- **Identify intent:** For each conflicted file, compare all sides:
  - `git show :1:path` (base)
  - `git show :2:path` (upstream)
  - `git show :3:path` (branch)  
    Understand _why_ each side changed—match design, tests, and specs, not just code shape.
- **Prefer upstream invariants:** Keep fixes from the base unless they contradict the branch’s feature; then reconcile by re‑applying the upstream fix on top of the branch logic.
- **Preserve integrations:** When new crates/packages were added on either side (e.g., new workspace members), ensure both membership and dependency entries are kept.
- **Documentation conflicts:** Merge narrative carefully—never drop status updates, links, or checklists added in upstream docs.
- **Resolve small conflicts quickly:** For simple additions, use `git checkout --theirs/--ours path` judiciously; but always re‑read the result.

## Validate Before Continuing

- After editing, run formatters/lints if quick (`just lint-rust`), then stage files: `git add ...`.
- Continue: `git rebase --continue`.
- If you made a mistake, use `git rebase --abort` and restart; do **not** reset hard over others’ work.

## Handling Large or Repeated Conflicts

- **Use rerere:** Enable once per repo (`git config rerere.enabled true`) so Git remembers identical resolutions.
- **Apply patches selectively:** Use `git checkout origin/agents -- path` to re‑import a known-good version, then re‑apply branch changes manually.

## Testing Checklist (per AGENTS.md)

- Use the project runners: `just test-rust`, `just lint-rust`; when debugging failures, narrow scope with `just test-rust-single <name>`.
- Ensure each test creates a unique log file and keeps success output minimal; on failure, surface log paths, not giant inline dumps.
- After tests and lints pass, run `prek run`.

## Finalize

- Verify `git status` is clean and branch points to the new base.
- **Re-sync the `platform` submodule:** a rebase or merge that moves the `platform` gitlink leaves the submodule checkout at the old commit, so `git status` keeps reporting `platform` as modified. In that state `cargo --locked` fails with "cannot update the lock file" (`ah-rest-server` depends by path on crates in `platform/`, so the clippy and milestone-lint hooks fail the same way), and the Reprobuild pre-push gate refuses the dirty tree. Run `git submodule update --init platform` before testing or pushing; `--reference <other checkout>/.git/modules/platform` skips the fetch when a sibling checkout already has the commit. The same applies after checking out a branch that pins a different `platform` commit. A push from such a checkout gets a warning from the `submodule-checkout-current` pre-push hook naming the command. Opting in to `submodule.recurse=true` makes rebase, pull, checkout and switch move the checkout themselves, but it also makes `git reset --hard` discard uncommitted edits in `platform`, and it needs `push.recurseSubmodules=no` written after it; the hook installer sets neither. The commands and the costs are in `docs/contributors/how-to-fix-pre-commit-issues.md` ("Opting in to `submodule.recurse`").
- If rebasing a shared branch, force-push with care: `git push --force-with-lease origin <branch>`.
- Document tricky resolutions in commit messages or a short note in related docs so future rebases go smoother.

## Troubleshooting Quick Reference

- Stuck mid-rebase: `git rebase --abort` to reset, or `git rebase --skip` to drop a faulty commit (only if intentional).
- Reused rebase directory warning: remove stale `.git/rebase-merge` only when sure no work will be lost.
- `platform` shows as modified right after the rebase, or `cargo --locked` says it cannot update the lock file: the submodule checkout is stale; see Finalize.
- Conflicted lockfiles: prefer regenerating with the project’s tooling, then re-stage; never hand-edit unless trivial.

Following this playbook keeps rebases reproducible, minimizes regressions, and respects the project’s quality bar.
