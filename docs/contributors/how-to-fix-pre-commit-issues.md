# How to Fix Pre-commit Issues

This guide explains how to address common pre-commit hook failures, specifically focusing on cspell (spell checking) errors.

## How the git hooks are installed

The hooks are [prek](https://github.com/j178/prek) hooks configured in
`.pre-commit-config.yaml`, installed for the events in its
`default_install_hook_types` (`pre-commit` and `pre-push`). Install them with
`just reinstall-pre-commit-hooks`, which runs `scripts/install-git-hooks.sh`.
Entering the dev shell only **reports** on them (`scripts/install-git-hooks.sh
--report`, from `nix/devshell.nix`): it says what an install would change and
writes nothing, so a fresh clone runs no hooks until you install them once.
`specs/Repository-Git-Hooks.md` specifies all of this.

Several tools install hooks into the same `.git/hooks` (Reprobuild's workspace
hooks are the main other one), so each writes only its own **facet**:

- `.git/hooks/<event>` is the shared, owner-neutral facet-dispatcher
  (vendored as `scripts/hooks/facet-dispatcher-v1.sh` and checked against its
  listed sha256). It runs every `.git/hooks/<event>.d/NN-<owner>` in name
  order; a `pre-*` event stops at the first failure.
- `.git/hooks/<event>.d/50-agent-harbor` is Agent Harbor's facet: prek's hook
  for the event. Its header names the configuration it runs and the work tree
  it was installed for.
- In a repository with linked worktrees, which all share `.git/hooks`, the
  facet is instead Agent Harbor's **pinned launcher**
  (`scripts/hooks/agent-harbor-prek-v2.sh`, filled in by the installer): the
  same file for every worktree. It runs the committing worktree's own
  `.pre-commit-config.yaml` with a prek pinned by store path, from the row for
  your system in `hook-launchers/agent-harbor-prek-v2.closures`, and it never
  enters the dev shell. Before writing it, the installer keeps a copy of those
  rows and a garbage-collection root for that prek under
  `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/` (`hook-launchers/` and
  `gcroots/`), fetching the prek from a substituter if it is not on this
  machine. Delete neither: without the root, garbage collection removes the
  prek, and every commit is then refused until you install again.
- A hook of your own that was in the slot is moved, unchanged, to
  `<event>.d/80-local` (`81-local` and so on for the next; `.disabled-80-local`
  if its execute bit was clear, which nothing runs) and keeps running.

Every hook is `language: system`: its tools (`python3`, `cargo`, `just`, ...)
come from the dev shell's PATH. Outside the dev shell (`IN_NIX_SHELL` unset;
a terminal without direnv, an IDE's git integration) the facet re-executes
itself once through the work tree's `scripts/nix-env.sh`, marking the re-entered
run with `AH_GIT_HOOK_IN_DEV_SHELL=1` so it cannot recurse; inside the dev shell
it runs prek directly. On that path `scripts/nix-env.sh` passes no
`--accept-flake-config`, so nix skips the flake's own settings that you do not
trust (it prints a warning). If the shell cannot be entered, the hook fails with
`could not enter the Agent Harbor dev shell` and the status of
`scripts/nix-env.sh`; fix `nix develop` in that checkout, or commit from inside
the shell. Do not bypass the hook with `--no-verify`.

What the installer and the report print, and what to do:

- **`refused: core.hooksPath is set in the global ... configuration`** (or
  `system`, `worktree`, `command`): git runs that directory's hooks for this
  repository and none of its own. Nothing is written, and the recipe no longer
  unsets the setting for you. Remove it as the message says (for example
  `git config --global --unset-all core.hooksPath`, or at its home-manager or
  NixOS source when the file is generated), then install again. A
  `core.hooksPath` in the repository's own config is honoured only when it
  names a directory inside the git directory; one inside the work tree
  (tracked content) or elsewhere is refused.
- **`wrote the pinned launcher as <event>.d/50-agent-harbor`**: the
  repository has linked worktrees, and each commit or push in any of them now
  runs that worktree's own checks. They take their tools from where you run
  git: inside the dev shell they have them; outside it a check fails with
  `the check <id> could not start: its tool <tool> is not on PATH`, and the
  launcher prints the command that runs your commit or push again with the dev
  shell's tools. Copy it and put the arguments you gave git in place of the
  dots; do not bypass the hook with `--no-verify`.
- **`no pinned launcher for this shared hooks directory (...): <reason>`**,
  followed
  by **`left as it is: the hooks directory is shared by several checkouts`**:
  the launcher could not be written, so whatever `50-agent-harbor` was in
  `.git/hooks` stays. The reasons, and what to do:
  - `... is not a configuration path the launcher template ... lists`: the
    launcher runs only `.pre-commit-config.yaml`; install without `--config`.
  - `this host has no Nix store`: no `nix-store` on PATH or no `/nix/store`
    (native Windows). There is no launcher for such a host yet.
  - `the closure rows list no row for <system>`, or
    `the closure rows are not committed`: this checkout's
    `hook-launchers/agent-harbor-prek-v2.closures` names no prek for your
    system at `HEAD`. Update the checkout.
  - `FAIL: ... were rejected (above)`, after the reader's own line naming the
    bad line and saying `rejecting the file`; or
    `FAIL: ... is not that of the launcher it names`: the committed rows are
    malformed. Fix them on the branch.
  - `FAIL: ... cannot fetch or root the pinned prek <path>`: no substituter
    gave nix that store path (the message has nix's reason: no substituter
    holds it, an untrusted signature, the network). Fix that and install again.
  - `FAIL: ... have diverged`: your copy of the rows and this checkout's rows
    each hold a row the other lacks (two branches each added one). The copy is
    kept; merge the two branches' rows and install from the result. (When the
    copy also holds this checkout's row for your system, the launcher is still
    written and only the `FAIL` line is printed.)

  With no launcher written, a `50-agent-harbor` an install wrote before the
  worktrees existed still names one work tree. A commit or push in another
  worktree is then **refused**, naming both work trees: run
  `scripts/install-git-hooks.sh` in the work tree the message names (the main
  checkout; for a worktree of a submodule, its parent checkout), with an
  up-to-date branch checked out there. Don't run it in the
  refused worktree: an older branch there has an older installer. It writes
  the launcher, or says why it cannot. (A main
  checkout that was moved, renamed or copied is not a linked worktree: its
  commits and pushes are refused, naming the old and new path, until you run
  `scripts/install-git-hooks.sh` in it.)

