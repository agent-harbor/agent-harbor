---
title: Repository Git Hooks
status: Draft
last_updated: 2026-12-26
---

# Repository Git Hooks

## Overview

Agent Harbor's repository runs its checks (`.pre-commit-config.yaml`, run by
prek) as git hooks. Every hook there is `language: system`, so it needs the dev
shell's tools. Agent Harbor's hook installer, `scripts/install-git-hooks.sh`,
makes a hook that git runs outside the dev shell (a terminal without direnv, an
IDE, a GUI client) enter it first.

Other tools install hooks into the same hooks directory. The main one is
Reprobuild's workspace hooks. The protocol that lets several installers share
one hooks directory, **facet composition**, belongs to Reprobuild's hook
specification (§"Facet Composition"), which is normative for Agent Harbor's
installer. Its parts this spec relies on:

- the layout and its refusals;
- the facet-dispatcher;
- what an installer does, including the shared lock;
- the recognisers K1–K8 and the transformations T1–T5, with the bridge and
  superseded-stub texts;
- the pinned launcher.

Those are the parts the facet composition marks as its contract. Agent Harbor's
installer applies them byte for byte, and this spec does not restate them. It states only what is Agent Harbor's: its facet, its own shapes,
its refusals' reporting, the dev shell and its tests.

## Authoritative requirements

### RGH-REQ1: each installer composes; none takes the hook over

- **Outcome.** Each hook installer writes only its own facet. The hook that git
  runs combines all installed facets. No installer overwrites or removes another
  owner's facet. Where git >= 2.54, each facet is also registered as a config hook
  and the dispatcher skips it.
- **Rationale.** Agent Harbor's dev-shell hooks and Reprobuild's workspace hooks
  are installed by different mechanisms into the same hooks directory, and each
  must keep working whichever installs last.
- **Observation.** From each layout found in checkouts today, Agent Harbor's
  installer and Reprobuild's run in either order and repeatedly:
  - they reach the same final hooks directory, byte for byte;
  - after every run, a real commit and a real push run every check exactly once,
    in the order they ran before;
  - nothing runs that did not run before.
- **Source.** The developer's decision on git hook composition (2026-12-23),
  recorded in the internal plan.
- **Status.** ☐ The config-hook half is not implemented: no installer registers
  a config hook, and the dispatcher skips no facet (see "Config hooks"). It waits
  on a decision recorded in the internal plan.

IDs take the form `<NS>-REQ<n>`: an outcome, a one-line rationale and an
observation.

## Design

### The hooks directory and the events

Serves: RGH-REQ1.

- `H` is the directory `git rev-parse --git-path hooks` names, resolved by the
  installer itself (`cd -P` and `pwd -P` in a subshell, its status checked),
  never through `--path-format`, which a git before 2.31 echoes literally. A
  result that is not an absolute path counts as unresolved. `H` belongs to the
  git **common** directory: every linked worktree of a repository shares it, and
  each submodule has its own (`.git/modules/<m>/hooks`). The shared lock
  `H/.facets.lock` and any registration file live under that common directory,
  never under a worktree's private git directory.
- The events are `default_install_hook_types` in `.pre-commit-config.yaml`
  (today `pre-commit` and `pre-push`), or the `--hook-type` arguments. An event
  outside the dispatcher's allowlist is refused.
- The installer runs once per git common directory: the checkout it was
  started in, and each nested checkout that carries its own
  `.pre-commit-config.yaml` (the `platform` submodule).

### Refusals

Serves: RGH-REQ1.

The installer follows §"Layout" of the facet composition. Two kinds of refusal
differ in scope:

- **Whole-run refusals** write nothing for any event:
  - `core.hooksPath` is set in any scope but the repository's own `local` one
    (global, system, worktree or command);
  - `H` is a symbolic link;
  - `H` resolves outside the git common directory, or inside the work tree
    (each compared by whole path components, so `/a/bc` is not inside `/a/b`);
  - `H`, the git common directory or the work tree cannot be resolved to a real
    path (an empty result counts as unresolved, never as a match).

  The installer exits non-zero, names the setting or path, and names the
  remedy. It never writes or unsets a setting outside the repository's `local`
  config. The `reinstall-pre-commit-hooks` recipe no longer unsets
  `core.hooksPath` in any scope: it stops running both its `--local` and its
  `--global` `--unset-all` lines. A repository-local setting is honoured, and
  any other is reported.

- **Per-event refusals** write nothing for that event and carry on with the
  others:
  - `H/<event>` or `H/<event>.d` is a symbolic link;
  - `H/<event>.d` is not a directory, not owned by the user, or group- or
    world-writable.

  The run then exits non-zero, after naming each refused event.

A developer's dev shell still opens after a refusal (see "Entering the dev
shell"). In CI a refusal fails the job.

### The dispatcher

Serves: RGH-REQ1.

The installer writes, replaces or leaves the slot `H/<event>` exactly as the
facet composition's "What an installer does" says:

