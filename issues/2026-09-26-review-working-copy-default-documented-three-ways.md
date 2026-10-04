# `ah review`'s `--working-copy` default is documented three contradictory ways, so a caller cannot tell whether reviewers are isolated

|             |                                                                             |
| ----------- | --------------------------------------------------------------------------- |
| Status      | open                                                                        |
| Recorded    | 2026-09-26                                                                  |
| Observed in | agent-harbor @ e4e11d6a81                                                   |
| Area        | `crates/ah-cli/src/review.rs`, `crates/ah-domain-types/src/fs_snapshots.rs` |

This is the first file in `issues/` in this repository, so the archive search
(`git log -S` over `issues/`) had nothing to match; the step is recorded as run
and empty, not skipped.

## Observed

A single invocation of `ah review changes --help` prints two statements about the
same flag's default that cannot both be true:

```
      --working-copy <WORKING_COPY>
          Working copy mode for reviewer execution.

          Defaults to in-place.

          Possible values:
          - isolated:    Guarantee source repo isolation: try CoW overlay, fall back to worktree. Never falls back to in-place. This is the default
          - cow-overlay: Use copy-on-write overlay mounting to preserve path stability
          - worktree:    Use a separate worktree directory
          - in-place:    Execute directly in the original working copy (no isolation)
```

The flag's own summary says the default is `in-place`; the `isolated` value,
rendered in the same block, says `isolated` is the default. The two differ on
whether reviewers get "no isolation" or "guarantee[d] source repo isolation".

The behaviour matches the first: `resolve_review_execution` resolves the option
with `unwrap_or(WorkingCopyMode::InPlace)`. The `isolated` text is the doc comment
on `WorkingCopyMode::Isolated` in `ah-domain-types`, which `clap` renders verbatim
into every command that accepts the enum.

The same option also resolves to a different default on another user-facing
surface: `ah branch create`'s `--working-copy` uses
`unwrap_or(WorkingCopyMode::Isolated)`. Same flag name, same type, opposite
isolation posture, with nothing in either help text saying the default is
per-command.

## Expected

`specs/Configuration.md` § "Filesystem Snapshots" states:
_"Control snapshotting and working‑copy strategy. Defaults are `auto`."_ and shows
`working-copy = "auto"`. `specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Configuration"
repeats it: _"Two top‑level options select snapshotting and working‑copy strategies.
Both default to `auto`."_ `auto` is an accepted alias for `Isolated`
(`#[cfg_attr(feature = "clap", value(alias = "auto"))]`), so the specified default
is the isolating one, and neither document carves out `ah review`.

Whatever the resolution, a reader of one command's `--help` must be able to
determine whether that command isolates the working copy. Today they cannot.

## Evidence

```sh
# The contradiction, in one command:
ah review changes --help | grep -A9 '^      --working-copy'

# What the code actually does:
#   crates/ah-cli/src/review.rs        resolve_review_execution
#     let working_copy = common.working_copy.unwrap_or(WorkingCopyMode::InPlace);
#   crates/ah-cli/src/rest_branch_cmd.rs  (ah branch create)
#     let working_copy = self.working_copy.unwrap_or(WorkingCopyMode::Isolated);

# The spec:
grep -n 'default' specs/Configuration.md | grep -i 'working'
grep -n 'default to .auto.' specs/FS-Snapshots/FS-Snapshots-Overview.md
```

The `in-place` default for `ah review` is **deliberate**, not an oversight:
`milestones/ah-workflow-commands.milestones.org` records the rationale — its
reviewers _"overlap in ONE working copy and are safe only because none of them
edits the tree"_ — and a completed item there already makes `--working-copy in-place`
serialize the fan-out to one reviewer at a time. So this is filed as a
documentation/behaviour mismatch with a cost, not as a request to change the
default.

The cost is not hypothetical. In a review session during the security campaign, a
launcher-script edit accidentally dropped an explicit `--working-copy cow-overlay`
from a nine-reviewer run. Because the default is `in-place` and nothing in the
output says so, the run started nine agents directly in the user's working copy
and the loss of isolation was not evident from anything `ah review` printed; it
was noticed by inspecting the ZFS clone list, which was empty.

## Suggested direction (optional)

Three directions, with costs:

1. **Make the rendered help honest per command.** Override the help for this
   argument where the default differs, so `ah review` does not inherit a variant
   doc claiming `isolated` is the default. Cheapest, and removes the
   contradiction; leaves the per-command divergence undocumented in the spec.
2. **Reconcile the spec.** Give `specs/Configuration.md` and the FS-Snapshots
   overview an explicit carve-out naming the commands that default to `in-place`
   and why. Makes the divergence intentional in the record; costs a spec edit that
   must be kept true as more commands accept the flag.
3. **Change `ah review` to the specified default.** Most faithful to the spec and
   fails safe, but it is a behaviour change to a command whose current default is
   deliberate, and it would make the common single-reviewer case allocate a
   workspace.

(1) and (2) are complementary and address the filed defect; (3) is a separate
decision about the default itself.

Whichever is chosen, the durable artifact should include a test that pins the
resolved default for each command that exposes `--working-copy`, so the next
divergence is caught. `resolve_review_execution` is already a pure function of
`(ReviewCommonArgs, reviewer_count)`, so it can be asserted directly.

## Related

- `specs/Configuration.md` § filesystem snapshots / working copy defaults
- `specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Configuration", § "Isolated per‑agent workspaces"
- `milestones/ah-workflow-commands.milestones.org` — the in-place reviewer rationale and the `--working-copy in-place` serialization item
