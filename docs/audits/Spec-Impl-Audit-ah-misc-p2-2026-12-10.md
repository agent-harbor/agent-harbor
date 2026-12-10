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
| agent-harbor/agent-harbor | `origin/agents` at de-dup | `70a2eb2caeb7b07efe89ff055d4f3b8b52e77ac0`, then `3f2dea326cbfd3d554757886b72cf00d32616b91` before the last push | `issues/` search only |
| agent-harbor/agent-harbor | `origin/audit/ah-top-4a-1210`, `origin/audit/ah-top-4b-1210`, `origin/audit/ah-top-6a-1210`, `origin/audit/ah-top-6b-1210` | branch tips at de-dup | `issues/` search only |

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
| specs/Nix-Devcontainer/Devcontainer-Design.md | ~85 | ~45 (+~12 partial) / 10 / 4 / 7 / 2 (~10 already recorded or planned) | 1 |
| specs/Nix-Devcontainer/Devcontainer-Cache-Guidelines.md | 30 | 8 (+4 partial) / 0 / 4 / 6 / 3 (5 deferred) | 1 |
| specs/Nix-Devcontainer/Devcontainer-User-Setup.md | 31 | 19 / 9 / 1 / 4 / 0 (2 not gaps) | 1 |
| specs/Nix-Devcontainer/Devcontainer-Test-Suite.md | 31 | 3 / 4 / 3 / 1 / 3 (~10 deferred, rest manual recipes) | 0 |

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
| 10 | `issues/2026-12-10-the-reference-devcontainer-bind-mounts-the-hosts-agent-harbor-config-directory-read-write-so-code-in-the-container-can-rewrite-the-hosts-user-config.org` | DIFFERS, **security** | high |
| 11 | `issues/2026-12-10-ah-repo-check-never-tries-healthcheck-sh-and-runs-the-containers-health-script-on-the-host-when-the-dev-containers-cli-is-missing.org` | MISSING + DIFFERS | medium |
| 12 | `issues/2026-12-10-the-cache-guidelines-recommend-volumes-over-whole-cargo-m2-and-gradle-homes-which-hold-credentials-while-forbidding-credential-stores-as-caches.org` | CONTRADICTS, security, owner decision | low-medium |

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

## specs/Nix-Devcontainer/

