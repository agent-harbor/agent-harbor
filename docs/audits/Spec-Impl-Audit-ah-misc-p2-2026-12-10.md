# Spec-vs-implementation audit: ah-misc part 2/7, 2026-12-10

Cloud task `audit-ah-misc-p2` (group `ah-misc`, part 2 of 7: Editor-Support,
FS-Snapshots, Nix-Devcontainer, REST-Service, VM-Orchestration, Formal,
Schemas). The scope assigned to this part is the seven documents below
(127 KiB). Method: code, script and model reading with `rg`, `git log` and
`git blame` over the tip's tree. Nothing was built, run or model-checked.
Six sub-agents read one document or section each, and every filed finding was
checked against the code again before filing.

## SHAs read

| Repository | Ref | SHA | Use |
|---|---|---|---|
| agent-harbor/agent-harbor | `origin/agents` at start | `e6e2e741a2737f44754b779569f06912d4ad78c5` (`@e6e2e741a2`) | specs and code; every citation |
| agent-harbor/agent-harbor | `origin/agents` at de-dup | `70a2eb2caeb7b07efe89ff055d4f3b8b52e77ac0` | `issues/` search only |
| agent-harbor/agent-harbor | `origin/audit/ah-top-4b-1210`, `origin/audit/ah-top-6a-1210`, `origin/audit/ah-top-6b-1210` | branch tips at de-dup | `issues/` search only |

Every `path:line` below is at `@e6e2e741a2` unless stated otherwise.

Classifications: IMPLEMENTED, DIFFERS, MISSING, UNSPECIFIED (ledger only),
CONTRADICTS. The counts are of statements checked. Several statements often
lead to one defect, so a count can be higher than the number of issues.

## Summary

| Document | Statements | impl / differs / missing / unspec / contradicts | Issues filed |
|---|---|---|---|
| specs/FS-Snapshots/FS-Snapshots-Overview.md, lines 1-405 | 67 | 57 / 9 / 0 / 7 / 2 (5 already recorded, 2 planned, 1 not checked) | 2 |
| specs/FS-Snapshots/FS-Snapshots-Overview.md, lines 406-863 | 71 | 46 / 11 / 1 / 8 / 2 (6 already recorded, 1 not checked) | 3 |
| specs/FS-Snapshots/Git-Based-Snapshots.md | 71 | 34 (+3 partial) / 25 / 6 / 8 / 3 (4 already recorded) | 3 |
| specs/Formal/Agent-Session-Supervision/README.md | 63 | 54 / 2 / 1 / 4 / 1 | 1 |

## Issues filed

| # | Issue | Class | Severity |
|---|---|---|---|
| 1 | `issues/2026-12-10-git-provider-cleanup-reports-a-failed-worktree-removal-as-success-so-the-durable-cleanup-record-is-deleted-and-the-worktree-leaks.org` | DIFFERS | medium |
| 2 | `issues/2026-12-10-automatic-git-snapshots-capture-git-ignored-files-such-as-env-secrets-into-a-shadow-repository-the-spec-says-excludes-them.org` | DIFFERS, security, owner decision | medium |
| 3 | `issues/2026-12-10-the-git-snapshot-provider-spec-describes-refs-ah-namespaces-a-per-session-index-and-configuration-keys-the-provider-does-not-have.org` | DIFFERS, owner decision | low-medium |
| 4 | `issues/2026-12-10-the-fs-snapshots-and-working-copy-configuration-keys-and-their-environment-variables-never-choose-how-a-workspace-is-prepared.org` | DIFFERS | medium |
| 5 | `issues/2026-12-10-on-macos-agentharborfs-always-scores-70-for-auto-so-a-host-that-cannot-bring-it-up-never-falls-back-to-git.org` | DIFFERS | medium |
| 6 | `issues/2026-12-10-the-systemd-socket-unit-creates-run-agentharborfsd-root-root-0750-so-agent-harbor-group-members-cannot-reach-the-snapshots-daemon.org` | DIFFERS, security-relevant (fails closed) | medium |
| 7 | `issues/2026-12-10-native-linux-packages-and-the-portable-tarball-ship-the-snapshots-daemon-without-the-agentharborfs-fuse-host-it-spawns.org` | DIFFERS | medium |
| 8 | `issues/2026-12-10-check-snapshot-daemon-units-sh-always-fails-since-the-installer-stopped-restating-the-units-so-just-check-is-red-and-the-mount-namespace-guard-is-hidden.org` | DIFFERS | low-medium |
| 9 | `issues/2026-12-10-the-supervision-formal-model-claims-to-check-eventual-terminal-confirmation-but-no-property-of-it-does.org` | MISSING | medium |