- **An install from an older branch** leaves your copy of the rows as it is
  when it already holds every row of that branch, and writes the launcher
  from the copy's newest row for your system, so a launcher a newer branch
  wrote stays as it is.
- **An install whose configuration installs fewer events** removes no
  launcher from a shared `.git/hooks`: other worktrees' configurations may
  still use them.
- **`<event>.repro-local is not an event this dispatcher serves`**, and git
  refuses every commit or push: `repro hooks ensure` moved an older
  facet-dispatcher (revision 3) behind Reprobuild's. Run
  `scripts/install-git-hooks.sh`, which replaces it there with the current
  revision. In a checkout too old to do that, run
  `repro hooks uninstall --vcs .` and then `scripts/install-git-hooks.sh`.
  Moving the file back by hand does not last: Reprobuild's hooks move it again.
- **`left as it is: Reprobuild's earlier dispatcher (K1) holds the slot`**:
  Reprobuild's installer converts that slot (`repro hooks ensure`), after which
  the next install writes the facet and turns the wrapper Agent Harbor left at
  `<event>.repro-local` into a stub, so the checks still run once.
- **`left as it is: prek's generated shim holds the slot ...`** (or python
  pre-commit's): a bare `prek install` (or `pre-commit install`) took the slot.
  When the dispatcher sits at `<event>.legacy` behind it, every check runs
  twice; move `.git/hooks/<event>.legacy` back over `.git/hooks/<event>` to end
  that. Converting another framework's shim is held for a decision, so the
  installer does not do it for you.
- **`WARNING: the slot carried the facet-dispatcher's marker`** (but no listed
  sha256): the slot was moved to `<event>.d/.unlisted-dispatcher` (never run)
  and the canonical dispatcher written. The report fails until you look at that
  file and delete it.
- **`the facet-dispatcher in the slot was not executable`**: git skips a hook
  file without its execute bit, and with it every facet. An install makes it
  executable again (its contents are checked first); the report only names
  it.
- **`FAIL: ... .agent-harbor-v0 does not match K5`**: an earlier migration kept
  Agent Harbor's old wrapper there behind a bridge, and it has changed since.
  Restore it, or remove it together with `<event>.d/50-agent-harbor`.

The installer removes nothing but its own: its facet (or pinned launcher) for
an event the configuration no longer installs, its earlier wrapper once its facet runs
instead, and leftovers of earlier installers (`<hook>.ah-wrap.*` temporaries
over an hour old, `.ah-install.<pid>.*` scratch directories, the old
`ah-install-git-hooks.lock` and `.lock.d`). It never writes, renames or removes
another owner's facet or file, and it never removes a garbage-collection root,
its own included. Installs take turns on the shared lock
`.git/hooks/.facets.lock`; one that waits more than 60 s
(`AH_GIT_HOOKS_LOCK_TIMEOUT`) fails and names the holder, and a lock left by a
process that no longer runs is taken over.

An install that was killed halfway leaves `.git/hooks/.facets.journal`. Until it
is finished, an event whose slot already holds the current dispatcher refuses
its commit or push. Run
`scripts/install-git-hooks.sh` again: it finishes the interrupted install
first. When it says that a file is in neither recorded state, somebody changed
that file since. Keep a copy of the change, then put the old or the new content
back: the new one is in the folder `.git/hooks.facet-stage.*` the message names,
and the journal lists every file with its old and new sha256. An install also stops, and names the file, when a
file in `.git/hooks` cannot be read. When the journal belongs to another tool, run the
command it names.

The `platform` submodule has its own `.pre-commit-config.yaml` and its own
hooks directory; the installer (and the report) runs there too, and its facet
enters the parent checkout's dev shell.

The installer does not set `submodule.recurse` or `push.recurseSubmodules`.
`submodule.recurse=true` is an opt-in, described with its costs under
"Opting in to `submodule.recurse`" below.

The pre-push clippy gate (`scripts/hooks/clippy-push-gate.py`) finds the
repository's shared git directory with
`git rev-parse --path-format=absolute --git-common-dir`, and `--path-format`
first appeared in git 2.31; the `submodule.recurse` opt-in below uses it too. On
Linux and macOS the dev shell puts a recent git first on PATH, so this matters
for a git used outside it and on native Windows, where the hooks run prek
directly with Git for Windows. Check with `git --version`.

`scripts/test_install_git_hooks.py` (`just test-git-hook-install`) tests the
installer, and `nix build .#checks.<system>.git-hook-install-real-tools` runs
its real-prek and real-pre-commit classes.

## Clippy: what each stage lints

| Stage                                         | Hook               | Lints                                                                    |
| --------------------------------------------- | ------------------ | ------------------------------------------------------------------------ |
| `pre-commit`                                  | `clippy`           | the packages the staged paths belong to, plus their reverse dependencies |
| `pre-push`, `manual`                          | `clippy-workspace` | the whole workspace, except a push or a retry that can skip (below)      |
| CI (`Run Lint` in `.github/workflows/ci.yml`) | `clippy-workspace` | the whole workspace                                                      |

Both hooks run the same entry, so they share every safeguard: the skip inside
a Nix package build, the command-trace shim stopgap (below), the macOS
exclusions and features when macFUSE is missing, `CARGO_INCREMENTAL=0`, the toolchain check
(`scripts/check-cargo-subcommand-toolchain.sh`), the dep-info workaround
(below), and
`cargo clippy --locked ... --tests --all-targets --all-features --no-deps -- -D warnings`
with `agent-client-protocol` excluded.

The clippy arguments (`--no-deps` and `-D warnings`) are defined once, in
`scripts/hooks/clippy-lint-args.sh`, which the entry sources. The same file
derives a workaround from them for toolchain 1.94.1 (e408947bf): under
`--no-deps` it records the clippy arguments in the dep-info of a workspace
path dependency that is not the primary package under a variable name other
than `CLIPPY_ARGS`, so cargo re-checked that crate and every crate above it on
every run, even on a warm target directory. The name is whatever string that
crate's compilation interned at the index of clippy's `CLIPPY_ARGS` symbol, so
it differs by platform and crate: `linux` or `macos` for most crates, `64`,
`32`, `128`, `gnu`, `little` or a feature name (`neovim`, `copilot-cli`) for
others
(`issues/2026-12-15-clippy-records-clippy-args-under-names-other-than-linux-so-the-depinfo-workaround-misses-some-crates.org`).
Before its `cargo clippy`, the entry reads those names from the dep-info files
in the target directory (`clippy_depinfo_workaround_env`) and sets each one to
the recorded value for that one command only, as an `env` prefix; none is
exported. A crate checked for the first time is checked anyway, and from the
next run on its name is set. Names that could change what the build does (an
upper-case or proxy variable, one the environment already sets, or one a
crate's dep-info or a build script's `rerun-if-env-changed` shows it reads)
are not set; the entry prints them, and their crates are re-checked every
run. A
`cargo clippy --no-deps` you start by hand still has the bug unless you set the
names the same way.

The `clippy-depinfo-workaround-check` hook runs when the toolchain pin or the
workaround changes. It runs clippy twice, with the hook's arguments and the
workaround, on a three-crate probe workspace in a temporary directory, whose
two non-primary crates record different names, and never fails; it prints a
`WARNING` when the toolchain records `CLIPPY_ARGS` for the non-primary crates
(remove the workaround) or when the second run still re-checks crates (the
workaround no longer matches). `just test-clippy-depinfo-workaround`
(`verify-clippy-depinfo-workaround`) tests it.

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
(`scripts/test_clippy_hook_preload.py`) covers it with stand-in libraries;
with `AH_TEST_REAL_CMDTRACE_SHIM` set to an installed shim library (used from
its path, e.g. `$(dirname $(readlink -f $(command -v ah)))/../lib/libah_command_trace_shim.dylib`),
it also runs the entry under the real shim, after checking that the shim
does carry itself across an `exec` that removed it.

On macOS, SIP matters in two ways. With SIP on, dyld is documented to remove
`DYLD_*` from the environment of a SIP-protected binary (`/bin/sh`,
`/bin/bash`, `/usr/bin/env`), so anything started through one would have no
shim, nor any other inserted library, whatever the entry does; the tests have
not been run on such a host. The stopgap is needed either way, because the dev
shell's `bash` and `env` are Nix binaries that `DYLD_*` reaches. The entry
passes the kept libraries to `env` as an assignment, which `env` sets in its
command's environment itself, so by that rule they would survive even a
`/usr/bin/env`; other `DYLD_*` variables would not. With SIP off (as on a host
booted with `amfi_get_out_of_my_way=1`, where the tests did run), dyld instead
aborts an arm64e system binary asked to insert an arm64-only library. The 0.6.16 shim leaves itself
out of such an `execve`, but another arm64 library in `DYLD_INSERT_LIBRARIES`
makes `scripts/check-cargo-subcommand-toolchain.sh` (`#!/usr/bin/env bash`)
abort, with or without the stopgap.

The pre-commit selection (`scripts/hooks/clippy-scope.py`):

1. Each staged `.rs` file or package `Cargo.toml`, added, changed or
   deleted, maps to the workspace member whose manifest directory contains
   it, the deepest one when members nest. The selector reads the staged
   paths from git (`--staged`) rather than from prek, which passes no
   deletions and, under the configuration's top-level `exclude: ^vendor/`,
   no vendored path to any hook; so the hook runs on every commit
   (`always_run`), and a commit with no Rust input stops after one
   `git diff`, before `cargo metadata`. Membership comes from
   `cargo metadata --no-deps --locked`.
2. A member that compiles a file of another package through a literal
   `#[path = "..."]` or `include!("...")` (also
   `include!(concat!(env!("CARGO_MANIFEST_DIR"), "..."))`) counts as touched
   when that file is, or, when the file declares out-of-line modules, when
   anything under its directory is. The tracked sources are read with
   `git grep --recurse-submodules`, and includes of included files are
   followed. This covers the test helpers several crates share by `#[path]`
   without depending on the crate that owns them.
3. Every member that depends on a selected one by path as a normal or build
   dependency (any target) is added, transitively, and then every member
   that has one of those as a dev-dependency. A dev-dependency ends the
   chain: only the member's tests, examples and benches compile it, so the
   library its own dependents compile is unchanged. Following dev edges on
   tied the core crates into one cycle, and a change to any of them (ah-cli,
   ah-agents, ah-rest-server, ah-tui, ...) selected the same 106 of 279
   members (issue #688).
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
6. A source inside a crate that is not a workspace member (`vendor/`,
   `third_party/`, `PoC/`, `[workspace].exclude`) is never linted itself, but
   it selects every member that compiles against it, then step 3 adds their
   dependents. Members reach such a crate by path, through a `[patch]` (as
   `vendor/agent-client-protocol-schema` is patched in), through another
   non-member, or through a registry or git crate the patch redirects
   (`agent-client-protocol`), so the selector looks the crate up by its
   manifest's name and version among the working tree's `Cargo.lock` entries
   that have no `source` (how Cargo locks a path package), and takes the
   members whose locked graph reaches it. A change to that manifest itself
   matches by name alone, so a version bump the lock does not follow yet
   still selects those members, and their `--locked` run refuses the stale
   lock. A crate no member compiles is not in
   the lock and selects nothing. The whole workspace is linted instead when the
   crate's `Cargo.toml` or the lock cannot be read or parsed. Both clippy
   hooks run on every commit or push and read the change from git, so the
   top-level `exclude: ^vendor/` does not hide such a change; at pre-push a
   change reaching no member is a push that lints nothing.
7. A selection that reaches half the members clippy lints or more (members minus
   the `--exclude`d packages, which neither run lints) lints the whole
   workspace instead. Cargo unifies features over the selected packages only,
   so a narrow run that large rebuilds dependencies with feature sets the
   whole-workspace run does not share, and took longer than the whole
   workspace (769 s against 719 s, warm).
8. Nothing is linted for a change with no Rust input.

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
runs the real hooks through prek in a throwaway repository: a lint in a touched
crate, in a crate that depends on it, or in a crate compiling a changed vendored
path dependency blocks the commit, a lint in an unrelated crate does not, a
selection of half the members lints them all, and the pre-push hook runs on a
vendored change.

### Pre-push: a registered branch is not linted

A push of a branch registered with the landing queue lints nothing:

```
clippy-push-gate: refs/heads/<branch> is registered with the landing queue, which lints the merged batch in its own push to agents -> nothing to lint, not recorded
```

The queue merges the branch into `agents` and lints the merged tree with this
same hook, as its own push to `agents`, so the whole-workspace lint runs once,
where the work lands. A session pushing its registered branch runs only the
pre-commit stage's changed-file checks and the other pre-push hooks. The hook
reads the registration from the workspace's record-store checkout
(`.repro/records/landing/agent-harbor/branches/`). Every other push is linted
as described below, both a direct push to `agents` and a push of an
unregistered branch, and so is any push when the store cannot be read. See
"Landing on `agents`" in `AGENTS.md` and `scripts/land_queue.py`.

### Pre-push: what the push changes

The pre-push hook runs on every push (`always_run`, no `files` pattern). For a
push to `agents`, `scripts/hooks/clippy-push-gate.py` first reads what the
push changes: the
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
- **Files a crate compiles: the whole workspace.** A push that reaches a
  crate, through a Rust path or through a file a crate compiles (a build
  script's input such as `specs/config.schema.expected.json`, an
  `include_str!` fixture, any file inside a member's directory), goes on to
  the rules below, which lint the whole workspace for a new tree. The hook
  names the crates it reaches,
  `the push reaches <N> package(s): <names> -> whole workspace`. It does not
  lint those alone, for the reason under rule 2 below.
- **The hook itself: the whole workspace.** `.pre-commit-config.yaml` (the
  entry, its arguments, features and excluded crates) and the scripts the
  entry runs (`scripts/hooks/clippy-push-gate.py`,
  `scripts/hooks/clippy-scope.py`, `scripts/hooks/clippy-lint-args.sh`,
  `scripts/check-cargo-subcommand-toolchain.sh` and `dev-bin/cargo`, which
  the dev shell puts first on `PATH`) decide what
  clippy checks, but no crate compiles them. A push that changes any of them
  says
  `<path>: the clippy hook's configuration or a script it runs -> whole workspace`
  and goes on to the rules below, which lint the whole workspace for a new
  tree; so does an incoming change to one of them (rule 2).
  `scripts/test_clippy_push_gate.py` derives the list from the entry and fails
  when the entry starts running a file the gate does not know.
- **Anything else** goes on to the rules below, and a new tree lints the
  whole workspace.

The `files` pattern the hook used to have skipped every push that changed only
non-Rust files a crate compiles, and also a push that only deleted a source, because prek passes a hook
no deleted path.

Reading what the push changes needs `cargo metadata`. When that fails, the
hook lints the whole workspace, unrecorded, and clippy then fails with the
same cargo error. Before it, the hook prints what to do. In a checkout
without the `platform` submodule, every push, even a docs-only one, fails
this way, and the hook says:

```text
clippy-push-gate: `cargo metadata` failed, so what the push reaches is unknown -> whole workspace, not recorded
clippy-push-gate: initialise the platform submodule: git submodule update --init platform
```

A clone made solely in order to push, because your main checkout cannot, needs
this step and two others; [how-to-land-from-a-separate-clone.md](how-to-land-from-a-separate-clone.md)
lists them in order.

A submodule is named when cargo's error quotes a missing path inside it and
the submodule is not checked out at the commit the superproject records (its
directory is empty, or holds another commit). Any other failure, including a
path missing from a submodule checked out as recorded, shows cargo's first
error line instead, as
`clippy-push-gate: cargo metadata failed: error: ...`. The pre-commit
`clippy` hook prints the same line (prefixed `clippy-scope:`) under cargo's
full error.

### Pre-push: a submodule left at the old pin

`git rebase` and `git pull --rebase` move a submodule's gitlink but not its
checkout unless `submodule.recurse` is set (an opt-in, below). A
rebase onto a commit that moves the `platform` pin then leaves `git status`
showing `platform` as modified, and the pre-push hook lints the whole workspace against
the old platform sources and records nothing (rule 3 below). prek prints a
passing hook's output only on failure, so the `submodule-checkout-current`
pre-push hook (`verbose`, run before `clippy-workspace`) prints the warning on
every such push, and the push goes on:

```text
clippy-push-gate: WARNING: the push is not linted against the submodules it pins
clippy-push-gate: platform is checked out at 0123456789ab, but HEAD pins ba9876543210
clippy-push-gate: a rebase or pull moves a submodule's pin but not its checkout unless submodule.recurse is set; ...
clippy-push-gate: to check out what HEAD pins: git submodule update --init platform
clippy-push-gate: to make rebase and pull move submodule checkouts themselves, see "Opting in to `submodule.recurse`" in docs/contributors/how-to-fix-pre-commit-issues.md
```

Run the command it names and push again. The last line points at the opt-in
below. The clippy hook's own output names
the submodule the same way when a push fails. `scripts/test_clippy_push_gate.py`
(`StalePlatformCheckoutTests`) moves the pin on a local remote, rebases onto it
and pushes through the real hook.

#### Opting in to `submodule.recurse`

`submodule.recurse=true` makes `git rebase`, `git pull`, `checkout` and
`switch` move the `platform` checkout along with its pin, so the warning above
does not come up. It is not set for you, because of what else it does:

- `git reset --hard`, `git checkout -- .` and `git restore .` also reset
  `platform`'s working tree, discarding uncommitted edits to its tracked files
  (untracked files stay);
- `git fetch` also fetches in `platform`, and `git grep` searches it;
- `git push` also pushes the `platform` commits the pin needs, from its
  detached HEAD, unless `push.recurseSubmodules=no` is read after it.

There are two ways to opt in: for this checkout only, or for every
repository you use.

**This checkout only.** The setting itself is `git config submodule.recurse
true` (inside a repository, `git config` writes its local configuration, which
the linked worktrees share; the block below spells it `--local`). Run alone,
it also makes every push push `platform`, so it needs
`push.recurseSubmodules=no` read after it. git reads both keys and the later
one decides the push, and `git config` appends a new key to the last existing
section of its name, so two plain `git config` commands give the wrong order
whenever `.git/config` already has a `[push]` section; setting
`push.recurseSubmodules=no` first does not keep a later local
`submodule.recurse` from deciding the push either. These commands, run
anywhere in the checkout or in one of its linked worktrees, write
`push.recurseSubmodules` last in every case. They need git 2.31 or later
(`--path-format`), and they hold under `set -e`: `--unset-all` exits 5 when
the key is not set, which the `|| true` absorbs, and the `printf` must not be
skipped, or every push pushes `platform`. The second line,
`ah.submoduleRecurseOptIn=true`, changes nothing in git: it marks the opt-in
as deliberate for the hook installer (see its notice, below).

```sh
git config --local submodule.recurse true
git config --local ah.submoduleRecurseOptIn true
git config --local --unset-all push.recurseSubmodules || true
printf '[push]\n\trecurseSubmodules = no\n' >>"$(git rev-parse --path-format=absolute --git-common-dir)/config"
```

<!-- cspell:ignore recursesubmodules -->

Check the order: the last line of
`git config --get-regexp '^(submodule\.recurse|push\.recursesubmodules)$'`
must be `push.recursesubmodules no`. To opt out again, unset all three:
`git config --local --unset-all submodule.recurse`,
`git config --local --unset-all push.recurseSubmodules` and
`git config --local --unset-all ah.submoduleRecurseOptIn`.

`StalePlatformCheckoutTests` runs the block above as written with `sh -eu`,
including in a repository with an earlier `[push]` section and from a linked
worktree's subdirectory, and checks that a push then does not push
`platform`.

**Every repository.** `git config --global submodule.recurse true` writes it
to your global configuration instead. It then applies to every repository you
use, not only this one: in each of them `git reset --hard` discards
uncommitted edits inside its submodules, and every push pushes the submodule
commits its pins need, unless that repository sets
`push.recurseSubmodules=no` too. git reads the local configuration after the
global one, so in this checkout a plain `git config --local
push.recurseSubmodules no` is enough to keep the push as it was (no ordering
trick is needed while `submodule.recurse` is set only globally). Opt out with
`git config --global --unset-all submodule.recurse`.

The hook installer never changes these keys. Its earlier version (between
ac352e2c0e and 3365e7d7b2) set `submodule.recurse=true` with
`push.recurseSubmodules=no` in each checkout's local configuration, and a
checkout may still have that pair left over. So on every run the installer
prints one notice to stderr when the local configuration has exactly that pair
and `ah.submoduleRecurseOptIn` is not `true`: `install-git-hooks: this
repository's git configuration has submodule.recurse=true with
push.recurseSubmodules=no, probably left over from an older version of this
installer ...`, naming the command that removes it,
`git config --unset submodule.recurse`. Running that command leaves the
harmless `push.recurseSubmodules=no` behind and stops the notice. If the pair
is a deliberate opt-in instead, set the marker
(`git config --local ah.submoduleRecurseOptIn true`, which the block above
already does) and the notice stops. One key alone, other values, or a global
opt-in get no notice.

### Pre-push: a push the remote already moved past fails before the lint

git runs the pre-push hooks before it sends anything, also when the remote
branch moved since the last fetch, and rejects such a push only after them,
so the whole-workspace lint used to run to completion for a push that was
already lost (issue #688). The first pre-push hook, `remote-tip-current`,
lists the branch on the remote (`git ls-remote`) and fails the push in
seconds when its tip is not the commit git read when the push started
(prek's `PRE_COMMIT_FROM_REF`), saying
`<remote> <ref> is at <commit>, ... so the remote will reject this push`
and how to fetch and rebase; its `fail_fast` skips the hooks after it, the
lint included. A fast-forward, a new branch, and a forced push over a tip this
clone has (one you pushed and then amended) go through. A forced push over a
tip this clone never fetched is refused like a lost one; to overwrite that
tip on purpose, skip the hook by name:
`SKIP=remote-tip-current git push --force ...`. A tip prek's own check
fetched from the workspace's `repro-pool` promisor remote counts as not
fetched (git looked before that check, and rejects the push). When the
remote cannot be read, the hook lets the push go on. prek runs the hooks for
the first ref of a push only, so in a push of several refs the others are
not checked.

### Pre-push: the landing queue is landing on agents

A direct push to `agents` can fail in seconds, before the lint, with
`the landing queue is landing on agents; retry in N min`. While the landing
queue gates a batch, it keeps a hold ref on the remote
(`refs/landing/hold/<instance>/<started>-<expires>`), and `remote-tip-current`
fails a direct push to `agents` instead of letting it race the queue's gate
(metacraft-dev-guidelines `policies/agents-landing-queue.md` §3.9). Wait and
push again: the hold is released as soon as the queue's push finishes, and
counts for at most 30 minutes. A hold whose queue died lapses within 3
minutes, and pushes to any other branch are never held. If your branch is
registered with the queue, push the branch instead: that lands it.

### Pre-push: a retry reuses the pass it lost the race with

On a busy branch another session often lands a push while the 30-minute
pre-push lint runs, the remote rejects ours, and the session merges or rebases
onto the new tip and pushes again. `scripts/hooks/clippy-push-gate.py` records
every passing pre-push lint and decides what the retry lints:

1. **Same tree, same inputs: nothing.** When the pushed tree already passed
   with the same lint inputs, the hook prints
   `tree ... already passed with these lint inputs` and lints nothing.
2. **Clean merge of a passed commit with the remote tip: nothing, unless what
   came in reaches a crate.** When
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
   at compile time: through a literal with a `..` step in an attribute or a
   call of a macro that may read a file (`include_str!("../../x")`,
   `#[folder = "../../ah-lib/"]`, also through `concat!(env!(...), "/../x")`
   inside one; not in a call of `env!`, `format!`, `println!`, `assert*!`
   and the other macros that only format or check, so
   `Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")`, which builds a path
   at run time, reads nothing),
   through a build script's literals (a build script that climbs out of its
   directory also matches a changed file by name), or through a tracked
   symlink. Those readers count for a changed `.rs` file too
   (`include_bytes!("../../other/src/x.rs")` from a package that does not
   depend on `other`). The widened set is then promoted like the pre-commit
   one (step 7): half the members clippy lints or more lints the whole
   workspace. An incoming change that no package compiles (`issues/`, most of
   `docs/` and `specs/`) lints nothing. Any other lints the whole workspace,
   and the hook names what it reaches:
   `the merge's change reaches <N> package(s): <names> -> whole workspace`.
   Linting only those (`cargo clippy -p ...`) was slower (issue #688): with
   `--no-deps`, cargo builds the members outside the list as plain
   dependencies, with features unified over the list, and a whole-workspace
   run never left those in the target directory. On a warm target directory
   a retry reaching 35 members took 1233 s and 1960 s that way, and
   `--workspace` re-checked the same 35 in 582 s. `--workspace` re-checks the
   crates whose files changed on disk: after a merge, those the incoming
   change reaches; after a rebase, which writes our changed files again, also
   our crates and their dependents. The remote tip is the one git reports
   for the ref being pushed to (prek's `PRE_COMMIT_FROM_REF`), or a parent of
   the pushed commit: when the remote moved again after the fetch, prek
   reports the base of the oldest commit not yet pushed instead, which for a merge
   is not the tip that was merged.
3. **Anything else: the whole workspace**, as before: a first push, a
   conflict resolved by hand, a pushed commit that is not `HEAD` or a working
   tree that differs from `HEAD` (an assume-unchanged or skip-worktree index
   entry counts as differing), a push that creates the branch (prek passes no
   remote tip), and a run outside `git push`. What is linted is always the
   pushed commit: when the checkout is not that commit, the hook lints a
   temporary worktree of it, with its submodules at the commits it pins, and
   never the checkout's files. CI (`GITHUB_ACTIONS` set; the dev shell exports `CI=1` on every
   host) neither reads nor writes the cache.

Every push shows what was decided. prek shows a hook's output only when the
hook fails or is `verbose`, and `clippy-workspace` is not verbose (a passing
lint would print every crate cargo checked), so the gate also writes each of
its `clippy-push-gate:` lines, then `clippy passed on the whole workspace in
<T> s` (or `failed`), to a report of the push in its
cache directory. The `clippy-push-gate-report` hook, verbose and run right
after `clippy-workspace`, prints that report and removes it. So a push whose
lint passed and that the remote then rejected still says whether it skipped
(and why) or linted the whole workspace (and what the change reaches, or which
fallback forced it), and how long that took. A report no hook printed (an
interrupted push) is removed after a day.

A pass is recorded only after clippy succeeds, and only when the working tree
was clean and is unchanged. The key holds every lint input that is not in the tree:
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
includes, lints the whole workspace; so does a push changing only the hook
configuration or one of the scripts its entry runs; a push of a document lints
nothing and records nothing; a failing `cargo metadata` names the
submodule that is not checked out, or shows cargo's first error line; a retry of the same
tree skips; a clean rebase or merge onto an unrelated change lints only that
crate, and a lint it brings still blocks, also in a crate depending on ours
and in a non-Rust file a crate includes, inside or outside the crate, and
the removal of a source another crate includes breaks that crate; an
incoming file no crate compiles lints nothing; a pass over an assume-unchanged
file is not recorded; a conflict resolved by hand, an incoming `clippy.toml`, an incoming edit of the
hook entry or of anything else in its configuration file, a changed `RUSTFLAGS` and a corrupted cache each lint the whole
workspace. The cache tests cover the 14-day expiry and the 200-entry cap.

## The repro pre-push gate cannot open `repro_interface_artifacts`

Sometimes `repro check --mode=pre-push` refuses a push with
`extract_runner_<hash>.nim(2, 8) Error: cannot open file: repro_interface_artifacts`
or `repro interface extract: error: unsupported interface envelope version`.
The refusal is followed by `committed_lock_dependency_set_unverified`. Look at
the last line, `pre-push above was produced by …/bin/.reprobuild-wrapped`. If
it names that file, the hook runs the Nix package's hidden image without the
environment its wrapper sets. Reprobuild releases before `c7daf6781` baked
that image into the hooks they installed, and a cold interface-extraction
cache then has no reprobuild sources to compile against. Re-anchor the hooks
from the dev shell, whose `repro` has the fix:

```sh
repro hooks ensure --vcs --re-anchor .
```

Then check that `.git/hooks/pre-push.repro-managed` names
`…/bin/reprobuild` in its `REPRO_INSTALLING_BUILD=` line, and push again.
Do not use `--no-verify`.

The same recipe also fails when `../reprobuild-llm-agent-packages` is missing.
`repro.nim` imports it by relative path, so push from a checkout inside a
workspace that has it, not from a stand-alone worktree.

## Hooks that start cargo: docs-only commits and the free-disk floor

Two hooks need Cargo to build something before they can check a file:
`milestone-lint` and `milestone-status-gate` run `ah lint`, so they build
`ah-cli` first, and the clippy hooks run `cargo clippy`. A cold build of `ah-cli`
writes about 10 GiB, and a spec-only commit once took a Mac from 11G to 1.2G
free, below Nix's `min-free`
(`issues/2026-11-08-the-milestone-hooks-build-ah-for-a-docs-only-commit-and-no-hook-checks-free-disk-before-cargo.org`).
Two rules follow.

**A commit that stages only documentation builds no Rust.** The milestone
hooks run `scripts/hooks/ah_lint_gate.py`. When every staged path is under
`specs/`, `docs/`, `milestones/` or `issues/`, or is a `*.md` or `*.org` file,
it starts no cargo. It lints with the `ah` already in `$CARGO_TARGET_DIR`
(default `target`) only if that binary is newer than every tracked file that is not
documentation (file times, so a pull or a branch switch makes it stale), so a
binary older than the linter's rules never gates.
With no such binary it prints `ah lint deferred` and exits 0: CI lints every
milestone file (`prek run --all-files`, with a clean index, which is not a
docs-only commit), and `just lint-milestone-files` lints them now. Any other
run, including a commit that stages code, builds `ah` first, always, with
`--locked`, as before.

**A hook about to start a cargo build refuses below a free-disk floor.**
`scripts/hooks/cargo_disk_guard.py` reads the free space of the filesystem
that holds the target directory (the nearest existing ancestor, since cargo
creates the directory lazily) and exits 78 with the path, the free space, the
floor and the remedy when it is below the floor:

| Platform         | Default floor                                       |
| ---------------- | --------------------------------------------------- |
| Linux and others | 15 GiB                                              |
| macOS            | 42 GiB: Nix's `min-free` (32) plus 10 for the build |

`AH_HOOK_MIN_FREE_DISK_GB=<GiB>` replaces the floor; `0` or `none` turns the
check off. That moves the line; it does not create space. See
[Cargo-Target-Disk-Policy.md](./Cargo-Target-Disk-Policy.md) for what to
reclaim. The clippy entry runs the guard only after it has decided there is
something to lint, so a push that lints nothing is never refused. If `df` cannot
be read the guard warns and lets the build run.

`just test-ah-lint-gate` runs the scenario tests (synthetic repositories, stub
`cargo`, `ah` and `df`; nothing builds and no disk is filled), and
`just test-milestone-hook-target-contract` pins the build policy itself.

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