Checked against `.devcontainer/` (`devcontainer.json`, `Dockerfile`,
`ah-healthcheck`, `scripts/`), `infra/devcontainer/reference/devcontainer.json`,
`packaging/devcontainers/` (nixos-base, ubuntu-base, nix-on-ubuntu-base,
agents-base and its hooks), `nix/sc28-devcontainer-images.nix`,
`.ah/devcontainer-recipe.toml`, the container entrypoint and its tests,
`crates/ah-cli/src/repo.rs` (`ah repo check`), `crates/ah-cli/src/health/`
(`ah health --caches`), `crates/ah-cli/src/agent/devcontainer_session_launcher.rs`,
`crates/ah-devcontainer/tests/reference_devcontainer.rs`, the Justfile and
`milestones/Nix-Devcontainer/Devcontainer-Design.status.md`. The bulk of
Devcontainer-Design.md § Requirements on a devcontainer definition (items 1-10:
shared entrypoint, daemon as `agent`, store and socket modes, restart and
give-up, no-new-privs, the unified launcher's options) is implemented as
specified and covered by the shell, NixOS and Docker entrypoint tests.

### Devcontainer-Design.md

| Lines | Statement | Class | Record |
|---|---|---|---|
| 20, 154, 414 | Config mounts read-only | DIFFERS, security | issue 10 |
| 18, 36, 132, 403 | Persistent volumes for `/nix` and the Nix DB. Family A's entrypoint lives in `/nix/store`, so a `/nix` volume would hide a new image's store; Family A declares none, the hybrid declares `/nix/store` without the DB, the repository's `devcontainer.json:62-81` has none (removed in 558716c74a), and the reference's image name is the deprecated hybrid alias | DIFFERS + CONTRADICTS | over the cap (medium-low) |
| 102 | Agent CLI list shared with `aiCodingAgents`; Family B and the hybrid hand-copy theirs, the hybrid installs `nixpkgs#amp` (an editor, `nix/tools.nix:1318`), Family B lacks agy, mcode, grok, windsurf | DIFFERS | over the cap (low-medium) |
| 80-91 | `BASE_FLAVOR=hybrid` yields a startable definition; its Layer 3 adds no `ah` or daemon, no `ah-enroll` sudoers rule, comments point to `vscode`, `devcontainer-recipe-hybrid.toml` does not exist | DIFFERS | over the cap (low) |
| items 2, 3, 6, 10 | The OCI starting-point launcher (`DevcontainerOciImageLauncher`, wired at `dependencies.rs:6964`) passes no `--user root`, no marker / `AH_FS_SNAPSHOTS`, and publishes a port | DIFFERS | over the cap (low-medium, medium confidence) |
| item 6 | With a carrier payload and no command, the entrypoint runs `ah server enrollment-agent` as root, not `ah-enroll` (`entrypoint:474-475`); the current launcher never takes this path | DIFFERS, security (low) | over the cap |
| 104, 168-170 | netrc, gh `hosts.yml` and SSH bridges | MISSING | over the cap (low); status-line correction |
| 413 | `ah health` checks Nix and gh/ssh readiness | MISSING | over the cap (low) |
| 35 + Test-Suite 291-310 | Host store sharing via a `file://` substituter pointed at the raw `/nix/store` bind (`setup-nix-substituters.sh:16-20`), which has no binary-cache metadata | DIFFERS | over the cap (low) |
| 38 | Thin entrypoint that sources the project devshell | MISSING | over the cap (low) |
| 101-102 vs 60-80 | Layer 2.5 "FROM Nix base, installs CLIs using Nix" vs Family B without Nix | CONTRADICTS | over the cap (low) |
| 11, 16, 34, 173, 405 | `docs/nix-devcontainer/` and `docs/agents/` | DIFFERS (dangling references) | over the cap (low) |
| 29, item 6 | UID-1000 account in Family B and the hybrid makes VS Code skip the UID remap, so `agent` (605) cannot write the bind-mounted workspace | DIFFERS | over the cap (low-medium, medium confidence) |
| 366 | Recipe `min_ah_version` is enforced; it is parsed and hashed, never checked | DIFFERS | over the cap (low); the refusal itself is `specs/Project-VM-Recipes.md:277` (ah-top) |
| 68-71 | Both flavours ship the `ah-enrollment-daemon` unit and a tini entrypoint | DIFFERS (wording) | over the cap (low) |
| 189-191 | Branching always works in a devcontainer | DIFFERS | existing: `issues/2026-11-21-a-container-wide-agentharborfs-daemon-cannot-serve-an-interpose-branch-of-a-checkout.org` |
| 186-188, 200 | No provider for the session workspace by default; environment from marker or fallback | — | existing: `issues/2026-11-21-the-in-guest-dispatcher-maps-auto-to-agentharborfs-by-guest-os-instead-of-by-execution-environment.org`; planned WA3g |
| item 5 | Entrypoint daemon on the persistent store, failure policy | IMPLEMENTED (fixed) | `issues/2026-11-21-the-devcontainer-entrypoints-run-the-agentharborfs-daemon-on-a-scratch-backstore-and-disagree-on-failures.org` |
| 416-423 | Testing and CI; the broken `test-devcontainer-agentharborfs-entrypoint` recipe (`Justfile:698-700`) | — | existing: `issues/2026-12-01-just-test-devcontainer-agentharborfs-entrypoint-builds-checks-with-an-empty-system.org`; CI deferred (status file deliverable 5, M7, M8) |
| item 6 | Passwordless sudo for `agent` | — | existing: `issues/2026-10-20-the-session-account-the-images-provision-has-passwordless-sudo.org` |

### Devcontainer-Cache-Guidelines.md

| Lines | Statement | Class | Record |
|---|---|---|---|
| 6, 29, 39, 63-64 | Whole `~/.cargo` / `~/.m2` / `~/.gradle` volumes vs no credential stores as caches; unscoped volume names | CONTRADICTS, security | issue 12 |
| 11-12 | Ownership aligned with the non-root user. On the default nixos flavour no layer creates `~/.cargo`, `~/.npm`, `~/.cache/pnpm`, `~/.cache/pip`, `~/go/pkg/mod`, so the volume mount points come up root-owned and `sync-cargo-caches` fails (Family B pre-creates them, `ubuntu-base/Dockerfile:171-183`) | DIFFERS | over the cap (medium, medium confidence: rests on Docker volume semantics, not run) |
| 51, 57 | Bazel/Buck2 caches under `/home/vscode`; the container user is `agent` | CONTRADICTS (with Devcontainer-Design.md item 6) | over the cap (low) |
| 13, 52, 58 | Cache keys verified for OS/arch/toolchain; gate sharing on mismatch | MISSING | over the cap (low) |
| 14 | Kill switch to disable cache sharing | MISSING | over the cap (low) |
| 45, 67-70 | Size limits, hit/miss metrics | MISSING | over the cap (low) |
| 21-59 (tests) | Per-manager tests | not filed: deferred (status file deliverable 5) | — |

### Devcontainer-User-Setup.md

The `AH_DEVCONTAINER_*` opt-in forwarding (`.devcontainer/devcontainer.json:83-98`)
matches §§ Optional Credential Forwarding and Security Notes and has a static
test.

| Lines | Statement | Class | Record |
|---|---|---|---|
| 76-83 | Entrypoint locations and host-side fallbacks of `ah repo check` | MISSING + DIFFERS | issue 11 |
| 82, 86-91 | `--json` always passed through `devcontainer exec`; exit codes 1 and 2 distinguished (`repo.rs:322-324, 374-379`) | DIFFERS | noted in issue 11 |
| 91 | Exit 2 when the devshell or toolchain is missing; `.devcontainer/ah-healthcheck:126-151` exits 1 (2 only without nix or `flake.nix`) | DIFFERS | over the cap (low-medium) |
| 108 | "flakes enabled" check; the script enables flakes itself first (`ah-healthcheck:27, 111`) | DIFFERS | over the cap (low) |
| 116 | Stable, parseable JSON; only `"` and newline are escaped (`ah-healthcheck:83-84`) | DIFFERS | over the cap (low) |
| 101 | `task-runner` details; from the devshell path it reports the shell banner (`ah-healthcheck:147`, `nix/devshell.nix:1088`) | DIFFERS | over the cap (low) |
| 70 | "Restart the container if you update environment variables"; `containerEnv` is fixed at container creation, so a restart keeps the old (possibly revoked) tokens; a rebuild is needed | DIFFERS, security (low-medium) | over the cap |
| 59 | The Nix store persists between rebuilds; no `/nix` volume since 558716c74a | DIFFERS | over the cap (see the Design `/nix` row) |
| 21 | "The setup script can create a `~/.netrc`"; no script in the devcontainer does (only the repo-root `codex-setup`, never run there) | DIFFERS | over the cap (low) |

### Devcontainer-Test-Suite.md

| Lines | Statement | Class | Record |
|---|---|---|---|
| 330-370 | Scenario 8: a cache-compatibility script in the entrypoint gates mounts; `AW_CACHE_COMPAT_OVERRIDE`; `compat:` fields in `ah health --caches`. None exists | MISSING | over the cap (medium); status file marks M4 shipped without it |
| 377-380 | `ah health --caches` prints the configured mounts; it lists existing well-known directories and misses the real binds `/nix/host-store`, `/host-cargo/registry` | DIFFERS | over the cap (low) |
| 28-34 | Scenario 1 removes `ah-nix-store`-style volumes; the real names are `agent-harbor-*`, so the "cold" run is warm | DIFFERS | over the cap (medium-low) |
| 38-60 | Scenario 1 works under `/work`, which `agent` cannot create and no volume holds | CONTRADICTS (internal) | over the cap (low) |
| 183-190 | Scenario 5's secret scan matches the words `secret`/`token`, which every warm cargo registry contains | CONTRADICTS (internal) | over the cap (low) |
| 236-271 | Bazel/Buck2 scenarios under `/home/vscode` | CONTRADICTS (with Devcontainer-Design.md) | over the cap (low) |
| assumptions | Base-image names (`nix-base`) are stale | DIFFERS | over the cap (low) |
| measurements, CI jobs | — | not filed: deferred (status file :83-85, M7/M8 pending :180-181) | — |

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

Nix-Devcontainer (`milestones/Nix-Devcontainer/Devcontainer-Design.status.md`):

- M3 (`:176`, `:67-68`) "shipped": only the env allowlist exists; the
  read-only mounts `:122` lists (`~/.netrc`, gh `hosts.yml`, `SSH_AUTH_SOCK`,
  `known_hosts`) are absent.
- M4 (`:72`, `:127`, `:177`): no nix-store volume, no maven/gradle/pipx,
  sccache or ccache volumes; the listed M4 tests (`:129`) do not exist;
  scenario 8's compatibility gating is not built.
- M5 (`:135`, `:178`) "shipped": no golden-JSON test, no exit-2 test, no test
  of the `devcontainer exec` or `just health`/`make health` paths; `:80` omits
  the host-direct fallback (issue 11).
- `:56-57` "All three variants align with `aiCodingAgents`": false for the
  Ubuntu and legacy-hybrid variants.
- M6 (`:60-66`, `:179`): the hook scripts are wired into no agent; no image
  writes `~/.claude/settings.json`, and the scripts read environment variables
  (`hooks/claude/on-tool-use.sh:29`) where Claude Code passes JSON on stdin.
- `:174` (M1) and `:3`: the old `agent-harbor-nix-base` name and a stale path
  with a space (`specs/Nix Devcontainer/`).
- `.devcontainer/Dockerfile:81-89` and `.ah/devcontainer-recipe.toml:16,34`
  still describe `ah-fs-snapshots-daemon` as the project's snapshot mechanism.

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

Nix-Devcontainer:

- The session launcher starts containers with `--network host` by default
  (`devcontainer_session_launcher.rs:168-183`), and relays
  `AH_DEVCONTAINER_EXTRA_ENV` verbatim (security-relevant, unstated).
- The daemon, running as `agent`, inherits `AH_BOOTSTRAP_PAYLOAD_BASE64` (the
  bootstrap JWT, single-use) from the entrypoint's environment.
- `ah-emit-session-moment` appends tool inputs to a world-readable
  `/tmp/ah-session-moments.jsonl` (latent: the hooks are unwired).
- Family B keeps `SKIP_GPG_CHECK` and `APT_REPO_URL` as runtime `ENV`.
- The repository devcontainer bind-mounts the whole host `/nix/store`
  read-only into a container that receives forwarded tokens, and sets
  Copilot auto-approve (`devcontainer.json:33-35, 65`).
- `.devcontainer/ah-healthcheck` adds an `optional` field per check, ignores
  unknown arguments, and evaluates `AH_HEALTHCHECK_MIN_FREE_GB` inside `(( ))`
  (arithmetic expansion of a caller-controlled value).
- Unset `AH_DEVCONTAINER_*` variables still define the in-container names as
  empty strings.
- pnpm's content store defaults to `~/.local/share/pnpm/store`, not the
  `~/.cache/pnpm` the volume covers (medium confidence).

## Questions for the owner

1. Git automatic snapshots (issue 2): must a restore see git-ignored files? If
   so, how are secrets kept out of the never-reclaimed shadow repository; if
   not, should automatic snapshots use the provider default scope?
2. Git provider design (issue 3): adopt the shipped design (no ref chain,
   cache-dir shadows, no user configuration) in the spec, or build the
   specified one? Is `git.includeUntracked` meant to be user-reachable?
3. Cache guidelines (issue 12): persist whole `~/.cargo`/`~/.m2`/`~/.gradle`
   homes, or only their cache subdirectories?
4. Formal model (ledger, C3): does a fork child inherit its parent's approved
   prerequisite by design? If so the README should say so; if not, the model
   should start the child unapproved.
5. FS-Snapshots: must the privileged snapshots daemon itself re-check the
   "only an owned dataset" rule for retained ZFS snapshots, given that a
   sandboxed process builds the plan?
6. Should the reference devcontainer (issue 10) mount the config directory at
   all, or only named credential files read-only?

## Extra gaps over the caps

Every row marked "over the cap" above is a DIFFERS, MISSING or CONTRADICTS
finding not filed because of the 12-issue limit. The ones most worth filing
next: scenario 8 cache-compatibility gating missing (Test-Suite 330-370,
medium); root-owned cache volumes on the default nixos flavour (Cache
Guidelines 11-12, medium, needs a run); the `/nix` volume statements that
cannot hold with Family A (Design 18, 36, 132, 403; User-Setup 59); the OCI
starting-point launcher skipping items 2, 3, 6, 10; the Git provider's missing
in-progress-operation refusal (Git-Based 51, 190); the Formal duplicate-child
control that cannot see a real re-creation (README 104); and the stale `ah gc
zfs-snapshots` text (Overview 456-471).

## Out-of-scope candidates

| Finding | Owning group |
|---|---|
| `test_session_supervision_windows_atomic_tool_cache_publication` (`m0_baseline.rs:1258-1327`, `#[cfg(windows)]`) reads four `scripts/windows-devenv/*.ps1` files that no longer exist, so it fails on Windows | Agent-Session-Supervision milestones / Windows dev environment (ah-top) |
| `specs/Agent-Session-Supervision.md:2867-2869` (§12.4) lists only the older five negative controls | ah-top (Agent-Session-Supervision.md) |
| `specs/Agent-Session-Supervision.md:2819` (§12.3) requires `AuthorizedTerminalRequested ~> SessionTerminal` (context for issue 9) | ah-top |
| Recipe `min_ah_version` driver refusal (`specs/Project-VM-Recipes.md:277`) | ah-top |
| Devcontainer detection order and the `host` override (`specs/CLI-FS-Snapshot-Provider-Selection.md` § Inside a devcontainer) | ah-top |
| `ah branch create --exec` confinement in an interpose branch (`issues/2026-11-20-a-second-process-cannot-be-bound-to-an-existing-agentharborfs-interpose-branch.org`) | ah-ahfs |
| WinFsp path truth (`specs/AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md`) | ah-ahfs |
| Direct launchers' `in-place` working-copy default (`specs/CLI/direct-launchers.md:14`) and `ah review`'s default (`issues/2026-09-26-review-working-copy-default-documented-three-ways.org`) | ah-cli |
| Windows interpose refused when named (`rest_branch_cmd.rs:1098-1110`; planned WA3d) | ah-top (Workspace-Repositories.md) |
| The NixOS `services.agent-harbor` module socket settings (outside this repository) | Nix packaging / nixpkgs fork |

## Not read, and why

Everything in scope was read. Not verified at runtime (by rule: no builds or
runs): TLC outcomes, Docker volume ownership and UID remapping, systemd's
directory creation (issue 6 rests on its documented behaviour), package
contents (issue 7 rests on the build scripts). Sections read but not audited
in depth: FS-Snapshots-Overview § State Persistence Integration (425-433),
§ Platform Strategies (522-531) and § Integration with Agent Time-Travel
(518-520).
