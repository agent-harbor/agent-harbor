# How to Fix Pre-commit Issues

This guide explains how to address common pre-commit hook failures, specifically focusing on cspell (spell checking) errors.

## How the git hooks are installed

The hooks are [prek](https://github.com/j178/prek) hooks configured in
`.pre-commit-config.yaml`, installed for the `pre-commit` and `pre-push`
stages. Entering the dev shell installs them (`nix/devshell.nix`), and
`just reinstall-pre-commit-hooks` reinstalls them; both run
`scripts/install-git-hooks.sh`.

Every hook is `language: system`: its tools (`python3`, `cargo`, `just`, ...)
come from the dev shell's PATH. A hook run outside the dev shell -- a terminal
without direnv, an IDE's git integration -- used to fail on the first missing
tool with prek's bare `No such file or directory (os error 2)`. The installer
therefore wraps each prek shim: outside the dev shell (`IN_NIX_SHELL` unset)
the hook re-executes itself once through `scripts/nix-env.sh`, marking the
re-entered run with `AH_GIT_HOOK_IN_DEV_SHELL=1` so it cannot recurse; inside
the dev shell it runs prek directly, as before. The first commit or push from
outside the shell pays for evaluating it (`nix develop`), and its banner is
printed with the hook output.

If the dev shell cannot be entered, the hook fails with
`could not enter the Agent Harbor dev shell` and the status of
`scripts/nix-env.sh`; fix `nix develop` in that checkout, or commit from inside
the shell. Do not bypass the hook with `--no-verify`.

On native Windows the hooks run prek directly on the PATH of the Reprobuild
environment, and when Reprobuild's hook dispatcher owns `pre-commit` the
installer only prepares prek's hook environments. A bare `prek install` replaces
the wrappers with prek's plain shims; the next dev-shell entry wraps them
again. `scripts/test_install_git_hooks.py` (`just test-git-hook-install`)
specifies the wrapper's behaviour.

If another hook manager has displaced the dispatcher (python `pre-commit
install` moves it to `pre-commit.legacy`), the installer puts it back on the
next dev-shell entry, prints `restored the Reprobuild dispatcher` or `kept the
Reprobuild dispatcher`, and chains prek as `pre-commit.repro-local`. Without
that, prek's own install would overwrite `.legacy` and every commit would fail
with pre-commit's "migration mode" error. When the installer instead says a hook
is not a pre-commit/prek shim, it has left that hook alone; run
`repro hooks ensure --vcs`. `nix build .#checks.<system>.git-hook-install-real-tools`
drives this with the real pre-commit and prek. python pre-commit's own
generated shim, found in a slot, is replaced by the wrapper rather than moved to
`.legacy`; a hand-written hook is never deleted, even one that resembles that
shim.

If entering the dev shell prints `THIS REPOSITORY'S GIT HOOKS ARE BYPASSED`,
`core.hooksPath` is set outside the repository (usually in your global git
config), so git runs that directory's hooks for every repository and none of
ours. The installer then installs nothing; the shell still opens. The message
names the setting and the command that removes it, for example
`git config --global --unset-all core.hooksPath`, or gives this repository its
own hooks directory with `git config --local core.hooksPath <path>`. In CI
(`GITHUB_ACTIONS` set) the same setting fails the install.

Installs from several worktrees at once take turns on a lock in the git
common directory (`ah-install-git-hooks.lock` with flock(1) and
`ah-install-git-hooks.lock.d`; the installer takes both). One that waits more
than 30 s (`AH_GIT_HOOKS_LOCK_TIMEOUT`) fails and names the process holding the
lock.

## Clippy: what each stage lints

| Stage                                         | Hook               | Lints                                                                    |
| --------------------------------------------- | ------------------ | ------------------------------------------------------------------------ |
| `pre-commit`                                  | `clippy`           | the packages the staged paths belong to, plus their reverse dependencies |
| `pre-push`, `manual`                          | `clippy-workspace` | the whole workspace, except a push or a retry that can skip (below)      |
| CI (`Run Lint` in `.github/workflows/ci.yml`) | `clippy-workspace` | the whole workspace                                                      |

Both hooks run the same entry, so they share every safeguard: the skip inside
a Nix package build, the command-trace shim stopgap (below), the macOS
exclusions and features when macFUSE is missing, `CARGO_INCREMENTAL=0`, the toolchain check
(`scripts/check-cargo-subcommand-toolchain.sh`), and
`cargo clippy --locked ... --tests --all-targets --all-features --no-deps -- -D warnings`
with `agent-client-protocol` excluded.

The entry runs cargo without Agent Harbor's command-trace shim preloaded, a
stopgap until the fleet pin carries the shim fixes 6b0c64351b and 27b83fd013.
Under the 0.6.16 shim, a child forked by a multithreaded cargo could block on
a shim mutex before it exec'd while holding the build directory lock, and
every later clippy on that target directory waited forever
(`issues/2026-11-04-a-commit-hook-hangs-on-a-cargo-chain-orphaned-by-a-killed-hook.org`).
When `LD_PRELOAD` (split on colons and spaces) or `DYLD_INSERT_LIBRARIES`
(split on colons) names the shim (`libah_command_trace_shim.{so,dylib}`,
`ah_command_trace_shim.{so,dylib}`, `ah-trace-shim.{so,dylib}`), the entry
re-runs itself through `env` with those entries removed and every other
library kept. Unsetting the variable in the entry's shell would not do it: a
shim loaded into that shell writes itself back into the environment of each
`execve` it makes. `env` is started with
`AH_CMDTRACE_DISABLE_AUTO_PROPAGATION=1`, which the copy of the shim it loads
reads at load time, so that copy does not carry itself into the command
either (on Linux its `execvp` passes through anyway; on macOS dyld interposes
the `execve` inside `execvp`). `verify-clippy-hook-preload`
(`scripts/test_clippy_hook_preload.py`) covers it.

The pre-commit selection (`scripts/hooks/clippy-scope.py`):

1. Each staged `.rs` file or package `Cargo.toml`, and each path the index
   deletes (prek passes no deletions, so the selector asks git), maps to the
   workspace member whose manifest directory contains it, the deepest one
   when members nest. Membership comes from
   `cargo metadata --no-deps --locked`.
2. A member that compiles a file of another package through a literal
   `#[path = "..."]` or `include!("...")` (also
   `include!(concat!(env!("CARGO_MANIFEST_DIR"), "..."))`) counts as touched
   when that file is, or, when the file declares out-of-line modules, when
   anything under its directory is. The tracked sources are read with
   `git grep --recurse-submodules`, and includes of included files are
   followed. This covers the test helpers several crates share by `#[path]`
   without depending on the crate that owns them.
3. Every member that depends on a selected one by path (normal, dev or build
   dependency, any target) is added, transitively.
4. A staged root `Cargo.lock` is compared with the one in `HEAD`, both read
   from git (`HEAD:Cargo.lock` and the index's `:Cargo.lock`). Every `[[package]]` entry the
   commit adds, removes, or changes in version, source, checksum, any other field or
   (resolved) dependencies counts as changed; a member's own version bump
   changes that member. The members whose dependency graph, as the lock
   records it in `HEAD` or in the index, contains a changed entry are
   selected, then step 3 adds their dependents. The lock's graph is the union
   over every target, feature and dependency kind (normal, build, dev), so it
   is never narrower than what one clippy run compiles. A lock whose packages
   did not change selects nothing by itself. The whole workspace is linted
   instead when `HEAD` has no commit or no `Cargo.lock`, the index deletes or
   does not change it, the working tree's `Cargo.lock` differs from the
   index's (a commit's stash dance makes them equal, so this happens only
   for runs outside a commit, such as `prek run --files Cargo.lock`), either
   side does not parse or names a dependency it does not define, the
   lock's `version` (or any other top-level table) changes, or a changed
   entry is reached by no member.
5. The whole workspace is linted instead when a staged path can change every
   crate's result: the root `Cargo.toml` (members, workspace dependencies,
   profiles and lints), `.cargo/config` or
   `.cargo/config.toml`, `clippy.toml` or `.clippy.toml`, `rust-toolchain` or
   `rust-toolchain.toml`, `scripts/rustc-workspace-wrapper.sh`, or the
   selector itself. A Rust source that no member owns, and that is not inside
   another Cargo package, also selects the whole workspace, because a member
   may compile it through `#[path]` or `include!`.
