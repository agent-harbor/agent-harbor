# Changelog

All notable changes to Agent Harbor are documented in this file.

The format is loosely based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Historically the project has relied on conventional-commit messages
as its primary changelog; this file is the consolidated, user-facing
view of the same history going forward.

## Unreleased

### Breaking changes since 0.6.17

- **On Linux, a folder of root's in your own home now stops sandboxed
  launches.** When a sandboxed launch must create Agent Harbor's
  configuration or state in your home (`~/.config/agent-harbor`,
  `~/.local/share/agent-harbor`, `~/.local/state/agent-harbor`) and a folder
  on the way belongs to root, often `~/.local` or `~/.local/state` after a
  command run with `sudo`, the launch is refused; it went on with a warning
  before. The refusal names the path that could not be made, which may not
  exist yet. Give back to your account the first folder inside your home
  folder on that path that belongs to root (`ls -ld` shows the owner), for
  example `sudo chown -R "$(id -u):$(id -g)" ~/.local`. Never do this to a
  folder above your home folder.
- **A sandbox job's `workingDirectory` must lie below a workspace root.**
  By default the only root is the home of the server's account, without
  folders that begin with a dot and without `~/bin`. To allow other
  folders, name them in `sandbox-jobs.workspace-roots` in the host's
  configuration and restart the server. A refused folder answers `400`
  and names the field. The variables in a job's request reach the job's
  command only.
- **A repository can no longer place its semantic index outside `.ah/`.**
  Another `semantic-index.db-path` in a repository's own configuration is
  ignored and reported; your own configuration may still name any place.
- **Unsigned extensions: a repository's `allow` alone now reads `warn`.**
  Set `[extensions.trust] unsigned = "allow"` in your own configuration if
  you want it. An extension's name may hold only ASCII letters, digits,
  `-` and `_`, up to 64 characters.
- An installed Extension is found by its name alone: its folder in the store
  has the name in its manifest and is no link. Copy the folder of a linked
  Extension there, or make the whole store a link.
- The settings an Extension's setup has stored are left out, with a warning,
  while the Extension store has an entry of its name that is not used or
  cannot be read. The warning says what is wrong and, for an entry that is not
  used, how to put it right or remove it. A launch in which the Extension is
  enabled is refused, unless its entry is not used and a built-in has its name.
- `ah extensions remove <name> --purge` fails and changes nothing when it
  cannot delete the Extension: the Extension store has only an entry of the name
  that is not used, the store cannot be read, or the name has a version or is
  not an Extension's name. The error says why, and where the store is. Delete an
  entry that is not used there.
- **An approved connector call keeps no files.** An approved connector call
  runs with a private home and temporary folder; files it writes there are not
  kept after the call.
- **A running session may not see later changes to files in your home.** A
  running session may not see changes made from outside it to files in your
  home, except in the workspace, the agent's own directories, the shared build
  caches and the paths named with `--mount-rw`; start a new session to see them.
- **Linux packages have a new signing key.** An APT or DNF/YUM host set up
  with 0.6.19 or earlier does not trust it and stops receiving updates, with
  a signature warning or error. Run the install script once more: it sets up
  the new keyring and upgrades Agent Harbor.
- **The cloud setup scripts are gone** from the root of the Agent Harbor
  repository: `claude-code-setup`, `claude-code-session-start`,
  `codex-setup`, `copilot-setup`, `goose-setup`, `jules-setup`,
  `open-hands-setup` and the helpers only they used. This concerns you if a
  cloud environment of yours clones the repository and runs one of them.
  There is no drop-in replacement. To keep them for now, clone the last tag
  that has them: `git clone --branch v0.6.19 ...`. The new way is an
  environment declared in `.agents/cloud-environments.toml`, which needs a
  published Reprobuild bundle;
  `ah cloud env render <environment> --service <service>` prints what one
  service needs (`claude`, `codex`, `cursor`, `copilot` or `antigravity`). See
  [Cloud Environments](specs/Cloud-Environments.md).