- A slot is a dispatcher only when its sha256 is on the listed set. The current
  revision is left as it is, and an older listed one is replaced. ✓ The
  current revision with its execute bit clear, which git skips together with
  every facet, is made executable (mode `0755`) after its sha256 check; that
  is the only change made to it.
- A marker line alone counts for nothing. A slot that carries the dispatcher's
  marker but no listed sha is moved, unchanged, to
  `H/<event>.d/.unlisted-dispatcher` (or `.unlisted-dispatcher.<n>`), a name the
  dispatcher never runs, and the canonical text is written in its place.
  `H/<event>.d` is created, with the per-event checks below, before anything is
  moved into it.

The canonical text is facet-dispatcher v1 revision 5, sha256
`03169c54b3308cef3f9c6189505e795a05f2af1e6f7a073316df3f6c05e6a81a`. ✓ It also
serves its event under the names `H/<event>.legacy` and `H/<event>.repro-local`,
where another tool's installer moves it and runs it. ✓ Its own commands (`git`,
`find`, `id` and the like) come only from `PATH` entries that resolve outside
this work tree and the hooks directory; each facet gets the `PATH` the hook was
called with. Where git names another work tree than the folder the hook was
started in (`core.worktree`), an entry inside it is found only after `id`,
`find` and `git` have run; the hook then runs no facet. Two cases are not
covered: an entry in another work tree of the same repository, and an outside
folder that holds a link to a file of this one. ✓ While an installer's journal
(`H/.facets.journal`) is open, it runs nothing: a blocking event is refused and
a `post-*` event reports, both naming the journal's writer and its resume
command. The older listed revisions are 4
(`ecd7f422af26466bcbb34e69eaa2bedd769602821235f3c05c91ef3122b6d62c`), which has
neither rule, and 3
(`26bb75665553b4654f23cb2a707a0f1df51ef93b422122c1d3ee5051ba92cc62`), which also
refuses under `.repro-local`. ✓ It is
vendored as `scripts/hooks/facet-dispatcher-v1.sh`. The bridge
(facet-bridge v1 revision 5,
`e52cde5c42c37f6267df0953537595d82a65b13a4d471ebade22cf12707696db`) and the
superseded stub are vendored beside it the same way, each checked against its
listed sha256 before it is written.

### Agent Harbor's facet

Serves: RGH-REQ1.

`H/<event>.d/50-agent-harbor`:

- **When it is written.** Only while a listed dispatcher revision runs
  `H/<event>.d`: from the slot `H/<event>`, or from `H/<event>.repro-local`
  behind Reprobuild's earlier dispatcher (see "After Reprobuild's earlier
  installer"). While the slot holds anything else (Reprobuild's earlier
  dispatcher alone, a framework's shim, unknown content), `H/<event>.d` does not
  run, so the installer writes no `50-agent-harbor` for that event. It leaves Agent
  Harbor's earlier wrapper where it is, and that wrapper keeps running its
  checks once.
- **Header.** Its second line is `# facet-config: .pre-commit-config.yaml`, the
  configuration it runs. So no other owner writes a `50-*` facet for that
  configuration, and prek runs once.
- **Body, where the hooks directory is run by one checkout.**
  1. It records that checkout's work tree on a fixed header line,
     `# facet-worktree: <absolute path>`.
  2. At run time it compares that path with the work tree git runs the hook in
     (resolved as for `H`). ✓ When they differ and git runs the hook in a
     checkout that is not a linked worktree (`git rev-parse --git-dir` equals
     `--git-common-dir`: the main checkout was moved, renamed or copied, and
     the facet names its old path), it exits 1 on a blocking event, naming both
     paths and saying to run `scripts/install-git-hooks.sh` there again; on a
     `post-*` event it only reports. ✓ When they differ in a linked worktree
     (its git directory is not the common one), it cannot check that
     worktree's configuration, so it exits 1 on a blocking event, naming both
     paths and the install to run: `scripts/install-git-hooks.sh` in the
     recorded work tree (for a nested checkout, in the superproject that holds
     the installer), with an up-to-date branch checked out. It installs the
     pinned launcher or says what is missing. The other worktree is not named
     for it, because an older installer there leaves the body as it is or puts
     an older hook in its place. The main work tree's body is
     never run for the other worktree. On a `post-*` event it only reports,
     so `git worktree add` itself always completes. This happens only where
     the body is still in place: an install in a shared hooks directory
     replaces it with the pinned launcher wherever the launcher can be
     installed (see "The pinned launcher"). ✓ A work tree git runs the hook
     in that cannot be resolved is refused on a blocking event too.
  3. Outside the dev shell, it enters the shell through the recorded work
     tree's `scripts/nix-env.sh` (for a nested checkout, its superproject's).
     That is a file of the work tree, as every hook the configuration names is.
     The facet passes no `--accept-flake-config` of its own. ✓ Nor does
     `scripts/nix-env.sh` on its hook path (`AH_GIT_HOOK_IN_DEV_SHELL=1`).
  4. It then runs prek's hook for the event with git's arguments and input.