## specs/FS-Snapshots/FS-Snapshots-Overview.md

### Lines 1-405 (Objectives through Provider Selection (Auto))

Checked: the trait and its types (`FsSnapshotProvider`, `ProviderCapabilities`,
`PreparedWorkspace`, `SnapshotRef`, `crates/ah-fs-snapshots-traits/src/lib.rs:33-625`),
the provider matrix and per-platform cells (`AgentHarborFsProvider::effective_mode`,
`detect_capabilities`), the shared selection (`provider_for`,
`crates/ah-fs-snapshots/src/lib.rs:181-325`), WARM1-WARM5 and the dev shell's
`CARGO_TARGET_DIR` (`nix/devshell.nix:866-887`), the § Configuration keys,
continuous-snapshot opt-in (`continuous_snapshots.rs`, `auto_snapshot.rs:376-477`,
`start.rs:15333-15357`), the retained-ZFS ownership rule (`zfs.rs:397-589`),
and the auto ranking.

Gaps:

| Lines | Statement | Class | Record |
|---|---|---|---|
| 264-275, 281-283 | `fs-snapshots` / `working-copy` keys and `AH_FS_SNAPSHOTS` / `AH_WORKING_COPY` select the strategy | DIFFERS | issue 4 |
| 390-392 | AgentHarborFS scores below Git when its host cannot be brought up (macOS) | DIFFERS | issue 5 |
| 390-392 | Same, Linux: scores 80 when the daemon socket exists without checking FUSE | DIFFERS | existing: `issues/2026-11-21-agentharborfs-scores-80-for-auto-on-linux-when-the-snapshots-daemon-socket-exists-without-checking-that-fuse-can-mount.org` |
| 123, 134-138 | macOS FUSE is used when `--fs-snapshots agentharborfs-fuse` names it; `ah branch create`/direct launches refuse it ("only available on Linux/Windows", `crates/ah-cli/src/agent/workspace.rs:1266-1281`); only `ah sandbox` honours it | DIFFERS | over the cap (low; experimental transport) |
| 382, 402 | Auto picks for the requested working-copy mode; under InPlace never a user-space-mount provider. `provider_for(path)` takes no mode (`lib.rs:313-325`), so `ah agent fs snapshot --fs-snapshots auto` can pick AgentHarborFS and fail "Unknown AgentHarborFS workspace cleanup token" | DIFFERS | over the cap (low) |
| 404 | Diagnostics in `ah doctor` (no such command; `ah health`, `ah agent fs status`) | DIFFERS (text) | over the cap (low) |
| 273 | TOML keys under `[fs]`; they are top-level in code and in `specs/Configuration.md:5117-5121` | DIFFERS (text) | noted in issue 4 |
| 266 vs 133, 137 | The value list omits `agentharborfs-fuse`, `-interpose`, `-fskit`, which lines 133/137 and the code require | CONTRADICTS | noted in issue 4 |
| 264 | "Both default to `auto`"; the direct launchers default to `in-place` (`specs/CLI/direct-launchers.md:14`), `ah agent start` / `ah branch create` to `isolated` | CONTRADICTS (cross-spec) | noted in issue 4 |
| 15-16, 97, 231 | Path-preserving view on macOS/Windows and for an interpose launch | DIFFERS | existing: `issues/2026-11-29-a-direct-agentharborfs-kernel-transport-launch-preloads-the-interpose-shim-unbound-so-the-agent-cannot-list-a-directory.org`, `issues/2026-11-29-a-direct-agentharborfs-interpose-launch-runs-its-agent-unbound-in-the-daemons-branch-view-instead-of-bound-at-the-source-path.org` |
| 97 | A daemon-started agent runs at the source path | DIFFERS | existing: `issues/2026-10-12-a-daemon-started-agent-in-a-zfs-branch-runs-at-the-clone-path.org` |
| 127-130 | Every consumer uses the one selection (session views) | DIFFERS | existing: `issues/2026-11-20-session-views-select-only-zfs-and-never-agentharborfs-or-btrfs.org` |
| 213-218 | Launchers trust a foreign `IN_NIX_SHELL` | DIFFERS | existing: `issues/2026-10-29-dev-shell-launchers-trust-any-in-nix-shell-so-a-host-home-launch-from-a-foreign-nix-shell-builds-cold.org` |
| 176-184 | WARM3 reclamation (leaks) | DIFFERS | existing: `issues/2026-10-18-…`, `2026-10-27-…`, `2026-11-17-agentharborfs-fuse-leaks-…`, `2026-11-29-an-unsandboxed-direct-agentharborfs-launch-…` |
| 398 | Fall back to Worktree "with a diagnostic" | DIFFERS | existing: `issues/2026-10-13-a-failed-zfs-branch-falls-back-to-a-git-worktree-silently-and-defeats-path-preservation.org`, `issues/2026-10-30-an-isolated-working-copy-launch-degrades-to-in-place-…` |
| 140-150 | Devcontainer and VM-guest selection | not filed: planned (WA3g `planned`, WA3m, `milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org:2344-2366, 2645-2677`) | Status-line correction below |

