# How to land from a separate clone

Sometimes your working checkout cannot push. The usual cause is that the tree
carries state you did not create — most often a modified `platform` gitlink or
`Cargo.lock` belonging to another session sharing the checkout. The pre-push
clippy gate sees a working tree that differs from `HEAD`, cannot tell what the
push reaches, and lints the whole workspace, which then fails on a mismatch
your change did not cause.

Do not answer that with `--no-verify`. It also disables the refusals that are
working. Land from a separate clone instead.

Three setup steps are each easy to miss, and each has cost a driver real time.

## 1. Clone from the remote, not from a local checkout

```sh
git clone --filter=blob:none --single-branch --branch agents <remote-url> ~/ah/my-landing-clone
```

Cloning from a sibling checkout on the same machine looks cheaper and does not
work. Checkouts in a workspace here are `blob:none` partial clones, and a
partial clone cannot serve the objects it does not itself have. The two
failures you get are:

```text
fatal: pack has 1 unresolved delta
fatal: git upload-pack: aborting due to possible repository corruption on the remote side
```

Neither indicates a damaged repository. They mean the source had nothing to
send. A `--filter=blob:none` clone from the remote is fast, fetches blobs
lazily, and pushes normally.

## 2. Install the git hooks

A fresh clone has **no hooks at all**. This is the dangerous step, because
nothing complains: commits succeed while running none of the checks, and the
gap is only discovered later.

```sh
./scripts/install-git-hooks.sh
```

Verify with `./scripts/install-git-hooks.sh --report`, which writes nothing:
it prints nothing when `.git/hooks/pre-commit.d/50-agent-harbor` and
`pre-push.d/50-agent-harbor` are current. For what the installer does and how
to read its messages, see
[how-to-fix-pre-commit-issues.md](how-to-fix-pre-commit-issues.md).

In a clone that is a member of a Reprobuild-managed workspace, run
`repro hooks ensure --vcs` too, in either order: each tool writes only its own
facet beside the shared dispatcher. Do not reconcile hooks from `.envrc`.

## 3. Initialise the `platform` submodule

```sh
git submodule update --init platform
```

Without it `cargo metadata` cannot load the workspace, so the pre-push gate
cannot work out which packages your push reaches. It then fails closed rather
than guessing, and lints everything:

```text
clippy (whole workspace)......Failed  exit 101
clippy-push-gate: `cargo metadata` failed, so what the push reaches is unknown -> whole workspace, not recorded
clippy-push-gate: initialise the platform submodule: git submodule update --init platform
```

That is the gate behaving correctly, and it prints the remedy itself. The
command checks out the commit `HEAD` already pins, so it stages nothing. See
[how-to-fix-pre-commit-issues.md](how-to-fix-pre-commit-issues.md) for the
related case where a rebase moves a submodule's pin but not its checkout.

## What a correct setup looks like

With all three done, a documentation-only push is decided without linting
anything:

```text
clippy-push-gate: the push (2 path(s)) changes no file a workspace member compiles -> nothing to lint, not recorded
```

A push whose remote branch has moved on fails in seconds, before any lint;
fetch, rebase and push again. While the landing queue holds `agents` a direct
push fails immediately with `the landing queue is landing on agents; retry in
N min`. That deadline is a fixed lease rather than a sliding window: the
countdown shrinks while the stated clock time stays put, so waiting works.

## If your clone is a member of a Reprobuild workspace

Two further things apply, and only then:

- `repro.nim` imports the `../reprobuild-llm-agent-packages` sibling, so that
  checkout must exist or the dev environment cannot compile. It fails at parse
  time with a message naming the remedy, `repro sync
--only=reprobuild-llm-agent-packages`.
- Lock records are published only where the workspace declares
  `[manifest] publish_locks` and has a record-store checkout (`.repro/records/`).
  A workspace with neither publishes nothing and pushes normally, so a missing
  store is **not** a landing prerequisite — check your own workspace rather
  than assuming either way.

## Clean up, and leave other sessions alone

Delete the clone when the work has landed, after confirming it holds no commits
that are not already on `agents` (`git log --oneline origin/agents..HEAD`). Shared cargo target
directories are keyed to the checkout path, so a clone you delete may leave one
behind; see [Cargo-Target-Disk-Policy.md](Cargo-Target-Disk-Policy.md). Never
clean a target directory or submodule checkout that another session is using.