- **Body, where the hooks directory is run by more than one checkout** (a main
  checkout with linked worktrees, or a linked worktree). ✓ It is Agent
  Harbor's pinned launcher (below), under the facet composition's rules for
  one. It is the same bytes for every work tree. It runs the committing work
  tree's `.pre-commit-config.yaml` with a pinned prek, and it never enters or
  evaluates a dev shell. Its checks take their tools from the environment the
  commit was started in. Inside the dev shell they have them. Outside it, they
  fail closed on the first missing tool, and the launcher prints the command
  that runs the git command again with the dev shell's tools (below). A missing
  or unreadable
  configuration, and a pinned prek that is gone from the store, fail a
  blocking event by name; for the prek, the launcher names its path and the
  installer that restores it, and never falls back to a prek on `PATH` or in
  the work tree. A `post-*` event only reports.
- **A hooks directory that is no longer shared** (its linked worktrees were
  removed) gets the single-checkout body again on the next install, written
  over the launcher. The garbage-collection root and the copy of the rows
  stay.
- **Writing.** It is written only when its bytes differ, through the temporary
  `H/<event>.d/.50-agent-harbor.tmp.<pid>`, renamed into place with mode
  `0755`, under the shared lock.

#### The pinned launcher

Serves: RGH-REQ1.

✓ Implemented: the installer writes it from the template and the rows, as
below. Reprobuild's facet composition lists the current template and the
earlier one.

- **The template.** Its name is `agent-harbor-prek-v2`, and it is vendored as
  `scripts/hooks/agent-harbor-prek-v2.sh`. It has two per-install lines: line
  2, `# facet-config: <path>`, and `PREK=<store path>`. Its listed
  sha256 is taken with those lines written as the placeholders
  `# facet-config: -` and `PREK=@PREK@`:
  `0b1b79702b75aca89ba14e64ddc3a609ee589c25652a0aedefd61c680f1c4943`. The
  one configuration path it may declare is `.pre-commit-config.yaml`.
  `scripts/hooks/pinned-launcher-lib.sh` holds the name, the sha256 and the
  configuration list. It also substitutes the template, reads the rows and
  checks a body. Nothing else restates these.
- **The earlier template**, `agent-harbor-prek-v1` (sha256
  `65e6177f7c15577dfb96ae0628d3e0ae82f8bbf2ee56e3ab1305d8ed13a8a9de`), stays
  vendored and listed with its own rows and its own copy of them, and is never
  written. A changed template is always a new name, never new sums for an old
  one: every checkout of a user shares one copy of the rows, so an older and a
  newer checkout would otherwise refuse each other's rows. Two checkouts that
  share a hooks directory and hold different templates replace each other's
  launcher, in either order; both launchers stay listed.
- **A check's tool that is missing.** The launcher refuses the event and names
  the check and the tool. For a commit and a push it prints the command that
  runs the git command again with the dev shell's tools, alone on its line:
  `cd '<folder>' && nix develop '<work tree>' -c git <commit or push> ...`. The
  folder is the one git was started in, and the arguments git was given are to
  be put in place of the dots. It prints the same where a check exited with
  status 127. It runs nothing of this itself. It says in words to enter the dev
  shell instead where the command could not work or would be the wrong one: any
  other blocking event, no `flake.nix` tracked by git, or a path that holds
  `#`, `?` or a control character. A `post-*` event only advises starting git
  from the dev shell. A check whose `entry` is a path that does not exist is
  named, with no such advice.
- **A launcher as written** is the template with both lines substituted and
  every other byte unchanged. A checker accepts a body only when substituting
  the configuration path it declares and a listed store path for the host's
  system reproduces it byte for byte. It never parses the body.
- **The closure rows** live in this repository, at
  `hook-launchers/agent-harbor-prek-v2.closures`, in the facet composition's
  format: one row per line, `<system> <prek version> <store path> <sha256>`.
  The `<sha256>` is that of the launcher with that store path and its
  configuration line left as `# facet-config: -`, so that one row serves every
  configuration path the template lists. (The earlier template's rows hold the
  sha256 of the launcher as written.) There
  is a row for `x86_64-linux`, `aarch64-linux`, `x86_64-darwin` and
  `aarch64-darwin`, each naming the out path of this flake's `pkgs.prek` for
  that system as of the commit that added it. Rows are append-only. A prek
  update appends a row per system, and the template's sha256 does not move.
  The installer uses the last row listed for the host's system.
- **The installer's copy of the rows.** Agent Harbor's state folder is
  `${XDG_STATE_HOME:-$HOME/.local/state}/agent-harbor`. The installer keeps
  the rows it installs from at
  `<state folder>/hook-launchers/agent-harbor-prek-v2.closures`. Its first
  line is `# revision <commit>`, naming the commit its own checkout has at
  `HEAD`. The rest is the rows file as committed in that commit: an
  uncommitted edit of the rows file is not used. A checker reads only this
  copy, never the rows of a work tree it checks.