Not checked: line 10 (local/remote parity over SSH; too general to pin to
code); the ZFS dataset-root bind detail of line 97 (owned by
`specs/CLI/snapshot.md`, needs a runtime check); WARM5 in the macOS and
Windows sandbox environments.

### Lines 406-863 (Workflow Overview through Security)

Checked: ZFS resource reconciliation and `ah gc zfs-snapshots`
(`crates/ah-cli/src/gc.rs`), the FUSE-mount reaper
(`crates/ah-fs-snapshots-daemon/src/fuse_manager.rs`), the provider directory
layout, daemon architecture and socket paths (`ah-domain-types/src/workspace.rs`,
`client.rs`, the systemd and OpenRC units), helper-binary resolution and its
packaging rule, development mode and test-daemon selection
(`scripts/check_test_daemon_selection.py`, `scripts/run-test-suite.sh`,
`dev-bin/cargo`), mount visibility, environment overrides, ZFS legacy
mountpoints, operational notes and security.

Gaps:

| Lines | Statement | Class | Record |
|---|---|---|---|
| 600-605 | Socket `root:agent-harbor 0660` in a `root`-owned `0750` directory that admits the group (systemd unit leaves it `root:root`) | DIFFERS | issue 6 |
| 651-657 | The packaged daemon ships every helper beside itself (nfpm packages and tarball lack `agentharborfs-fuse-host`) | MISSING | issue 7 |
| 820-829 | `scripts/check-snapshot-daemon-units.sh` enforces the no-private-mount-namespace rule (it always exits 1) | DIFFERS | issue 8 |
| 456-471 | `ah gc zfs-snapshots` selects by name patterns and `--include-branch-clones`; code selects by `ah:` lifecycle properties, the flag is accepted and ignored (`gc.rs:1672-1678`) while the report still tells the user to pass it (`gc.rs:3097`); `specs/CLI/gc.md` agrees with the code | DIFFERS + CONTRADICTS | over the cap (low) |
| 466-468 | `--min-age-hours 0` releases a snapshot with no parseable creation time; code keeps it protected (`gc.rs:2871-2886, 2381-2386`) | DIFFERS | over the cap (low) |
| 533-551 | Directory layout: Btrfs snapshots are siblings of the repository (`btrfs.rs:489, 519`), AgentHarborFS runtime under `$XDG_RUNTIME_DIR` | DIFFERS | over the cap (low; ZFS row already recorded, below) |
| 515 | Git refs `refs/ah/sessions/…`, `refs/ah/branches/…` | DIFFERS | folded into issue 3 |
| 479-508 | The startup reaper treats an existing mount-point path as a live mount (`fuse_manager.rs:2079, 2112-2114`), so an unmounted directory leaves `status.json` non-terminal | DIFFERS | over the cap (low) |
| 600-620 | Linux FUSE mount `/run/user/{uid}/agentharborfs`; on-demand mounts are `agentharborfs-<hash>`, and the reaper only matches `agentharborfs-*` | DIFFERS | over the cap (low) |
| 683-685 | macOS interpose socket `$XDG_RUNTIME_DIR/agentharborfs-interpose/agentharborfs.sock`; code uses `…/agentharborfs-interpose-sessions/agentharborfs-driver-XXXX/agentharborfs.sock` or `/tmp/agentharborfs-interpose` | DIFFERS | over the cap (low) |
| 687-691 | Windows `\\.\AgentHarborFS\branches\{id}` and control path; code and `specs/AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md` use `%LOCALAPPDATA%\AgentHarbor\agentharborfs` and drive letters | CONTRADICTS + DIFFERS | over the cap (low) |
| 535-551 | ZFS clone mountpoints under `/tmp/ah-zfs-clones` | DIFFERS | existing: `issues/2026-10-27-ah-gc-zfs-snapshots-destroys-a-clone-but-leaks-its-mount-point-directory.org`, `issues/2026-10-25-a-surviving-but-unmounted-zfs-clone-makes-dormant-resume-fail.org` |
| 739-751 | `ah` never runs the checkout's test-daemon script | DIFFERS | existing: `issues/2026-11-17-ah-autostarts-the-snapshots-daemon-with-the-checkouts-test-daemon-script.org` (decided, not implemented) |
| 856-863 | Operational notes (worktree leftovers, concurrency, fallback, no in-place mutation) | DIFFERS | existing: `issues/2026-11-02-the-macos-sandbox-stand-in-…`, `2026-11-12-ah-claude-agentharborfs-on-linux-uses-one-global-mount-point-…`, `2026-10-30-…`, `2026-11-01-managed-launches-nondeterministically-run-in-place-…` |
| 471-473 | Reaper consults metadata (branch snapshots without rows) | DIFFERS | existing: `issues/2026-10-18-zfs-branch-snapshots-with-no-branch-workspace-row-are-never-reaped.org` |