6. Nothing is linted for a source inside a crate that is not a workspace
   member (`PoC/`, `[workspace].exclude`), since no clippy run of this
   workspace lints it, nor for a change with no Rust input.

The `platform/` crates that are members of this workspace are selected like
any other member, but the outer repository stages the submodule as one gitlink,
never as `.rs` paths, so a commit here never selects them; the
whole-workspace runs (pre-push when the push changes a file a crate compiles, and CI) and
the platform repository's own hooks lint them. The
platform workspace's other members (`platform/Cargo.toml`) are linted by
`just lint-rust` and the platform repository, not by these hooks.

The hooks use the dev shell's `CARGO_TARGET_DIR` (one per checkout, see
`Cargo-Target-Disk-Policy.md`), never a temporary one, so successive commits
reuse each other's clippy artefacts. Cargo unifies dependency features across
the selected packages only, so a scoped run can need dependency builds with a
different feature set from the whole-workspace run; Cargo keeps both under
distinct hashes, and neither evicts the other.

If the selection cannot be computed (`cargo metadata` fails, for example
because a member's submodule is not checked out, or git cannot be read), the
hook fails; it never passes having linted nothing.

`verify-clippy-scope` (`scripts/test_clippy_scope.py`) tests the selection and
runs the real hook through prek in a throwaway repository: a lint in a touched
crate, or in a crate that depends on it, blocks the commit, and a lint in an
unrelated crate does not.

### Pre-push: what the push changes

The pre-push hook runs on every push (`always_run`, no `files` pattern) and
`scripts/hooks/clippy-push-gate.py` first reads what the push changes: the
difference between the remote tip prek reports for the ref (prek's
`PRE_COMMIT_FROM_REF`, the fork point for a new branch) and the pushed commit,
read as rule 2 below reads an incoming change.

- **Nothing a crate compiles: nothing.** When that selects nothing
  (`issues/`, most of `docs/` and `specs/`, a source in a non-member crate),
  the hook says the push
  `changes no file a workspace member compiles -> nothing to lint`, lints
  nothing and records no pass, since nothing was checked.
  The crate graph and the compile-time readers come from the checkout, so
  this reading is used only when the checkout's `.rs` files, `Cargo.toml`
  files and submodules are the pushed commit's (prek has stashed unstaged
  edits by then); a push of another branch goes on to the rules below. A
  `clippy.toml` counts for every member at or below its directory, and a
  path under a symlink's target also counts under the symlink's name.