- **What the rows are trusted as.** The rows come from the installer's own
  checkout, which is usually a tree the launcher then checks: a branch that
  commits a row and runs its installer lists that row. They are trusted
  exactly as far as the installer script itself, which is that tree's code
  too. Ignoring uncommitted edits keeps the copy's revision line truthful; it
  does not keep a branch from listing its own framework.
- **One copy serves every checkout of the user**, whichever branch installs.
  Rows are append-only, so the installer never drops a row from it:
  - a copy in place that reads whole and already holds every row of this
    checkout is left as it is, its revision line included (an install from an
    older branch), and the launcher is written from the copy's last row for
    the host's system, so the result does not depend on which checkout
    installed last;
  - a copy that is missing, does not read whole, or lacks a row of this
    checkout while holding no row this checkout lacks is replaced (an install
    from a newer branch);
  - when the copy and this checkout each hold a row the other lacks (two
    branches each added one), the copy is kept as it is, and the install
    fails, naming both revisions. A launcher is then written only when its row
    is in the copy; otherwise nothing in the hooks directory changes.

  Otherwise the launcher is written from this checkout's own last row for the
  host's system. Just before replacing the copy, the installer reads it again,
  and keeps it, failing, if another checkout's install has added a row this
  checkout lacks meanwhile.

- **The garbage-collection root.** Before it writes a launcher, the installer
  registers an indirect root for the launcher's store path. The root is the
  symlink `<state folder>/gcroots/prek-<sha256 of the store path>`, made and
  registered by `nix-store --realise <store path> --add-root <symlink>` (Nix
  2.4 or later, which makes a root outside its own folder indirect). One
  root per store path serves every checkout. Every install re-asserts it, and
  then takes the path as nix reports it valid; a valid path without
  `bin/prek` (a bad row) is caught when the launcher runs, which fails
  closed. The installer never removes a root, its own included.
- **A closure that is not on the host yet** is fetched by that same command.
  It realizes the listed store path from a substituter, and never builds
  anything. If that fails, no launcher is written, and the install fails with
  the reason nix gives (no substituter holds the path, an untrusted signature,
  the network).
- **Order.** The copy, then the root, then the launcher. A launcher is never
  written before its copy and its root are in place.
- **The rest of an install** in a shared hooks directory is the same as for
  one checkout: the slot (the dispatcher, adoption), then Agent Harbor's own
  migrations, with the launcher as its facet. The single-checkout body or the
  bridge left in `50-agent-harbor` is replaced by the launcher.