Not checked in depth: § State Persistence Integration (425-433, overlaps
`specs/State-Persistence.md`), § Platform Strategies (522-531), § Integration
with Agent Time-Travel (518-520); the NixOS `services.agent-harbor` module
(lives outside this repository, in the nixpkgs fork, per 172e79376f).

## specs/FS-Snapshots/Git-Based-Snapshots.md

Checked against `crates/ah-fs-snapshots/src/git.rs` (`GitProvider`),
`crates/ah-core/src/session_workspace_cleanup.rs`,
`crates/ah-cli/src/agent/workspace.rs` (`ah agent workspace cleanup`),
`crates/ah-cli/src/agent/launch_wait.rs` and `launch_worktree.rs`
(launch-owned worktrees), `crates/ah-rest-server/src/auto_snapshot.rs`.

The design sections (Terminology, Shadow Repository, Capturing a Snapshot,
Writable Workspaces, Configuration Keys, Mapping, CLI Diagnostics) describe a
provider that does not exist; the session-cleanup sections (§ Task session
worktrees, § Launch-owned worktrees) match the code except for the cleanup
result.

| Lines | Statement | Class | Record |
|---|---|---|---|
| 130-133, 135-140 | A failed removal keeps the obligation; the record is deleted only after success | DIFFERS | issue 1 |
| 63-65, 193, 197 | Untracked capture is opt-in and excludes ignored files (automatic snapshots capture ignored files with `git add --all --force`) | DIFFERS, security | issue 2 |
| 22-24, 28-36, 61, 74-80, 84, 195-201, 208, 214-215, 219 | `refs/ah/…` namespaces, a shadow per project in `.git`, `index-<sid>`, incremental chain, `git.includeUntracked`/`worktreesDir`/`shadowRepoDir` under `[fs]`, `ah doctor`, `ah session info` | DIFFERS / MISSING | issue 3 |
| 51, 190 | Refuse a snapshot during `rebase`/`merge`/`bisect`; abort on unmerged entries. `detect_repo_state` (`git.rs:858-893`) only fills capability metadata (`git.rs:847-848`); capture never consults it | MISSING | over the cap (low-medium) |
| 28, 43, 188 | Each snapshot is O(changes). Every capture re-reads `HEAD` into a fresh index and runs `git add` over the tree (`git.rs:1344-1374`) | DIFFERS | over the cap (low-medium) |
| 101 | Read-only seek checkout uses `git worktree add --detach --locked`; the code does not lock it, and any `cleanup()` releases every read-only mount the instance tracks (`cleanup_readonly_mounts`, `git.rs:1606-1630`) | DIFFERS | over the cap (low) |
| 109 | Cleanup removes the session's worktrees; it also runs `git worktree prune` on the user's repository (`git.rs:2112-2119`), which can drop the user's own stale-but-wanted registrations | DIFFERS | over the cap (low) |
| 84 | `git branch --force refs/ah/branches/<sid>/<name>` would create `refs/heads/refs/ah/...` (git semantics) | CONTRADICTS (spec error) | over the cap (low) |
| 55 | Fast path `ls-files -m` misses staged-but-unmodified changes (git semantics) | CONTRADICTS (spec error) | over the cap (low) |
| 30 vs Overview 533-551 | Default shadow location `.git` vs the Overview's provider layout | CONTRADICTS | folded into issue 3 |
| 116-157 | Session-end removal of task-session worktrees | — | existing: `issues/2026-11-13-a-stopped-or-interrupted-session-loses-its-git-worktree-at-session-end-and-at-daemon-restart.org`, `issues/2026-11-02-a-git-worktree-launched-through-ah-task-is-removed-by-nobody.org` |
| 158-184 | Launch-owned worktree removal | — | existing: `issues/2026-11-02-the-macos-sandbox-stand-in-and-a-sandboxed-agent-start-still-leave-their-git-worktree-in-narrow-cases.org`, `issues/2026-11-18-a-git-snapshot-sandbox-runs-in-a-cached-worktree-the-repository-does-not-list.org` |