- **Only non-Rust files a crate compiles: those crates.** When the push adds,
  changes or deletes no path the old `files` pattern matched (`.rs`,
  `Cargo.toml`, `Cargo.lock`, `.cargo/config*`, `clippy.toml`,
  `rust-toolchain*`, `scripts/rustc-workspace-wrapper.sh`,
  `scripts/hooks/clippy-scope.py`), only files a crate compiles (a build
  script's input such as `specs/config.schema.expected.json`, an
  `include_str!` fixture, any file inside a member's directory), the hook
  lints the crates that read them plus their reverse dependencies. A
  submodule bump, or a selection that covers every member, lints the whole
  workspace. This run checks part of the tree, so it is recorded as a pass
  only when the remote tip's tree is itself a recorded pass. It runs only
  after the rules below found no reusable pass, and like them only when the
  working tree is the pushed tree.
- **Anything else** goes on to the rules below, and a new tree lints the
  whole workspace.

The `files` pattern the hook used to have skipped every push of the second
kind, and also a push that only deleted a source, because prek passes a hook
no deleted path.

### Pre-push: a retry reuses the pass it lost the race with

On a busy branch another session often lands a push while the 30-minute
pre-push lint runs, the remote rejects ours, and the session merges or rebases
onto the new tip and pushes again. `scripts/hooks/clippy-push-gate.py` records
every passing pre-push lint and decides what the retry lints:

1. **Same tree, same inputs: nothing.** When the pushed tree already passed
   with the same lint inputs, the hook prints
   `tree ... already passed with these lint inputs` and lints nothing.
2. **Clean merge of a passed commit with the remote tip: what came in.** When
   `git merge-tree --write-tree <passed commit> <remote tip>` yields exactly
   the pushed tree (a merge or a rebase with no conflict resolution and no
   hand edits), the hook applies the pre-commit selection above to the
   difference between the passed tree and the pushed one (a submodule bump
   in it, such as `platform/`, selects the whole workspace, since the
   selection never sees the submodule's sources): the packages the
   incoming change touches plus their reverse dependencies, with every
   whole-workspace fallback (root `Cargo.toml`, `clippy.toml`,
   `rust-toolchain*`, a `Cargo.lock` change it cannot narrow, ...). That
   selection counts `.rs` and `Cargo.toml` paths only, so a changed non-Rust
   file also selects the package it lies in and every package that reads it
   at compile time: through a literal with a `..` step in a macro call or an
   attribute (`include_str!("../../x")`, `#[folder = "../../ah-lib/"]`),
   through a build script's literals (a build script that climbs out of its
   directory also matches a changed file by name), or through a tracked
   symlink. Those readers count for a changed `.rs` file too
   (`include_bytes!("../../other/src/x.rs")` from a package that does not
   depend on `other`). An incoming change that no package compiles (`issues/`, most of
   `docs/` and `specs/`) lints nothing. The remote tip is the one git reports
   for the ref being pushed to (prek's `PRE_COMMIT_FROM_REF`).
3. **Anything else: the whole workspace**, as before: a first push, a
   conflict resolved by hand, a pushed commit that is not `HEAD` or a working
   tree that differs from `HEAD` (the hook lints the working tree; an
   assume-unchanged or skip-worktree index entry counts as differing), a push
   that creates the branch (prek passes no remote tip), and a run outside
   `git push`. CI (`GITHUB_ACTIONS` set; the dev shell exports `CI=1` on every
   host) neither reads nor writes the cache.

A pass is recorded only after clippy succeeds, only when the working tree was
clean and is unchanged, and also for a narrowed run (2), whose tree then
counts as passed. The key holds every lint input that is not in the tree:
the platform; the hook entry's text and arguments; `FEATURES` and the excluded
packages; the resolved path and version output of `rustc`, `cargo`,
`cargo-clippy` and `clippy-driver`; the `CARGO_*`/`RUST*` environment (without
output paths, parallelism, logging, network settings and credentials); the
Nix store entries of `PATH`; the cargo configuration files above the checkout
and in `CARGO_HOME`; and the blobs of `scripts/hooks/clippy-push-gate.py`,
`scripts/check-cargo-subcommand-toolchain.sh` and `dev-bin/cargo`. A change to
any of them, in the pushed tree or in the incoming change, means no earlier
pass is reused.

The cache is `$(git rev-parse --git-common-dir)/ah-clippy-push-gate/`, shared
by the repository's worktrees (the checkout path is normalised out of the key),
one JSON file per pass, written atomically. A pass older than 14 days (by
the time the entry records) is not reused and is pruned, and at most 200
entries are kept, the oldest dropped first. An
entry that does not parse, whose digest or file name does not match its
content, or whose format or key differs is ignored, and so is an unreadable
directory: the result is a whole-workspace lint, never a skip. Deleting the
directory is always safe.

`verify-clippy-push-gate` (`scripts/test_clippy_push_gate.py`) pushes through
the real hook to a local bare remote and covers each rule: a push changing
only a file a crate includes, inside or outside the crate, lints only that
crate (its lint blocks, and a lint already in an unrelated crate is not
reached), and is recorded only when the remote tip's tree is a recorded pass;
a push that also changes a `.rs` file, or only removes a source another crate
includes, lints the whole workspace; a push of a document lints nothing and
records nothing; a retry of the same
tree skips; a clean rebase or merge onto an unrelated change lints only that
crate, and a lint it brings still blocks, also in a crate depending on ours
and in a non-Rust file a crate includes, inside or outside the crate, and
the removal of a source another crate includes breaks that crate; an
incoming file no crate compiles lints nothing; a pass over an assume-unchanged
file is not recorded; a conflict resolved by hand, an incoming `clippy.toml`, an incoming edit of the
hook entry, a changed `RUSTFLAGS` and a corrupted cache each lint the whole
workspace. The cache tests cover the 14-day expiry and the 200-entry cap.

## cspell (Spell Checking) Issues

### Problem

Pre-commit fails with output like:

```
cspell --no-progress --cache --config .cspell.json --exclude .obsidian/** "**/*.md"
crates/some-file.md:17:76 - Unknown word (tmuxinator)
...
CSpell: Files checked: 190, Issues found: 148 in 26 files.
```

### Solution

1. **Check for spelling errors in your staged changes**:

   ```bash
   prek run cspell
   ```

   This runs cspell only on files that are staged for commit (the files you've added with `git add`).

2. **Review the errors** - distinguish between:
   - **Legitimate spelling mistakes**: Fix the actual text
   - **Technical terms/library names**: Add to `.cspell.json` dictionary
   - **Code references**: Add acronyms, function names, etc.

3. **Add missing words to `.cspell.json`**:
   - Prefer `just allow-words newword anotherword` to add terms while keeping the list sorted (pass multiple words in one run; add `--dry-run` first if you want to preview the changes)
   - Alternatively, open `.cspell.json` (located in the repository root) and edit the `"words"` array directly, maintaining alphabetical order
   - Include technical terms, system constants, library names, and project-specific jargon

4. **Verify the fix**:

   ```bash
   prek run cspell
   ```

   Should show: `Issues found: 0 in 0 files`

5. **Commit the changes**:
   - Stage both the fixed files (if any text was corrected) and `.cspell.json`
   - Pre-commit should now pass

### Common Word Categories to Add

- **Technical terms**: `tmuxinator`, `envsubst`, `println`, `eprintln`
- **System constants**: `RTLD`, `EISDIR`, `ENOTDIR`, `sendmsg`, `recvmsg`
- **Code references**: `Lline`, `Ccolumn`, `behaviour`, `prioritisation`
- **Library/project names**: `Helicone`, `Multimodal`, `scanability`
- **External dependencies**: `termion`, `tuirs`, `textwrap`, `execv`

### Notes

- Words should be added in **alphabetical order** for maintainability
- Only add words that are genuinely correct for this codebase
- The `.cspell.json` file uses US English (`"language": "en-US"`)
- Vendor directories (like `vendor/codex/`) are external dependencies and their spelling issues are usually ignored