- **When no launcher is written.** In each case below, the installer writes no
  launcher, names the reason, and changes nothing in the hooks directory (but
  for an older dispatcher behind Reprobuild's, which refuses every commit): a
  `50-agent-harbor` already in place stays as it is, whether it is a listed
  launcher, the single-checkout body or the bridge.
  - The configuration the install declares is not one the template lists
    (`.pre-commit-config.yml`, or another `--config`).
  - The host has no Nix store: no `nix-store` on `PATH`, or no `/nix/store`.
    Native Windows is such a host. No other pinned form exists yet.
  - The host's system is none a row can name, or the rows list no row for it.
  - The installer's checkout has no commit, or the rows file is not committed
    in it.
  - A line of the rows file is malformed, which rejects the whole file.
  - The row's sha256 is not that of the launcher it names.
  - The closure cannot be fetched, or its root cannot be registered.

  The first four are reported and the install exits 0. The other three are
  failures, and the install exits non-zero.

- **Report mode** names what an install would do (write the copy, register
  the root, fetch the closure, write the launcher) and each reason above. It
  writes nothing, registers nothing and fetches nothing.

### Migration

Serves: RGH-REQ1.

Known shapes are migrated before anything is adopted, by the facet
composition's recognisers and transformations, applied byte for byte. Agent
Harbor's own parts:

- **Its recogniser K5** (its earlier wrapper) is published with the installer as
  the exact text the earlier installer rendered. It covers each earlier template
  still in use, and a near miss is unknown content. Every K5 rendering carries
  prek's header line (`# File generated by prek: …`) as its second line.
- **T2, its wrapper in the slot:** the wrapper becomes
  `H/<event>.agent-harbor-v0`, and `50-agent-harbor` is the bridge until its real
  facet is written. T2 applies only when no Reprobuild earlier dispatcher (K1)
  sits at `H/<event>.legacy` or `H/<event>.legacy.<n>`. Older installers left
  that layout, and there the wrapper runs K1 before its own checks: bridging it
  and later removing the bridge would leave nothing that runs K1. In that layout
  the installer changes nothing and reports it.
- **The facet-dispatcher behind its wrapper.** An older installer, run over the
  facets, leaves the wrapper in the slot and the dispatcher at `<event>.legacy`.
  The dispatcher goes back into the slot, and T2 applies to the wrapper. Where
  something else already runs the configuration, the wrapper is removed instead
  (T2b), since it would run it a second time.
- **One dispatcher per event.** Once the slot holds the facet-dispatcher, a
  listed revision at `<event>.legacy` or `<event>.legacy.<n>` is removed. A
  framework run from a facet would run it again, and the dispatcher refuses that.
  An unlisted one is a failure of the install and of the report, and stays.
- **An adopted hook** loses its group and world write bits, at adoption and on
  every later install, which the installer says, since the dispatcher refuses a
  facet others can write to. A hook that another user owns is not adopted: the
  event is refused.
- **Reprobuild's repository hook** in the slot is another owner's known shape: it
  is left and named.
- **The kept body is re-checked.** On every install and every report, the
  installer checks `H/<event>.agent-harbor-v0` with the exact K5 recogniser.
  Such a body that no longer matches is a failure of the install or the report,
  named, and the installer leaves it in place. The bridge checks it at every run
  too: it runs only a body whose sha256, with the `PREK=` value replaced by a
  placeholder, is one of the four it lists, the two earlier templates for
  `pre-commit` and for `pre-push`. A wrapper written for another event is
  refused there, until an install that serves the event replaces the bridge.
- **The bridge declares its configuration** on line 4
  (`# facet-config: .pre-commit-config.yaml`), so no second `50-*` facet runs
  it. The installer reads the first such line on lines 2 to 4 of every other
  owner's `50-*` facet. A revision 2 bridge named `50-prek` or `50-pre-commit`
  declares nothing and counts as running prek's default configuration. Two more
  hooks count as running a configuration, the one their `--config` names or else
  `.pre-commit-config.yaml`: a pre-commit or prek shim, or the hook of
  Reprobuild's repository installer, at `<event>.repro-local` behind
  Reprobuild's bridge; and an adopted `8x-local` that `exec`s a framework's
  `hook-impl`. Beside either, `50-agent-harbor` would run the checks twice, so
  it is not written, and the installer names the hook that runs them. A
  configuration the installer cannot tell to be this one does not count, nor
  does a hook that names another directory (`--cd`).
- **Reprobuild's default facet yields.** `50-prek` is what Reprobuild writes for
  any repository with a configuration; this repository's own facet replaces it.
  So a `50-prek` that is no bridge does not count as running the configuration,
  whatever the bytes of `50-prek` are: `50-agent-harbor` is written beside it.
  `repro hooks ensure` then removes `50-prek`. Until it has run, and for good
  where Reprobuild is no longer installed, a configuration both declare runs
  twice, which the installer says. Where `50-agent-harbor` cannot be written (a
  shared hooks directory without its launcher), `50-prek` stays the one that
  runs. A `50-prek` the dispatcher refuses (a link, another user's file,
  writable by others) is named as what blocks the event.
- **A facet that is there stays current.** Where `50-agent-harbor` exists and
  something else runs the configuration too, the installer keeps it up to date
  and says that the checks run twice, and from where.
- **No T2 beside another owner's facet.** Where another `50-*` facet, other
  than a yielding `50-prek`, already runs the configuration, the wrapper stays
  in the slot (unless the facet-dispatcher sits at `.legacy`, above) and the
  installer says so: its own facet would not be written, so the wrapper would
  stay behind the bridge for good, refused if the bridge does not list it and a
  second run if it does.
- **A migration is whole or not at all.** When a step of it cannot be prepared,
  the install fails and the hooks directory stays as it was.
- **An earlier bridge in a shared hooks directory** stays while the launcher
  cannot be written there: it still runs its kept wrapper.
- **T3, its wrapper at `.repro-local` behind Reprobuild's earlier dispatcher:**
  the wrapper stays while the slot holds Reprobuild's earlier dispatcher,
  because there it is the one place Agent Harbor's checks run, and no
  `50-agent-harbor` is written (see "Agent Harbor's facet"). Once the slot holds
  a listed dispatcher revision and the real `50-agent-harbor` is written, the
  installer replaces the wrapper with the superseded stub.
- **T4 and T5, its own leftovers:**
  - its bridge and `.agent-harbor-v0`, once its real facet is written and only
    when the T2 condition above held;
  - `.repro-dispatcher.saved`, removed only after T1;
  - `.ah-wrap.*` temporaries and the `.ah-install.<pid>.XXXXXX` scratch
    directories in `H` (the name the earlier installer uses);
  - its earlier locks `<git-common-dir>/ah-install-git-hooks.lock` and `.lock.d`.

☐ **Transformations that write another owner's facet name** wait on the
developer's decision: T1 writes Reprobuild's bridge, and T2 for a pre-commit or
prek shim writes theirs. Until it is made, Agent Harbor's installer applies
only the transformations that write its own names. It reports another owner's
known shape, naming that owner's installer, and leaves it in place. A known
shape is never adopted as unknown content. Every check that ran before keeps
running, once: Reprobuild's earlier dispatcher still runs Agent Harbor's wrapper
from `.repro-local`.

**After Reprobuild's earlier installer** (`repro hooks ensure`), its earlier
dispatcher holds the slot and runs the facet-dispatcher from
`H/<event>.repro-local`. ✓ The installer judges and repairs the dispatcher there
as it does in the slot, and writes `50-agent-harbor` the same, so each check
runs once.

- ✓ Revision 3 there refuses its new name, so every commit or push is refused.
  The report fails and names it, and an install replaces it with the current
  revision. Revision 4 runs there: the report names it without failing, and an
  install replaces it the same way. That holds too for an event the
  configuration does not install, and in a shared hooks directory where no
  launcher can be written: it is the one change made there.
- ✓ An unlisted one is moved to `H/<event>.d/.unlisted-dispatcher`, as from the
  slot. In a shared hooks directory where no launcher can be written, it is a
  failure, named and left; so is a symbolic link to a dispatcher anywhere.
- ✓ A `H/<event>.repro-local` that nothing runs (Reprobuild's earlier dispatcher
  is neither in the slot nor moved aside by a framework's shim) is left, and is
  no failure.
- ✓ In the other order (Reprobuild's earlier installer first), the installer
  writes nothing and says that Agent Harbor's checks do not run.
- A limit: where Reprobuild's bridge `90-reprobuild` is already in `H/<event>.d`
  when its earlier installer runs again, Reprobuild's own managed body runs
  twice. Reprobuild's installer owns both.

**After a bare `prek install`**, prek's shim holds the slot, and the dispatcher
sits at `<event>.legacy`. prek's shim runs `.legacy` first, so the dispatcher
and every facet run, `50-agent-harbor` among them, and then prek runs the
configuration again. So Agent Harbor's checks run twice. T2 for prek's shim
writes another owner's name, so it is held as above. Until that decision, the
double run is the stated state: the installer and the report name it, and
reinstalling does not change it. A user can end it by hand by moving
`<event>.legacy` back over prek's shim. Once the transformation is decided, the
next install converts it.

### What the installer deletes

Serves: RGH-REQ1.

Only what the facet composition lets it delete, and of its own only:

- its facet for an event it no longer installs, where one checkout runs the
  hooks directory. In a shared one, each work tree's configuration names its
  own events and the launcher serves them all, so no launcher is removed,
  nor a facet left from before the directory was shared. Such a facet stays
  until it is removed by hand, or until an install once the directory is no
  longer shared;
- its migration leftovers (above);
- its temporaries;
- its registration, if any.

It never writes, renames or removes another owner's facet or file.

### Concurrency

Serves: RGH-REQ1.

The installer takes the facet composition's shared lock `H/.facets.lock` for
the whole run and releases it on every exit path, including a refusal or an
error. It never holds another lock while waiting for it, so it cannot deadlock
with another installer. The wait is bounded, and on timeout the install fails,
naming the holder. Its earlier private lock is no longer taken.

- **The record.** The lock names its writer, process, host, process namespace,
  the process's start time and a nonce, so a reused process number is not taken
  for the holder. A lock whose holder is known to be gone is broken at once.
  Where that cannot be known (another host, no record), it is broken only after
  ten minutes without a renewal; a holder renews it every minute. The holder
  checks that the lock is still its own before every write, and stops when it
  is not.
- **The stage.** An install changes a copy of `H`, `<H>.facet-stage.<pid>.<nonce>`,
  and never `H` itself, so one that stops while it prepares leaves `H` as it
  was, and says so. When `H` changed meanwhile (an edit, or an installer that
  does not take the lock), nothing is written and the run fails, asking for
  another. Every file is looked at again right before it is replaced or
  removed; one that somebody changed since stops the install and is kept. Not
  covered: a change by a program that does not take the lock, in the moment
  between that look and the rename.
- **The journal.** When a file differs, every one that does is recorded in
  `H/.facets.journal` with its old and new sha256 before the first is changed.
  The files are then renamed into place one at a time: those in `<event>.d`
  first, then the slots, then removals, so adopted content is in its new place
  before its old one changes. The journal is removed when every file is in its
  new state.
- **An interrupted install.** The next install finishes it from the stage
  before it starts its own work; so does the command the journal names, from
  any directory. A file in neither recorded state stops it, naming the file. So
  does another writer's journal, naming that writer and its
  resume command: nothing is written. `--report` names an open journal and
  fails.

### Config hooks

Serves: RGH-REQ1.

☐ Not implemented. The dispatcher skips nothing, whatever registration a
config holds in any scope. ✓ The installer registers nothing on any git
version. On every run it removes a registration of its own if an earlier run
left one, which it reads names-only; the report names it instead.

### Entering the dev shell

Serves: RGH-REQ1.

✓ Entering the dev shell runs the installer in report mode. It names what an
install would write, migrate, refuse or leave to another owner, and it writes
nothing. The report covers every installed event, not only `pre-commit`. A
state another owner's installer must change is named with that owner, not with
a command. Installing is the explicit `just reinstall-pre-commit-hooks` or
`scripts/install-git-hooks.sh`. Whether shell entry may also write Agent
Harbor's own facet is open in the internal plan.

The report judges a slot and an `<event>.legacy` by listed sha256 only, as the
installer does. Each of these is a failure, named, and fails a CI job:

- a slot that carries the dispatcher's marker but no listed sha;
- an `H/<event>.d/.unlisted-dispatcher` that is present;
- an `H/<event>.agent-harbor-v0` that does not match K5;
- an `<event>.legacy` that holds an unlisted dispatcher.

In CI (`GITHUB_ACTIONS` set) a job that needs hooks runs the installer
explicitly, and a refusal or failure fails the job.

## Implementation

✓ Implemented:

- `scripts/install-git-hooks.sh`;
- the vendored `scripts/hooks/facet-dispatcher-v1.sh`, the bridge and the stub;
- the pinned launcher's templates `scripts/hooks/agent-harbor-prek-v2.sh` and
  `scripts/hooks/agent-harbor-prek-v1.sh` (the earlier one), their
  library `scripts/hooks/pinned-launcher-lib.sh` and its closure rows
  `hook-launchers/<template name>.closures`;
- `scripts/hook_test_env.py`;
- `scripts/nix-env.sh` (its hook path passes no `--accept-flake-config`);
- `nix/devshell.nix` (`ah_install_prek_hooks`);
- the `Justfile` recipe `reinstall-pre-commit-hooks`;
- `nix/git-hook-install-checks.nix`;
- the `verify-git-hook-install` entry's `files` filter in
  `.pre-commit-config.yaml`, which must name every new file (the vendored scripts
  under `scripts/hooks/`).

## Key Integration Tests

✓ Implemented, in `scripts/test_install_git_hooks.py`; its classes that need
the real prek or python pre-commit also run in
`nix/git-hook-install-checks.nix`:

- **The layouts.** From each layout the facet composition's tests list, Agent
  Harbor's installer and a stub Reprobuild installer written from that section,
  in either order and three times each:
  - the same final bytes;
  - each check once, in today's order, counted by marker lines from fixture
    bodies;
  - with the pending transformations held back, every check that ran before
    still runs exactly once.
- **The vendored texts.** The vendored dispatcher, bridge and stub each match
  their listed sha256.
- **Listed revisions only.** A slot holding `# facet-dispatcher v1 revision 99`
  then `exit 0` is moved to `.d/.unlisted-dispatcher`, the canonical dispatcher
  is written, and every facet still runs.
- **The bridge.**
  - Agent Harbor's kept body (`.agent-harbor-v0`) replaced by other content is
    refused by the bridge on `pre-commit` (exit 1, naming it) and reported on
    `post-commit`.
  - A replacement that keeps prek's header and then exits 0 is refused by the
    bridge, and caught by the installer's K5 re-check, on install and in the
    report.
  - Every K5 rendering passes both checks: a commit and a push run each check
    once. The same body with one line appended is refused.
  - Another owner's bridge that declares the configuration keeps
    `50-agent-harbor` out, of revision 5 and of revision 2.
- **Reprobuild's default facet.** With `50-prek` there, each installer run twice
  in turn, whichever starts, gives the same directory with `50-agent-harbor`
  alone. After the first run of each, Reprobuild's first, both run and the
  installer names it. Without a launcher for a shared directory `50-prek` stays;
  one the dispatcher refuses is named.
- **T2 and an earlier dispatcher at `.legacy`.** With Agent Harbor's wrapper in
  the slot and Reprobuild's earlier dispatcher at `.legacy` (or `.legacy.<n>`),
  the installer changes nothing. Reprobuild's lock refresh and certificate gate
  still run once.
- **Older layouts.**
  - The facet-dispatcher at `.legacy` behind the wrapper: a commit after the
    install runs the checks once, with or without another facet that runs them.
  - A second listed copy at `.legacy` or `.legacy.<n>` is removed; other content
    and other names there stay. An unlisted one fails an install and a report.
  - A group- or world-writable hook is adopted and runs. Another user's is not
    adopted.
  - `50-agent-harbor` stays out beside a framework hook that Reprobuild's bridge
    runs from `.repro-local`, and beside an adopted wrapper that runs the same
    configuration. It is written beside one that names another configuration, and
    beside one that nothing runs.
- **No facet before the dispatcher.** With Reprobuild's earlier dispatcher in
  the slot, the installer writes no `50-agent-harbor` and leaves the wrapper at
  `.repro-local`. A commit runs Agent Harbor's checks once, and after T1 they
  still run once.
- **The facet.**
  - A real commit and a real push run `50-agent-harbor` once.
  - pre-push input reaches it.
  - prek finds its hook with `$0` in `H/<event>.d/`.
  - Run outside the dev shell, it enters the shell and succeeds.
  - Its `# facet-config:` line keeps a second `50-*` facet for the same
    configuration from being written.
- **A later worktree.**
  - `git worktree add` completes.
  - Until an install has written the pinned launcher, a commit and a push in
    the new worktree are refused, naming both paths and the installer; a
    `post-*` event reports and exits 0. The main work tree's body is not run
    for it, and the main work tree's commits are still checked.
  - After the installer ran in the main work tree, the new worktree's commit
    and push run its own checks once, also when its configuration installs
    fewer events.
  - In a linked worktree of a nested checkout, the refusal names the
    superproject's installer.
  - A main checkout moved or copied to another path is refused on a commit,
    naming both paths and the reinstall; after the reinstall it is checked
    again.
- **The pinned launcher's install** (real git and the real prek, a stub `nix-store` over a fixture Nix state, so
  no test registers a root in or fetches into a real store):
  - a fresh install where worktrees already exist, and an install after a
    worktree was added to a repository holding the single-checkout body: a
    commit and a push in each work tree run its own checks once;
  - a second install changes nothing, byte for byte, in the hooks directory
    and in the state folder;
  - the copy of the rows: an install from an older branch after a newer one
    leaves it byte for byte; one from a newer branch after an older one
    replaces it; one from a branch that diverged keeps it, fails naming both
    revisions, and writes a launcher only when its row is in the copy;
  - the copy of the rows, with its revision line, and the garbage-collection
    root are in place before the launcher is written, and a second run
    restores either when it is edited, retargeted or removed;
  - a listed closure not on the host is fetched, then rooted;
  - no row for the host's system, a closure that cannot be fetched, no Nix
    store, a configuration path the template does not list, a malformed row,
    a root that cannot be registered and a row whose sha256 is not its
    launcher's: from nothing installed and
    from a listed launcher in place, no launcher is written, the reason is
    named, the hooks directory is unchanged, and the exit status is the one
    "The pinned launcher" gives;
  - report mode names the launcher and writes, registers and fetches nothing;
  - a hooks directory that is no longer shared gets the single-checkout body
    again;
  - the launcher replaces the bridge of Agent Harbor's earlier wrapper, and
    T5 removes the kept wrapper; after Reprobuild's T1, the wrapper at
    `.repro-local` becomes the superseded stub; each check still runs once;
  - an install whose configuration drops an event removes no launcher from
    a shared directory; a kept copy gives the launcher its own newest row,
    whichever branch installs;
  - Reprobuild's stub installer before and after ours, three rounds each: the
    same final bytes, and each check once, the work tree's own first;
  - with Reprobuild's earlier dispatcher in the slot, nothing is written for
    that event, and the earlier wrapper keeps running its work tree's checks
    once.
- **A non-executable dispatcher.** A current dispatcher in the slot with its
  execute bit clear (git then runs no facet) is made executable, mode `0755`,
  by an install, after its sha256 check; the report names it and writes
  nothing.
  - The installer then changes nothing in the shared directory, exits 0 and
    reports, and a second run is identical.
- **Refusals.**
  - Whole-run: `core.hooksPath` in the global, system, worktree or command scope,
    a symbolic-link `H`, a hooks directory inside the work tree, and an
    unresolvable common directory or work tree.
  - Per-event: a symbolic-link slot or `.d`, and a group-writable `.d`. The other
    events are still installed.
  - The recipe leaves every `core.hooksPath` setting in place.
- **Config hooks.** A registration in any scope changes nothing, and nothing is
  registered.
- **The journal.**
  - An install killed before each single change in `H` is finished by the next
    install, which leaves the same files and modes as an undisturbed one.
  - Another writer's open journal stops an install and a report, naming the
    writer and its command, and no file changes.
  - A file changed by hand after the interruption, or while an install was
    prepared or put in place, is kept and the install fails.
- **The lock.** The shared lock is released after a refusal and after an error.
  Two installers at once leave no file overwritten.
- **Dev-shell entry** writes nothing and reports every installed event. A
  marker-only slot, a present `.unlisted-dispatcher`, a non-K5
  `.agent-harbor-v0` and an unlisted dispatcher at `.legacy` each fail it.
- **After a bare `prek install`**, every facet still runs, and Agent Harbor's
  checks run twice. The installer and the report name the double run and change
  nothing while the transformation is held.
- **Entering the shell from a hook** passes no `--accept-flake-config`, the
  facet's own or `scripts/nix-env.sh`'s.
- **Fixtures.** The hook-test environment (`scripts/hook_test_env.py`) is built
  positively: `env -i` plus an exact list of names. So `FACET_DISPATCHER`, the
  `GIT_*` and `PRE_COMMIT_*` variables and any other inherited name are absent,
  and a test run from inside a hook behaves as one run from a terminal.
- **The `platform` submodule** gets its own dispatcher and facet.