## specs/Formal/Agent-Session-Supervision/README.md

Checked against `AgentSessionSupervision.tla`, the 20 `*.cfg` files beside it,
and the runner (`ModelSuite::CASES` and the `model_check` binary of the
supervision crate; `m0_baseline.rs:1188-1222`, which compares the registered
cases with the `.cfg` files on disk). TLC was not run: each Pass/Fail is
checked structurally (the operator exists, the cfg lists it, the negative
cfg flips the stated constant, a violating path is reachable by reading the
actions). Matches: every named invariant and property exists and sits in the
cfg the README names; each negative cfg flips its constant; the 15 expected
outcomes in `ModelSuite::CASES` equal the README table; the runner's pinned
`tla2tools` 1.7.2 hash equals the Nix `fetchurl` hash; exit codes 12/13, exact
`Error:` lines, lasso check, isolated temp directories, per-case logs and the
JSON report are as described; the `cargo run` commands and the stated bounds
match; `specs/Public` is a symlink to `.`, so the runner's paths resolve.

| Lines | Statement | Class | Record |
|---|---|---|---|
| 19, 32-33, 43-44 | "eventual AH confirmation after valid terminal evidence is durably available" is checked. No leads-to property goes from pending terminal evidence to `status = "terminal"` (`tla:1308-1326`); `ContinuitySatisfied` (`tla:1286-1289`) already holds once `desired` is terminal | MISSING | issue 9 |
| 73-75, 104 | `NegativeDuplicateChild` "proves retry cannot allocate a second fork child". `CommitTargetIntent` sets `childCreations` to the constant 1 (`tla:873-874`) and only the mutation action `DuplicateChildCreation` (`tla:879-888`) makes it 2, so a real re-creation would leave `ForkCreatesAtMostOneChild` green (the same kind of tautology 2274fdce04 fixed for `ForkPreservesParent`) | DIFFERS | over the cap (low-medium) |
| 79-81 vs 29 | Approval is never a fair internal action and no agent or recovering supervisor can create it. The weakly fair `CommitTargetIntent` (`tla:863-868`, fairness at `tla:1143`) creates the fork child as `ReadyObligation`, which already has `prerequisiteApproved`, a ready prerequisite and a lease (`tla:102-116`), also for an agent-initiated fork; `PrerequisitesGateExecution` is then vacuous for the child | CONTRADICTS | over the cap; owner question below (inherited approval may be intended) |
| 28, 99 | "no accepted output from an invalid lease or epoch" is a checked property. `unauthorizedOutputAccepted` becomes TRUE only when `EnforceFencing` is FALSE (`AttemptPublish`, `tla:510-517`), so `NoUnauthorizedOutputAccepted` holds by construction in every positive configuration; removing the epoch check from `CanPublish` (`tla:182`) would keep the suite green | DIFFERS (weak) | over the cap (low) |

