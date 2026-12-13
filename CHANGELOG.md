# Changelog

All notable changes to Agent Harbor are documented in this file.

The format is loosely based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Historically the project has relied on conventional-commit messages
as its primary changelog; this file is the consolidated, user-facing
view of the same history going forward.

## Unreleased

### Changed

- **Run at startup is now a setting.** Installing Agent Harbor registers the
  per-user startup service. That service starts the daemon at login only
  when `daemon.autostart` is `true` (`ah server autostart enable`), and
  otherwise exits without starting anything. `ah server autostart disable`
  turns the setting off and leaves the service installed. `ah login` does
  not change the setting. `ah server autostart status` reports the setting,
  the registration, who installed it, and the service's last run.
  `enable` no longer starts the service beside a daemon that is already
  running.
- The Home Manager, NixOS and nix-darwin modules now install that same
  service under the CLI's names, `agent-harbor-daemon.service` and
  `com.agent-harbor.daemon`, replacing `agent-harbor.service` and
  `org.nixos.agent-harbor`. If you never turned run at startup on, the
  daemon no longer starts at login after the upgrade: run
  `ah server autostart enable` once to keep that behaviour. See
  [Installing and Upgrading](docs/Installing-And-Upgrading.md#run-at-startup-and-the-renamed-startup-service).
- Continuous filesystem snapshots (one after every file-changing tool call,
  and the REST server's automatic per-event snapshots) are now **opt-in** on
  every launch path: they run only when `--fs-snapshots` or the
  `fs-snapshots` configuration key names a provider. `auto` (the default)
  still selects the provider that prepares isolated working copies, and
  `--fs-snapshots disable` now installs no snapshot hook at all. A retained
  ZFS snapshot is refused for a working directory that is only a
  subdirectory of a larger dataset (such as the user's home); the leak GC
  collects expired retained snapshots after each retained-snapshot
  allocation, so their collection no longer depends on a
  per-user `ah` daemon; and `ah gc zfs-snapshots --apply` destroys through
  the snapshots daemon and exits non-zero when any destroy fails. See
  [specs/FS-Snapshots/FS-Snapshots-Overview.md](specs/FS-Snapshots/FS-Snapshots-Overview.md#continuous-snapshots-are-opt-in).
- A provider set in the `fs-snapshots` configuration key (or
  `AH_FS_SNAPSHOTS`) now does opt a launch into continuous snapshots. Until
  now the launcher's own `--fs-snapshots auto` default masked it, so only
  the flag could turn them on.

### Added

- Phase-command consistency — the workflow phase commands now share one
  shape and one knob vocabulary. `ah research discover` is renamed to
  `ah research new` (with `ah research refine` unchanged), the research
  stopping flag `--until-complete` is unified to `--until-converged`, and
  `ah plan` gains the `new` / `refine` shape (bare `ah plan` == `ah plan
new`; `ah plan refine` drives an existing plan to its coherence gate,
  reusing the `ah implement --loop agentic` runtime). `--auto-answer`
  applies uniformly across all modes, including one-shot generation, via an
  on-demand Manager context. See
  [milestones/Phase-Command-Consistency.milestones.org](milestones/Phase-Command-Consistency.milestones.org)
  and the "Uniform command shape" note in
  [specs/CLI.md](specs/CLI.md).
- `ah plan` iterative mode — `ah plan` now drives a discovery →
  draft → review → fix loop instead of the prior single-pass
  generation. Architecturally the feature is a _prompt generator_:
  the CLI / TUI / WebUI substitute the goal and the iterations setting
  into the outer-agent prompt template
  (`ah-lib/workflows/iterative-planning/outer-agent.md`) and submit a
  standard task-creation request; the agent then runs the workflow
  itself using its built-in Read / Edit / Write / Bash / Task tools.
  No special REST `mode` discriminator, no TypeScript dispatcher, no
  external orchestrator loop. The behaviour is opt-in via
  `--iterations=auto` (the default) and can be forced back to the
  legacy single-pass behaviour with `--iterations=1`. The setting also
  propagates through `/plan` (workflow command). See
  [specs/Iterative-Planning.md](specs/Iterative-Planning.md)
  for the full surface and
  [milestones/Iterative-Planning.milestones.org](milestones/Iterative-Planning.milestones.org)
  for the implementation campaign (IP-M0 through IP-M14, plus the
  Architecture revision dated 2026-06-05).
- `ah plan --dry-run` short-circuit that resolves the inferred
  output path and parsed iteration mode without contacting any
  provider.
- TUI and WebUI Plan forms wired to the iterative mode, including
  live phase-transition events on the task detail page.

### Fixed

- An overloaded answer from the provider (`overloaded_error`, on an HTTP 429
  or 529) that carries a `retry_after` is now classified as a transient
  overload, not as the account's usage limit. The account is no longer held
  back, or switched away from, until a "reset" that was only a retry hint.
  The overload keeps the hint: the `Retry-After` header, else the body's
  `retry_after`.

### Security

- **Credential directories are now owner-only (0700)** (audit-mgr #638).
  A round-robin rotation, the account event log and a vault handover could
  create the credentials directory, or a directory under it, with the
  default mode (typically 0755). Any local user could then list it and read
  every account and agent name in `keys/<account>/<agent>.json`; the files
  themselves were already 0600. Each credential directory is now created
  with mode 0700 by `mkdir` itself, and an existing one of yours is
  tightened to 0700.

- **A credentials directory that belongs to another user is refused**, and
  left untouched:

  ```text
  IO error: refusing to use credential directory <path>: it belongs to uid <N>, not to this user (uid <M>), so it cannot be made owner-only (0700); change its owner or point `credentials.storage-path` at a directory of your own
  ```

  The common case is `sudo ah …` run while `HOME` (or `AH_HOME`) still
  points at your own directory. That used to chmod your directory and write
  root-owned files into it, which you could then no longer read. Run `ah`
  as yourself, or give the root run its own `credentials.storage-path`.

- **A credentials store on a filesystem that ignores Unix modes is
  refused** (for example a network share mounted with `dir_mode=0777`, or
  some FUSE filesystems), instead of being silently left open. A new
  directory fails with the first error below, an existing one with the
  second:

  ```text
  IO error: credential directory <path> was created with mode <mode> instead of 700; refusing to use it
  IO error: credential directory <path> has mode <mode> after it was set to 700
  ```