- **Google Jules is no longer supported**; Google shuts it down on
  2026-12-31. The `cloud-jules` agent type is gone and `--cloud` is refused
  for Gemini. A configuration that still lists `cloud-jules` in
  `llm-proxy.direct-agents` keeps loading.
- **`ah enroll` is now `ah login`**, also for an unattended host
  (`ah login --bootstrap-token-file`).
- **`ah extras` is now `ah extensions`**, and the REST routes under
  `/api/v1/extras` are under `/api/v1/extensions`. A task request that sends
  `extras` is refused; send `extensions`.
- **`AH_INSECURE_TLS` is ignored.** For a server with an internal or
  self-signed certificate, set `ca_cert_file` to the path of the CA's PEM
  file under `[servers.<name>]` in your configuration.
- **Telemetry export settings in a repository's `.agents/config.toml` are
  ignored.** Set them in your own configuration.
- **`[sudo]` and `[sandbox.sudo]` in a workspace's or repository's
  configuration are ignored**, also in an execution profile
  (`[execution-profiles.<name>]`), with a warning that names the key and the
  layer. This holds for `.agents/config.toml`, `.agents/config.user.toml`,
  `.agents/workspace.toml` (enrolled or not) and the workspace's and
  repository's settings in the database. `ah agent start`, the only command
  that takes `[sudo]` from a file, takes it from your own, the system's or
  the managed file or `--config`, and from your organization's or team's
  settings. The flags and the `AH_SUDO_*` variables work as before. See
  [Configuration](specs/Configuration.md#sudo-section).
- **`sandbox.sudo` of an execution profile merges apart from the rest of
  `sandbox`.** A later layer or override that sets another key of `sandbox` no
  longer removes it; an empty `sandbox.sudo` does.
- **A published execution profile that allows sudo commands must be published
  again.** Its launches are refused until then, because the old revision does
  not record where the setting came from. The server names each such profile
  in its log when it starts. Then move its bindings to the new revision.
- **After the upgrade, end the running sessions that may use sudo and start
  them again.**
- **A REST request may allow sudo commands only for a person who may publish
  an execution profile in that team.** A session, a schedule and a request to
  a server without REST authentication may not, and `POST /api/v1/sessions`
  accepts no such setting. Publish a profile that allows them and name it, or
  use `ah agent start`. See [The origin of sudo
  settings](specs/Execution-Profiles.md#the-origin-of-sudo-settings).
- **A session that a server starts does not use `[sudo]` of your
  configuration.** Set it in an execution profile of your organization's or
  team's settings and name that profile in the task; a server reads no profile
  from your file. The server says so once, in its log and the session's, when
  it starts a session while `[sudo]` allows commands.
- **A server no longer passes the `AH_SUDO_*` and `AH_NET_*` variables it was
  started with to its sessions.** This includes `AH_SUDO_BROKER_BIN`, so a
  session finds the broker next to `ah` or on `PATH`.
- **The install script has one route per host.** `--nix` is refused; on NixOS
  the script prints the module configuration to use. `--variant` accepts only
  `agent-harbor`.
- **Debian 11 is no longer supported.** Use Debian 12 or later.
- **Unsupported Linux sandbox settings are refused** with exit code 2, for
  example `debug = false` or `vm = false` under `[sandbox]`. Remove the
  setting; the session then runs without that restriction.
- **A repository's configuration only tightens the sandbox.** This concerns
  `.agents/config.toml` and `.agents/config.user.toml`. In a sandbox profile
  of yours they can no longer loosen a setting or change `extends`. They can
  no longer raise a limit or `tmpfs-size` above your value or the host's
  default, set `kind` (except `local` for a disabled profile), `image` or
  `vm-*`, or select a profile of kind `devcontainer` or `vm`. Such a launch is
  refused, and the message names the key; only a
  [security-critical key](specs/Configuration.md#security-critical-keys-and-the-monotonic-policy-floor)
  such as `debug` is limited to your value without a refusal, as before. Set the value in your own
  configuration file instead, as an `AH_SANDBOX_*` variable or with a flag; you
  choose the profile with `[sandbox] profile`, `AH_SANDBOX_PROFILE` or
  `--sandbox-profile`. A repository can still select any profile of kind
  `local`, also a wide one that you have defined, unless you or your
  administrator select one. To keep it from choosing, set `[sandbox] profile`
  in your own configuration file. See
  [Sandbox Profile Catalog](specs/Sandboxing/Sandbox-Profile-Catalog.md#resolution).
- **Cursor asks before it starts an MCP server.** To approve them all for a
  session, pass `--approve-mcps` to the agent after `--`.
- **The server refuses requests from web pages of other origins** that change
  something or open a live connection. List the origins you use in
  `AH_DAEMON_ALLOWED_ORIGINS`, separated by commas.
- **A workspace with a spending ceiling needs somebody who can approve
  spending**; without one it is refused. In its configuration, add a person
  under `[[org.people]]` with an account in `ah-user-ids`, and give them a
  role that `"spend.approve"` or `default` names under `[org.escalation]`.
- **`llm-api-proxy proxy` serves other machines only with client
  authentication.** With a `--host` other than a loopback address
  (`127.0.0.0/8` or `::1`), for example `0.0.0.0`, `::` or a LAN address, it
  no longer starts without a token file and stops with an error that says
  `is not a loopback address: without client authentication`. If you run it
  that way, make a token for each client and store its hash:

  ```bash
  (umask 077; openssl rand -hex 32 > laptop.token)
  echo "$(tr -d '\n' < laptop.token | openssl sha256 -r | cut -d' ' -f1) laptop" >> client-tokens
  ```

  Then start the proxy with `--client-auth token-hashes:client-tokens`, with
  the full path in a service, and restart it after you add a token. For one
  shared token, `--client-auth token-file:laptop.token` reads it from the
  file itself, which only its owner may read. Each client sends its token as
  its API key (`Authorization: Bearer` or `x-api-key`), or in
  `Proxy-Authorization: Bearer` when it sends a provider key of its own. The
  connection is plain HTTP, so use it on a network you trust. On a loopback
  address, the default, no token is needed unless you set `--client-auth`. See
  [Remote LLM Proxy](specs/Remote-LLM-Proxy.md#client-authentication-of-the-forwarding-proxy).

- **The LLM proxy's admin surface needs a loopback address.** `--admin-listen`
  must be a loopback address, and `--admin-auth none` needs one.
  `llm-api-proxy proxy` with an admin token also needs a loopback `--host`.
  Otherwise the proxy stops with an error that says
  `is not a loopback address` or
  `--admin-auth none serves the admin surface on the --admin-listen socket only`.
  Use `--admin-listen 127.0.0.1:<port>` and collect the metrics on that
  machine. If `llm-api-proxy proxy` keeps a `--host` that is not loopback, also
  replace the admin token with `--admin-auth none`: every local user can then
  read the metrics. `serve-remote` can still serve the admin routes with a
  token on its TLS listener.

### Changed

- **A sandbox is not started while the registry's place is unclear.**
  `ah sandbox` and `ah agent start` refuse to start a sandbox, and the
  daemon refuses to read the credential registry, when
  `credentials.storage-path` is a relative path, when a user or managed
  configuration file cannot be read, or when an invalid one mentions
  `storage-path`. Write `storage-path`
  as an absolute path, or remove it to use the default place. See
  [Credentials Management](specs/Credentials-Management.md).
- **A voice endpoint recognises its hub by the hub link it is given.** The
  link says how the hub's certificate is checked (`#fp=` or `#public`), and
  an endpoint reaches its hub only that way; the pairing start is signed. An
  `ah voice endpoint` of an earlier version cannot pair with a hub of this
  version, and an endpoint paired before must be given the hub's new link
  once: its key and endpoint id stay. See [Voice Apps](specs/Voice-Apps.md).
- **A session placed on an enrolled executor is refused when its sandbox
  asks for a restriction that launch does not carry.** A task, session,
  sub-session, branch or continuation placed on an enrolled executor is
  refused with `400`, naming the key, when its sandbox sets
  `blacklist-paths`, `ro-paths`, `read-only-workspace`, `mode: "static"`,
  `overlay-paths`, an `mmap-exec-policy` other than `allow`,
  `mmap-exec-allowlist` or a `profile` other than `disabled`. Remove the
  key, or run the task on a server that runs sessions itself. See
  [the REST API](specs/REST-Service/API.md).
- **A launch that names no account starts on the configured default.**
  `ah agent start` and the other local launch paths now read
  `[credentials] default-accounts`. A launch that names no account starts
  on that account while it is usable: active, in good standing, permitted,
  not known to be at a limit, and below its concurrency bound. Otherwise
  the launch chooses among its accounts as before. The default comes
  before `--accounts-strategy`. If you set a default, launches may now
  start on a different account than before. See
  [Configuration](specs/Configuration.md).
- **Cursor CLI is started only when `cursor-agent` answers as Cursor CLI.**
  Before a launch, a sign-in, an ACP client or an ACP server starts
  `cursor-agent`, Agent Harbor asks the program for its version, with no
  Cursor credential in its environment. When it answers as another program
  (the Grok package also installs a `cursor-agent`), the launch stops with
  an error naming the program and its answer; name Cursor CLI's own
  `cursor-agent` in `AH_CURSOR_BINARY` or put it first on `PATH`. `AH_CURSOR_BINARY` names
  Cursor CLI, for the sign-in too, and a relative path in it is taken from
  the directory `ah` runs in. Other version probes of `cursor-agent` get no
  Cursor credential either. An enrolled executor asks a placed task's
  `cursor-agent` the same way, as the session's user, and starts the program
  it asked, also inside a workspace's `nix develop`. See
  [Cursor CLI](specs/3rd-Party-Agents/Cursor-CLI.md#which-program-answers-as-cursor-agent).
- **`llm-api-proxy proxy` closes unused client connections.** The proxy
  closes a connection that has had no request it serves open for 120
  seconds, and one that sends no request within 10 seconds; streamed answers
  and WebSockets last as long as they need. Over HTTP/1.1, `/health`, the
  admin routes and a request that the client check refuses answer
  `connection: close`. See
  [Remote LLM Proxy](specs/Remote-LLM-Proxy.md#forwarding-proxy-listener-bounds).
- **The LLM proxy refuses the key of an ended session.** `llm-api-proxy proxy`
  refuses a request, a Responses WebSocket upgrade or a Cursor `RunSSE` turn
  that names a prepared session which has ended or expired
  (`--session-idle-timeout`, and the new `--session-max-lifetime`, default
  thirty days), on an open loopback proxy without `--client-auth` too;
  prepare a new session instead. At a provider, a session's requests use only
  the provider and key of that session.
- **Linux sandboxes in the default (dynamic) mode keep your home as it was.**
  `ah sandbox` and `ah agent start` (with `ah claude`, `ah codex` and the
  other launchers) now write to the host only in the workspace, the paths you
  name with `--mount-rw`, the agent's own directories and the shared build
  caches (the dev shell's Cargo build target and Cargo's registries, so Rust
  builds stay warm). Every other write in your home succeeds inside the
  session and is discarded when it ends, and a write outside the home fails
  with "read-only file system". Inside a session you therefore lose, at its
  end: `git config --global`, `cargo install`, `pip install --user`,
  `npm install -g` into the home, shell history, editor state, and changes to
  other repositories or dotfiles in your home. To keep a directory, pass
  `--mount-rw <PATH>` when you start the session. When a session ends, the
  launch prints how many files it discarded and names the first few. A
  session's `/var/tmp` is private too, and is gone when it ends. If your
  `TMPDIR` lies outside your home and `/tmp`, a session uses its private
  `/tmp` instead. A session
  resumed in a new launch starts without the earlier session's discarded
  writes. In a worktree made with `git worktree add` whose repository lies in
  your home, you can commit in the session, and the commits come back to the
  repository when it ends. The worktree's branch moves when the commits
  extend it and nothing changed it meanwhile; otherwise, and for commits on
  the branch the session ends on when that is another one, they are kept
  under `refs/ah/kept/`, and the launch prints the one command that takes
  them. Commits that can neither come back nor be kept there stay in the
  session's throwaway layer, which is then not removed: the launch names it
  and prints the command that shows them, and two later launches try again.
  When a launch is killed while it takes commits back, the worktree's
  `index.lock` may stay: remove it, then run `git reset` in the worktree if
  the branch has moved. Commits on a branch the session left before it ended do not come
  back. Nothing else in the repository's metadata (hooks, configuration,
  other branches, the staging area) comes back. Where they cannot come back
  (for example a repository outside your home, or no throwaway layer), commits
  there fail with "read-only file system" unless you pass `--mount-rw` on that
  directory, as the launch tells you. When a directory below your home is a mount of its
  own (another dataset, a bind mount), the files directly in the directories
  above it stay read-only (a `~/.bashrc` at the top of such a home cannot be
  written), and the launch names them. A session's discarded writes may take
  up to 16 GiB; at that size, or when the disk runs low, its writes there
  fail with "read-only file system" and the session goes on. On a host where
  the throwaway layer cannot be set up (for example a home on a network
  filesystem, or on a FUSE filesystem such as sshfs or rclone), writes in the home fail with "read-only file system" instead,
  and the launch says which paths and why. A launch refuses to start when the
  directory for the throwaway layer (`/var/tmp/agent-harbor-<uid>`) is a
  symbolic link, belongs to another user or is open to others; the error says
  how to repair it. A socket of another program in your home (for example an
  SSH agent's) does not answer inside a session, unless you pass `--mount-rw`
  on the directory that holds it. A launch also refuses to start, in either mode, when the
  workspace or a `--mount-rw` path holds that directory (for example
  `--mount-rw /var/tmp` or `--mount-rw /var`); grant a directory below it
  instead. A shared build cache that holds it or lies in it is not shared, with a warning.
  With `--home-isolation host`, a launch refuses to start when the agent's own
  directory leads into Agent Harbor's state (for example `~/.claude` linked
  into `$AH_HOME`), which a session cannot see; the error names both.
  See
  [Local Sandboxing on Linux § 5.4.3](specs/Sandboxing/Local-Sandboxing-on-Linux.md#543-dynamicmode-write-policy-the-home-layer-statusapproved).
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
- `ah health` names Zellij 0.44 as the minimum version. A newer Zellij, and
  one whose version has a suffix, is reported without a warning; for one
  below 0.44 the output says that `zellij action list-panes` is missing and
  which version to install.
- **The configuration keys an Extension's setup writes are the options its
  Extension declares.** Each is `extensions.<name>.options.<option>` for an
  option its manifest declares, and not a `secret-ref` or `json` option. A
  plan that names any other setting is refused when it is submitted, and
  again when it is applied. See
  [specs/Extensions.md](specs/Extensions.md#the-setup-plan-and-its-operations).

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

- A protected key and every table that holds one must have a value of their
  kind. A repository's or an unenrolled workspace's configuration file that gives
  another value there contributes nothing; of any other layer only that value is
  ignored. A warning names the layer and the key.
- A configuration value belongs to the layer that set it: a `null` in a database
  layer leaves the value and its origin alone, and a value above a pinned key
  that is no table is dropped.
- Under a third-party grant the layer that sets a `[branch]` hook decides
  whether it runs. A hook of the managed file, of a file named with `--config`,
  of a flag or of a variable is refused, and the message names what set it.
- A consent to run a repository's `[branch]` hook holds for that repository, the
  folder on this machine that gives the hook. `ah` asks once per repository,
  shows the command on one line with every hidden character escaped, and names
  the folder. A repository's interpreter (`command-execution-shell`) runs only
  the repository's own hooks, and is part of the text shown for them; a typed
  `--build-command` of `ah starting-point create` runs under the person's own.
- A repository's or an unenrolled workspace's configuration file with an
  unusable `command-execution-shell` key contributes nothing, and a warning names
  the file and the key. The person's own settings apply.
- A consent for a value of `[agent-config]` holds for the folder that gives the
  value, so `ah` asks once per repository. The question shows the value on one
  line with every hidden character escaped, the interpreter that runs a hook's
  command string, and the folder. A hook of the user, an administrator or an
  Extension runs under the interpreter that the user or an administrator set.