Related records: the `Launch`-while-running guard (fixed 2e7a06e598, issue
closed in 4958b04c6b); the `ForkPreservesParent` tautology (fixed 2274fdce04);
the missing negative control for the `Launch` guard is planned
(`milestones/Agent-Session-Supervision.milestones.org:2696`). Not checked: the
Rust runtime's correspondence to the model's actions; the README claims no
symbol-level mapping and the refinement map is planned
(`milestones/Agent-Session-Supervision.milestones.org:3357`).

## Status-line corrections

FS-Snapshots:

- `specs/FS-Snapshots/FS-Snapshots-Overview.md:207-211` says the sandbox
  allowlist does not yet carry `CARGO_TARGET_DIR` and MUST be extended. It
  does on Linux since 5ae5294681 (`sandbox_parent_env_is_allowed`,
  `crates/ah-cli/src/agent/start.rs:5094-5110`, tested at
  `start_tests.rs:4225-4246`); macOS/Windows sandbox environments not traced.
- `FS-Snapshots-Overview.md:140-150` (devcontainer and VM-guest selection)
  reads as current behaviour; it is planned (WA3g, WA3m). The code has only
  `marked_devcontainer()` (`crates/ah-fs-snapshots/src/devcontainer_daemon.rs:35-41`).
- `FS-Snapshots-Overview.md:828`: the claim that the check script enforces the
  unit rule is stale (issue 8).
- `FS-Snapshots-Overview.md:514` says the Git provider uses `git stash create`;
  it does not. `:421` cites a `GitConfig` type that does not exist
  (`GitProvider::with_config(shadow_repo_dir, worktree_dir, include_untracked)`).
- `milestones/MVP.status.md:266-297` marks the Git provider's per-session
  index, its configuration options and ref/shadow cleanup done and names a
  crate `ah-fs-snapshots-git` that no longer exists.
- Issue record, not a spec: `issues/2026-11-20-ah-sandbox-ranks-snapshot-providers-with-its-own-cascade.org`
  is still `open`, but `crates/ah-cli/src/sandbox.rs:4931-4958` now uses the
  shared selection.

Formal:

- `milestones/Agent-Session-Supervision.milestones.org:330-331` says Java 21
  and TLA+ Tools 1.7.2 are pinned in the Nix and Windows development
  environments. `scripts/windows-devenv/` holds only `python-tools` and
  `toolchain-versions.env`, `repro.nim` has no TLA+/Java, `m0_baseline.rs:1179-1187`
  says the Windows half was deliberately not carried, and the Nix dev shell
  uses an unversioned `pkgs.jre_headless` (`nix/devshell.nix:256`). The same
  file's `:440` lists `scripts/windows-devenv` as the pinned Windows Java/TLA+
  scripts; they are gone.

## Unspecified behaviour noticed

FS-Snapshots:

- The retained-ZFS "only an owned dataset" check runs client-side in planning
  (`zfs.rs:579-589`); inside an agent sandbox the plan is built by the
  sandboxed process (`crates/ah-snapshot-service/src/lib.rs:404-426`) and the
  privileged daemon does not re-check it. Whether the daemon must enforce it
  is unstated (security-relevant).
- `AH_SNAPSHOT_PROVIDER` overrides the hook's own `--fs-snapshots <provider>`
  (`crates/ah-cli/src/agent/fs.rs:609-622`); the precedence is unstated.
- `--fs-snapshots disable` with an isolated working copy refuses preparation
  (`workspace.rs:1351-1354`) rather than preparing an unsnapshotted copy.
- `ah snapshot create` and the AgentHarborFS transport label honour the
  configured `fs-snapshots` (`snapshot_cmd.rs:356-358`,
  `start_launch_workspace.rs:165-170`) while preparation does not (issue 4).
- The client's third socket fallback, the legacy
  `$XDG_RUNTIME_DIR/agentfsd[/suffix]/ah-fs-snapshots-daemon`
  (`crates/ah-fs-snapshots-daemon/src/client.rs:63-79, 144-153, 222-236`).
- The dev-mode workspace id uses `DefaultHasher` truncated to 32 bits
  (`crates/ah-domain-types/src/workspace.rs:175-181`), whose algorithm is not
  stable across Rust releases; `print-socket-path` masks it.
- `remove_zfs_temp_mountpoint` uses recursive `remove_dir_all` on a destroyed
  clone's mount directory under `/tmp` (`gc.rs:2918-2930`); the spec says
  `rmdir`.
- Dev-mode `--unrestricted` is decided by the socket path's spelling only
  (`server.rs:4262-4264`).
- The FUSE reaper's liveness test is a substring match over `/proc/*/cmdline`
  and it then lazy-unmounts and removes a mountinfo path as root
  (`fuse_manager.rs:1986-2008`); a symlink swap between the check and the
  unmount is a narrow TOCTOU window (low).
- Undocumented variables: `AGENTHARBORFS_FUSE_RUNTIME_DIR`,
  `AGENTHARBORFS_INTERPOSE_RUNTIME_DIR`, `AGENTHARBORFS_INTERPOSE_RUNTIME_DIR_HINT`,
  `AH_FS_SNAPSHOTS_LOG_DIR`, `AH_DEPLOYMENT_ID`.
- Git provider: shadow repositories are never reclaimed (`ah gc` excludes
  `ah/git-shadows` on purpose, `crates/ah-cli/src/gc/agent_home_caches.rs:50-56`);
  cleanup derives the worktree path from the token and its own cache root, not
  from `--exec-path`; the commit message is `AH Snapshot: <label>`.

Formal:

- Initiators `manager` and `policy` (`tla:242, 825`) are not mentioned in the README.
- Admitted continuations are checked for liveness only from a
  developer-initiated initial state (`tla:298-307`).
- The fork path reuses the operation state `source_prepared` although it
  skips preparation (`tla:896-897`).
- `ContinuationLiveness.cfg`'s bounds (`MaxEpoch 2`, `MaxFailures 0`) are not
  described in the README's configuration section.
- The runner honours `AH_TLA_JAVA` and an optional repository-root argument;
  neither is documented.
- An agent request with `requestedExpansion` that is never admitted leaves the
  operation in `requested` for the rest of the run (`tla:820`); the README says
  such requests are "rejected" and the model has no rejection state.
