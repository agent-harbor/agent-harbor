# AH CLI: Repositories, Projects, and Instructions

[← Back to CLI Overview](README.md)

---

### 5) Repositories and Projects

#### ah repo list

```text
ah repo list [OPTIONS]

DESCRIPTION
  List repositories from the local catalog. Shows repository name, path, current branch,
  state (dirty/clean), and VCS type in a formatted table.

OPTIONS
  --local               Only show repositories discovered via local filesystem scanning
  --provider <NAME>     Filter by provider name (e.g., 'local')
  --search <QUERY>      Filter by repository name or path (case-insensitive substring match)
  --sort <FIELD>        Sort by: name, path, or last-accessed (default: name)
  --compact             Compact output format (no borders, minimal columns)
  --json                Output as JSON for automation

EXAMPLES
  ah repo list
  ah repo list --search harbor --sort last-accessed
  ah repo list --json | jq '.repositories[].name'
```

The list shows repositories with visual indicators:

- `✔` (clean) - Repository has no uncommitted changes (green)
- `` (dirty) - Repository has uncommitted changes (yellow, Nerd Font sync icon)
- `!` (inaccessible) - Repository cannot be accessed (red)
- `?` (unknown) - Repository state cannot be determined (dim)

#### ah repo scan

```text
ah repo scan --path <PATH> [OPTIONS]

DESCRIPTION
  Scan a directory tree to discover all VCS repositories and add them to the catalog.
  Discovers Git, Mercurial, Bazaar, and Fossil repositories automatically.

OPTIONS
  --path <PATH>         Directory path to scan (required)
  --refresh             Re-scan even if repositories are already in catalog
  --max-depth <N>       Maximum directory depth to scan (default: no limit)
  --exclude <PATTERN>   Glob pattern to exclude (can be specified multiple times)
  --json                Output as JSON for automation

EXAMPLES
  ah repo scan --path ~/code
  ah repo scan --path ~/projects --max-depth 3
  ah repo scan --path ~/work --exclude '**/archive/*' --refresh
```

Default exclusions: `node_modules`, `.git`, `target`, `build`, `dist`, `vendor`, `.cache`

#### ah repo show

```text
ah repo show <PATH> [OPTIONS]

DESCRIPTION
  Display detailed information about a specific repository.

OPTIONS
  --branches            Include list of all branches
  --json                Output as JSON for automation

ARGUMENTS
  PATH                  Repository path (absolute or relative)

EXAMPLES
  ah repo show .
  ah repo show ~/code/myproject --branches
  ah repo show /home/user/repo --json
```

Shows: ID, path, VCS type, state, remote URL, current branch, and optionally all branches.

#### ah repo add

```text
ah repo add <PATH> [OPTIONS]

DESCRIPTION
  Manually add a repository to the catalog. Validates that the path contains a valid
  VCS repository before adding.

OPTIONS
  --json                Output as JSON for automation

ARGUMENTS
  PATH                  Repository path (absolute or relative)

EXAMPLES
  ah repo add ~/code/newproject
  ah repo add /path/to/repo
```

Generates a unique ID from the repository's path hash and adds metadata to the catalog.

#### ah repo remove

```text
ah repo remove [PATH] [OPTIONS]

DESCRIPTION
  Remove one or all repositories from the catalog. Requires confirmation unless --yes is specified.

OPTIONS
  --all                 Remove all repositories from the catalog
  --yes                 Skip confirmation prompt
  --json                Output as JSON for automation

ARGUMENTS
  PATH                  Repository path (absolute or relative, not required if --all is used)

EXAMPLES
  ah repo remove ~/code/oldproject
  ah repo remove /path/to/repo --yes
  ah repo remove --all
  ah repo remove --all --yes
```

Only removes the catalog entry; does not delete the repository from disk.

#### ah repo branch

The `ah repo branch` command group provides comprehensive branch management capabilities for repositories in the catalog. All subcommands support the `-C/--directory` option to specify a repository by path, name, or ID from the catalog.

##### ah repo branch list

```text
ah repo branch list [OPTIONS]

DESCRIPTION
  List branches in a repository with filtering and sorting options. Shows branch name,
  state (active/merged/stale), ahead/behind counts, and last commit timestamp.

OPTIONS
  -C, --directory <PATH|NAME|ID>  Repository path, catalog name, or ID (default: current directory)
  -a, --all                       Show all branches (local and remote)
  -r, --remote                    Show only remote-tracking branches
  --merged                        Show only branches merged into the default branch
  --stale [DAYS]                  Show only stale branches (default: 30 days)
  --sort <FIELD>                  Sort by: name, date, or state (default: name)
  --compact                       Compact output format (no borders, minimal columns)
  --json                          Output as JSON for automation

EXAMPLES
  ah repo branch list
  ah repo branch list --all
  ah repo branch list --merged --sort date
  ah repo branch list --stale 14
  ah repo branch list -C myproject --json
```

Branch state icons in the output:

- `*` Current branch (green)
- `○` Active/default branch (green)
- `✓` Merged branch (cyan)
- `!` Stale branch (yellow)
- `[protected]` Protected branch indicator

##### ah repo branch show

```text
ah repo branch show [BRANCH] [OPTIONS]

DESCRIPTION
  Display detailed information about a specific branch including tip commit,
  ahead/behind counts, upstream tracking, and branch state.

OPTIONS
  -C, --directory <PATH|NAME|ID>  Repository path, catalog name, or ID (default: current directory)
  --json                          Output as JSON for automation

ARGUMENTS
  BRANCH                          Branch name (default: current branch)

EXAMPLES
  ah repo branch show
  ah repo branch show main
  ah repo branch show feature/auth --json
```

##### ah repo branch create

```text
ah repo branch create <NAME> [OPTIONS]

DESCRIPTION
  Create a new branch. Validates the branch name against VCS rules and checks
  for protected branch patterns.

OPTIONS
  -C, --directory <PATH|NAME|ID>  Repository path, catalog name, or ID (default: current directory)
  --from <REF>                    Base branch or commit to create from (default: current branch)
  -c, --checkout                  Checkout the new branch after creation
  --json                          Output as JSON for automation

ARGUMENTS
  NAME                            Name of the new branch

EXAMPLES
  ah repo branch create feature/new-ui
  ah repo branch create hotfix/bug-123 --from main --checkout
  ah repo branch create experiment --from v1.2.0
```

##### ah repo branch delete

```text
ah repo branch delete <BRANCH>... [OPTIONS]

DESCRIPTION
  Delete one or more branches. Prompts for confirmation unless --yes is specified.
  Protected branches require --force to delete.

OPTIONS
  -C, --directory <PATH|NAME|ID>  Repository path, catalog name, or ID (default: current directory)
  -f, --force                     Force deletion even if the branch has unmerged changes
  --remote                        Also delete the remote branch (requires push access)
  -y, --yes                       Skip confirmation prompt
  --json                          Output as JSON for automation

ARGUMENTS
  BRANCH                          Branch name(s) to delete (can specify multiple)

EXAMPLES
  ah repo branch delete old-feature
  ah repo branch delete feature/done bugfix/fixed --yes
  ah repo branch delete main --force  # Delete protected branch
```

#### ah workspace list

```text
ah workspace list

DESCRIPTION
  List workspaces. Local mode lists local workspace groups; remote mode lists server-defined workspaces. When `--agent codex-cloud` is specified, the list returns workspaces from the Codex Cloud service.
```

#### ah workspace create

```text
ah workspace create [OPTIONS] <DIR_OR_URL>...

DESCRIPTION
  Create a workspace and populate it with repository paths or URLs.

OPTIONS
  --name <NAME>         Workspace name (required in local mode)
  --description <TEXT>  Optional description

ARGUMENTS
  DIR_OR_URL            One or more repository directories or git URLs
```

Behavior:

- Local mode: creates/updates a named workspace in local state with the provided repositories; directories are validated; git URLs are recorded for future cloning.
- Server mode: proxies to REST to create a workspace; repository URLs must be reachable by the server.

### 5a) Repo Init & Instructions

#### ah repo init

```text
ah repo init [OPTIONS] [PROJECT-DESCRIPTION]

DESCRIPTION
  Initialize a repository with dev environment scaffolding and agent instructions (agent-driven).

OPTIONS
  --path <PATH>                           Repository path (default: current directory)
  --vcs <git|hg|bzr|fossil>                Version control system (default: git)
  --devenv <nix|nix-shell|devbox|devenv|spack|mise|flox|guix|conda|bazel|buck2|pants|please|brioche|custom|none>
                                           Specifies how the development environment will be managed (default: nix)
  --deps <NAME>                            Dependency manager/ecosystem hint
  --direnv <yes|no|auto>                   Enable direnv (default: auto)
  --devcontainer <yes|no|auto>             Enable devcontainer (default: auto)
  --task-runner <just|make|...>            Task runner tool (default: just)
  --branch <NAME>                          Branch name for the delegated task (default: repo-init)
  --agent <TYPE>                           Agent launcher to use for the delegated task
  --dry-run                                Print the composed task prompt without launching the task

ARGUMENTS
  PROJECT-DESCRIPTION                      Description of the project
```

Behavior and defaults:

- Defaults: `--vcs git`, `--task-runner just`, `--devenv nix`, `--devcontainer auto`, `--direnv auto`, `--branch repo-init`.
- Agent-driven initialization: `ah repo init` composes a prompt from `ah-lib/workflows/repo-init.md` and delegates execution to `ah task create` in non-interactive assume-yes mode. The selected flags become prompt fragments, and `--dry-run` prints the composed prompt without launching an agent.
- ah-lib overrides: the repo-init workflow prompt is a normal ah-lib runtime asset. `--ah-lib` replaces the built-in library, and `--ah-lib-overlay` can override just `workflows/repo-init.md` while falling back to the built-in assets.
- The composed prompt instructs the agent to:
  - Propose testing frameworks and linters appropriate for the project; ask the user for approval.
  - Upon approval, generate an [AGENTS.md](../../AGENTS.md) documenting how to run tests and lints using the selected task runner.
- Post-initialization linking: After [AGENTS.md](../../AGENTS.md) exists, the agent should create symlinks for supported agents so their instruction files resolve to [AGENTS.md](../../AGENTS.md) (same behavior intended for `ah repo instructions link --supported-agents=<...>`). Relative symlinks; add to VCS.
- Dev environment scaffolding: Based on flags, scaffold devcontainer, direnv, and the development environment (e.g., Nix flake) using the agent flow. `--devenv no|none` skips dev env scaffolding.
- VCS: Initializes the selected VCS if the directory is not yet a repository; for existing repos, proceeds without reinitializing.
- When `nix` and `just` are enabled, uses the `set shell := ["./scripts/nix-env.sh", "-c"]` trick that is used by the agent-harbor repository.
- The `dynamic-instructions(\.md|\.txt)?` file is processed like a task description file and it may include [workflow commands](../Workflows.md). The result of processing the file is written to AGENTS.md and then symlinks are created in the usual way for all supported agent types. This is typically done in the nix flake devShell shellHook or the .envrc file. It uses the shebang `#!/usr/bin/env ah agent instructions` which makes it easy to implement minor edit modes in editors such as vim and emacs. When dynamic instructions are used, the created instruction file links are added to the VCS ignore files.

The whole repo initialization is performed as an agentic task. The `ah repo` tool combines automated steps with prompt engineering to adapt to the specifics of the user project.

#### Repo init templates — Provisional

Template loading and arbitrary template-declared flag expansion are not implemented in the current CLI. The accepted behavior today is ah-lib workflow prompt composition as described above. The following template model is retained as provisional design material:

1. The provided template may include a slot for the project description. When a slot description is not provided, the project description follows the text in the template.
2. The provided template declares variables that the user can provide as command-line flags. The flags listed above are merely the variables of the default template.
3. The CLI parser should allow arbitrary name/value pairs to supplied to this command. Supplying a parameter that's not declared in the template is an error. If a parameter doesn't have a default value specified in the template, not supplying it on the command-line is considered an error.
4. The syntax of the GitHub slug is `org/repo:file`. `org:file` is also a valid syntax. The repo then is assumed to be named `repository-templates`. Supplying just `org` is also a valid syntax. The template is then assumed to be `repository-templates:default`.
5. The template is passed as an initial prompt to the agent. Typically, it will instruct the agent to ask clarifying questions before initializing the repository.
6. Once the repository is initialized, `ah repo instructions link` is automatically executed to create agent instruction symlinks.

Editor behavior:

- Editor resolution follows the standard order defined by configuration (CLI flag, env, config, PATH discovery) and supports non-interactive failure with a clear error and `--prompt-file` alternative where applicable.

Output and exit codes:

- Human-readable status by default; `--json` emits a structured result with keys: `repoRoot`, `vcs`, `devenv`, `devcontainer`, `direnv`, `taskRunner`, `supportedAgents`, `agentsMdCreated`, `symlinksCreated`, `agentSessionId` (if applicable).
- Exit codes: 0 on success; non-zero for validation errors, editor launch failure, agent launch failure, VCS errors, or filesystem permission issues.

Examples:

```bash
ah repo init --task-runner just --deps nix --devcontainer yes --direnv yes "CLI tool for repo automation"
ah repo init --vcs hg --devenv none --devcontainer no --direnv no  # no dev env scaffolding
ah repo init --dry-run --agent codex "Rust CLI for repository automation"
```

#### ah repo instructions create — Provisional

```text
ah repo instructions create [OPTIONS]

DESCRIPTION
  Generate or update agent instruction files for an existing repository.

OPTIONS
  --dynamic-agent-instructions <yes|no>    Creates agent instructions files from a single file stored
                                           in `.agents/dynamic-instructions.md` (default: yes)
  --supported-agents <all|codex|claude|grok|cursor|windsurf|zed|copilot|...>
                                           Supported agent types (default: all)
```

Behavior:

- Similar to `repo init`, but intended for existing repositories. The agent is explicitly instructed to review the repo before collecting additional details from the user and to propose testing frameworks and linters if missing or misconfigured. Upon approval, writes or updates `dynamic-instructions.md` or [AGENTS.md](../../AGENTS.md) with task‑runner specific instructions and then creates agent instruction symlinks for the specified supported agents.
- Status: documented design, not implemented in the current CLI. Today `ah repo init` delegates to `ah task` with the `repo-init.md` ah-lib workflow.

Output and exit codes:

- Mirrors `repo init` keys where applicable; adds `reviewFindings` list in `--json` mode.

#### ah repo instructions link — Provisional

```text
ah repo instructions link [OPTIONS] [SOURCE-FILE]

DESCRIPTION
  Create relative symlinks from per‑agent instruction paths to a single source file.

OPTIONS
  --supported-agents <all|codex|claude|grok|cursor|windsurf|zed|copilot|...>
                                           Supported agent types (default: all)
  --force                                  Force overwrite existing symlinks
  --dry-run                                Show what would be done without making changes

ARGUMENTS
  SOURCE-FILE                              Source instruction file (default: AGENTS.md)
```

````

Behavior:

- Creates relative symlinks from various agent instruction locations to a single source file (default: [AGENTS.md](../../AGENTS.md)). Supports selecting which agent toolchains to target via `--supported-agents` (default: `all`).
- If `source-file` is not provided, and exactly one known instruction file exists in the repo, use it as the source; otherwise require `source-file` or emit a clear error.
- On conflicts:
  - Existing identical symlink → no‑op.
  - Existing different symlink or regular file → require `--force` or skip with a warning.
- Always create parent directories as needed. After creating symlinks, add them to VCS (`git add -f` or tool‑equivalent) when the repo is cleanly detected.

JSON output and exit codes:

- `--json` emits `{ repoRoot, source, agents:[], created: N, skipped: N, gitAdded: N }`. Non‑zero exit when preconditions fail (no repo, missing source, unknown agents).

Notes:

- In `repo init` and `repo instructions create`, this symlink step is executed automatically after [AGENTS.md](../../AGENTS.md) exists.
- Status: documented design, not implemented in the current CLI.

#### ah repo check (SC11)

```text
ah repo check [OPTIONS] [PATH]

DESCRIPTION
  Run the project's `.devcontainer/ah-healthcheck` script and report
  its outcome. Per [Devcontainer-User-Setup.md §"Health Check
  Entrypoint (Contract)"](../Nix-Devcontainer/Devcontainer-User-Setup.md):
  if a project ships a `.devcontainer/ah-healthcheck`, this command
  prefers running it via `devcontainer exec --workspace-folder <repo>`
  when the Dev Containers CLI is on PATH; otherwise it invokes the
  script directly on the host. When no healthcheck script is present,
  the command falls back to `just health` / `make health` in the repo
  root.

ARGUMENTS
  PATH                    Repository path (default: current directory).

OPTIONS
  --host                  Skip the `devcontainer exec` path and run
                          the healthcheck directly on the host. Useful
                          when iterating on the script itself without
                          rebuilding the container.
  --json                  Forward `--json` to the underlying
                          healthcheck script and echo its structured
                          output verbatim.

BEHAVIOR
  Resolution strategy (in order):
    1. Look for `<repo>/.devcontainer/ah-healthcheck`.
    2. If present AND `--host` was passed (or the `devcontainer` CLI
       is not on PATH), run it directly.
    3. If present AND `devcontainer exec` is available, invoke
       `devcontainer exec --workspace-folder <repo> --
       .devcontainer/ah-healthcheck [--json]`.
    4. If absent, try `just health` / `make health` in the repo root.
    5. If none of the above are available, exit with an error.

  Stdout from the healthcheck is echoed verbatim so JSON consumers
  can parse the structured output. The function returns the script's
  exit code (Ok for 0, error for non-zero).

See also:
  - [Nix-Devcontainer/Devcontainer-User-Setup.md](../Nix-Devcontainer/Devcontainer-User-Setup.md) — the healthcheck contract.
  - [Nix-Devcontainer/Devcontainer-Design.md](../Nix-Devcontainer/Devcontainer-Design.md) — devcontainer image layering and design.
```

````

#### ah health

```text
ah health [OPTIONS]

DESCRIPTION
  Perform diagnostic health checks for configured agent tools, filesystem snapshot providers, and runtime environment.

OPTIONS
  --self-test                  Run quick installation self-test (verify binaries, Node.js, FUSE, sandbox)
  --supported-agents <all|codex|claude|grok|cursor|windsurf|zed|copilot|...>
                               Supported agent types (default: all)
  --check-agent-credentials <skip|check|debug>
                               Agent credential checking level: skip (don't check), check (standard, default), debug (shows secrets)
  --path <PATH>                Path to analyze for filesystem snapshot provider status (default: current working directory)
  --skip-fs                    Skip filesystem snapshot provider detection
  --starting-points            Run starting point health diagnostics
```

Behavior:

- **Installation Self-Test** (`--self-test`): Runs quick verification that all installed components work correctly. This is ideal for verifying package installation. Tests include:
  - Binary execution tests (ah, ah-fs-snapshots-daemon, agentharborfs-fuse, codex, codex-acp, claude-code-acp)
  - Node.js availability check for claude-code-acp
  - FUSE availability check (fusermount3)
  - Sandbox smoke test (verifies namespace creation and libseccomp work)
  - Snapshot daemon connectivity check (if daemon is running)

  The self-test completes in under 2 seconds and exits with non-zero code if any critical test fails. Skipped tests (e.g., binaries not in PATH, daemon not running) do not cause failure.

- Performs diagnostic health checks for the presence and login/auth status of configured agentic tools (e.g., Codex, Claude, Grok, Cursor, Windsurf, Copilot, OpenHands). For each tool, detect CLI/SDK presence and attempt a lightweight auth status probe (non‑destructive). Honors `supported-agents` from config/flags; default is `all`.

- **Agent Credential Checking**: Controlled by `--check-agent-credentials`:
  - `skip`: Skip credential checking entirely and don't exit on authentication failures
  - `check` (default): Check credentials and show basic authentication status, exit on failures
  - `debug`: Check credentials, show full credential information including secrets, and don't exit on authentication failures (WARNING: exposes sensitive information)

- **FS Snapshot Provider Status**: Runs filesystem snapshot provider detection for the specified path (or current working directory) using the standard [FS Snapshot Provider Selection](../CLI-FS-Snapshot-Provider-Selection.md) algorithm. Reports the selected provider, capabilities, and mount point information. This is the same detection logic used by `ah agent fs status`, integrated into the unified health check output. Use `--skip-fs` to omit this section.

- **Starting Points Health** (`--starting-points`): Collects diagnostics for the session starting-point cache. Reports:
  - Number of active and tombstoned (backing snapshot missing) starting points.
  - Total disk usage of active entries.
  - Count of stale entries (older than 30 days) and corrupted entries (invalid metadata).
  - Per-repository breakdown of entry count and disk usage.
  - Actionable remediation suggestions (e.g. `ah gc starting-points` to clean up).
  - Overall status: `healthy` (no issues), `warning` (tombstoned, stale, or corrupted entries found), or `unhealthy` (cache inaccessible).

  When combined with `--json`, the starting-points section is emitted as a separate JSON object with fields: `status`, `active_count`, `tombstoned_count`, `total_disk_usage_bytes`, `stale_count`, `corrupted_count`, `per_repo`, `warnings`, and `suggestions`.

Output and exit codes:

- Human‑readable table by default; `--json` emits `{ agent: { present, version, authenticated, details }, fs_snapshot: { provider, path, mount_point, capabilities, provider_data } }` per tool. Non‑zero exit if any requested agent tool is present but unauthenticated, unless `--check-agent-credentials=skip` or `--check-agent-credentials=debug` is specified.

- When `--check-agent-credentials=debug` is used, JSON output includes an additional `token` field containing the actual credential value for authenticated agents.

- The command also prints the detected shell, terminal environment, and the availability of supported terminal multiplexers.

#### ah extras

```text
ah extras [--json] <SUBCOMMAND>

DESCRIPTION
  Manage Extras — one unified add-on unit bundling agent-affecting pieces (skill
  files + MCP servers + plugins + the credentials they require) AND workspace UI
  surfaces (`[[ui_plugins]]`), translated to each agent's native format at launch
  and synced to the executor the agent runs on. Enablement and per-extra options
  are ordinary configuration — the `extras.<name>.enabled` and
  `extras.<name>.options.<key>` keys of the `extras` config fragment, sourced
  across the database scopes (tenant / team / workspace / repo) and the
  config-file layers and merged by the general configuration engine. Because the
  keys are per-extra, the effective default set is the union of the scopes'
  enabled Extras by construction; per-task overrides use `--with`/`--without` on
  the agent-launch commands (`ah <agent>`, `ah agent start`). Extra grants are
  security-critical and enforced by the fragment's `enforced` **pins**
  (`ah config <key> --explain` shows the owning `extras` fragment + any pin). See
  Extras.md.

SUBCOMMANDS
  list                          List available and default-enabled Extras (by
                                scope), each with its enablement `state`. A
                                `disabled` Extra (its offered catalog entry was
                                removed) is shown with its `disabled_reason` and
                                remediation text, never silently dropped.
  info <NAME>                   Show an Extra's manifest: title, readme, skills,
                                MCP servers, plugins, UI plugins, required
                                credentials, the `[[options]]` schema, declared
                                capabilities, `affects_sessions`, and — when the
                                Extra is disabled — its remediation (the
                                `remediation-file` markdown when set, else the
                                inline `remediation` string).
  add <NAME> [--from <PATH>]    Enable an Extra by setting
                                `extras.<NAME>.enabled = true` in the `extras`
                                fragment at the chosen scope (`--scope
                                <tenant|team|workspace|repo>`, default `tenant`).
                                `--from <PATH>` adds from a local file/directory
                                (the primitive the Marketplace install reduces
                                to). Repo-scope enablement propagates to every
                                workspace that includes the repo.
  remove <NAME>                 Disable an Extra by clearing/setting
                                `extras.<NAME>.enabled` in the `extras` fragment
                                at the chosen scope (`--scope
                                <tenant|team|workspace|repo>`, default `tenant`).
  options <NAME> --set KEY=VALUE [--scope <tenant|team|workspace|repo>]
                                Write the `extras.<NAME>.options.<KEY>` keys into
                                the `extras` fragment at a scope (via the config
                                system / fragment projection). Keys and value
                                types are validated against the manifest's
                                `[[options]]` schema; a `secret-ref` option
                                resolves to a vault credential, never a plaintext
                                value. Repeatable `--set`. Default scope
                                `tenant`.
  install <NAME>[@<VERSION>]    Fetch a signed Extra from the Marketplace, verify
                                it, and add it (reduces to add-from-file).
                                Until the Marketplace lands (EX6), pass
                                `--from <PATH>` to install from a local source
                                over the same add-from-file path.
  publish <PATH>                Publish an Extra to the Marketplace
                                (requires the `publication.approve` grant).

EXAMPLES
  ah extras add figma-wireframing
  ah extras add repo-stats --scope workspace
  ah extras add my-extra --from ./extras/my-extra
  ah extras options repo-stats --set project=storefront --set window=90d --scope repo
  ah extras info figma-wireframing
  ah extras list --json
```

The offered Marketplace catalog is refreshed as **one subsystem** of the general
server-configuration reload (`ah config reload`, in the [`ah config`](#ah-config)
section), not through a marketplace-specific command.

#### ah credentials

```text
ah credentials [--json] [--compact] <SUBCOMMAND>

DESCRIPTION
  Manage credential accounts (registry, acquisition, encryption). Honors layered config; stores under `credentials.storage-path` (or resolved platform config dir/AH_HOME).

GLOBAL OPTIONS
 --json                         Emit machine-readable JSON for any subcommand output.
 --compact                      Use dense human output (affects list/encrypt-status).
```

##### ah credentials add

```text
ah credentials add <codex|claude|cursor|gemini|grok> [NAME] [--encrypted] [--passphrase <P>]
ah credentials import <codex|claude|cursor|gemini|grok> [NAME] [--encrypted] [--passphrase <P>]

DESCRIPTION
  Launch agent-specific acquisition in an isolated temp HOME, extract credentials, write registry entry, and mark status active/expired based on extraction metadata.

OPTIONS
  --encrypted                   Store the new account encrypted at rest.
  --passphrase <P>              Passphrase to use when `--encrypted` is set (prompts if omitted).

EXAMPLES
  ah credentials add codex "work-codex"
  XAI_API_KEY=xai-... ah credentials add grok "metered-xai"
  ah credentials add cursor --encrypted --passphrase "s3cr3t"
  ah credentials import claude work-claude
  ah credentials import grok work-grok
```

##### ah credentials list

```text
ah credentials list [--json] [--compact]

DESCRIPTION
  Display accounts grouped by agent with status indicators; JSON includes `name`, `agent`, `aliases`, `encrypted`, `status`, `created`, `last_used`.
```

##### ah credentials remove

```text
ah credentials remove <ACCOUNT> [--json]

DESCRIPTION
  Remove an account and delete both plaintext and encrypted credential files. Errors on unknown accounts.
```

##### ah credentials verify

```text
ah credentials verify <ACCOUNT> [--passphrase <P>] [--method <native|web>] [--browser-profile <PROFILE>] [--timeout-seconds <SECONDS>] [--json]

DESCRIPTION
  Decrypts if needed and validates the stored credential payload. On success updates `last_used` and sets status to `active`.
```

##### ah credentials reauth

```text
ah credentials reauth <ACCOUNT> [--passphrase <P>] [--method <native|web>] [--browser-profile <PROFILE>] [--timeout-seconds <SECONDS>] [--json]
ah credentials refresh <ACCOUNT> [--mode <native|web>] [--browser-profile <PROFILE>] [--timeout-seconds <SECONDS>] [--passphrase <P>] [--vault-passphrase <P>] [--remote --executor <ID>] [--executor-url <URL>]

DESCRIPTION
  Re-run acquisition for an existing account, replacing stored credentials and refreshing `last_used`/status. `--method native` runs the agent's normal login flow; `--method web` routes browser-based subscription login through an Agent Harbor browser profile.

OPTIONS
  --passphrase <P>              Passphrase for encrypted accounts.
  --method <native|web>         Re-authentication workflow (default: native).
  --browser-profile <PROFILE>   Agent Browser Profile for `--method web` (default: default).
  --timeout-seconds <SECONDS>   Login timeout in seconds (default: 1800).

EXAMPLES
  ah credentials reauth codex-work --method web --browser-profile work-chatgpt
  ah credentials reauth gemini-personal --method web --timeout-seconds 2400
  ah credentials refresh codex-work --mode web --browser-profile work-chatgpt
```

##### ah credentials encrypt

```text
ah credentials encrypt <ACCOUNT> [--passphrase <P>] [--json]

DESCRIPTION
  Convert a plaintext account to AES-256-GCM using Argon2id-derived key (tunables from `credentials.crypto`). Removes the plaintext file after writing encrypted payload.
```

##### ah credentials decrypt

```text
ah credentials decrypt <ACCOUNT> [--passphrase <P>] [--json]

DESCRIPTION
  Decrypt an encrypted account back to plaintext and remove the encrypted file.
```

##### ah credentials encrypt-status

```text
ah credentials encrypt-status [ACCOUNT] [--json] [--compact]

DESCRIPTION
  Report encryption state (`encrypted`/`plaintext`) for all accounts or a specific one.
```

##### ah credentials device

```text
ah credentials device list
ah credentials device rename <DEVICE_ID> <NAME>
ah credentials device revoke <DEVICE_ID> [--passphrase <P>]

DESCRIPTION
  Manage enrolled vault devices. `revoke` removes the device's wrapped UMK and rotates the UMK, requiring a passphrase.
```

##### ah credentials unlock-method

```text
ah credentials unlock-method show
ah credentials unlock-method set <auto|password|os-keychain|tpm|passkey> [--passphrase <P>]
ah credentials unlock-method rotate <os-keychain|tpm|passkey> [--passphrase <P>]

DESCRIPTION
  Inspect or change the vault unlock methods. Multiple backends may be co-enrolled so any one can unlock the UMK.
```

##### ah credentials unlock/lock

```text
ah credentials unlock [--method <auto|password|os-keychain|tpm|passkey>] [--passphrase <P>] [--remember <DURATION>]
ah credentials lock

DESCRIPTION
  Unlock or lock the local vault session.
```

##### ah credentials recovery

```text
ah credentials recovery export [--passphrase <P>]
ah credentials recovery rotate [--passphrase <P>]
ah credentials recovery shard --threshold <K> --of <N> --custodian <LABEL=HEX_PUBLIC_KEY>... [--recovery-key <KEY>]
ah credentials recovery org-escrow-enable --org-id <ID> --org-public <HEX_PUBLIC_KEY> [--passphrase <P>]
ah credentials recovery org-escrow-disable
ah credentials recovery status

DESCRIPTION
  Manage zero-knowledge recovery paths: Emergency Kit export/rotation, Shamir shards, and opt-in organizational escrow.
```

##### ah credentials share/sync

```text
ah credentials share <ACCOUNT> --team <TEAM> [--refresher <MEMBER>] [--server <SERVER>] [--passphrase <P>]
ah credentials unshare <ACCOUNT> --team <TEAM>
ah credentials sync [--push | --pull | --status] [--dry-run] [--server <SERVER>] [--passphrase <P>]

DESCRIPTION
  Share credentials with teams under authorized-refresher provenance and synchronize vault objects with the platform.
```

NOTES

- Passphrases may be supplied via `--passphrase` or will be prompted from stdin.
- Storage precedence: `credentials.storage-path` > `AH_HOME/credentials` > platform config dir; owner-only permissions enforced where supported.
- Temp acquisition directories are cleaned automatically; stale temp dirs older than 24h are pruned opportunistically.

#### ah browser-profiles

```text
ah browser-profiles [--json] <SUBCOMMAND>

DESCRIPTION
  Manage agent browser profiles — persistent browser data directories used by
  `ah ask`, `ah research`, and `ah agent ask-expert` for headless browser
  automation with pre-authenticated sessions.

GLOBAL OPTIONS
  --json    Emit machine-readable JSON for any subcommand output.
```

##### ah browser-profiles list

```text
ah browser-profiles list [--json]

DESCRIPTION
  List all agent browser profiles with their active AI service cookies and
  creation date.
```

##### ah browser-profiles show

```text
ah browser-profiles show <NAME> [--json]

DESCRIPTION
  Show detailed info about a profile including per-service cookie verification
  status (ChatGPT, Claude, Gemini, Grok).

ARGUMENTS
  NAME    Profile name (default: "default")
```

##### ah browser-profiles create

```text
ah browser-profiles create <NAME> [--import-from <BROWSER:PROFILE>]

DESCRIPTION
  Create a new empty browser profile with metadata. Optionally import cookies
  from an installed browser in the same step.

ARGUMENTS
  NAME    Profile name (lowercase slug matching [a-z0-9][a-z0-9-_]{0,62})

OPTIONS
  --import-from <BROWSER:PROFILE>   Import cookies from an installed browser
                                    (e.g. "Chrome:Default", "Firefox:default-release")
```

##### ah browser-profiles delete

```text
ah browser-profiles delete <NAME> [--force]

DESCRIPTION
  Delete a browser profile and all its browser data.

ARGUMENTS
  NAME    Profile name

OPTIONS
  --force, -f    Skip confirmation prompt
```

##### ah browser-profiles login

```text
ah browser-profiles login [--profile <NAME>] [--url <URL>] [--services <LIST>]

DESCRIPTION
  Open a visible (non-headless) Chromium browser window using the specified
  agent profile's user data directory. The user logs in to AI services
  interactively; cookies are persisted directly in the profile.

  This is the generic manual login/debugging command. It opens Chromium with
  the selected profile and waits for the browser process to exit, then reports
  which known services have cookies in that profile.

  On Linux, if no usable local display is present, AH first launches a nested
  compositor so the browser can render on a headless host. Unlike
  `ah desktop login-session`, this command does not manage the provider-specific
  Electron-vs-real-browser split, does not auto-exit when login is detected,
  and is not the preferred OAuth-gated acquisition path for the M4 workflow.
  Use `ah desktop login-session` when you need the managed interactive-login
  flow that selects the right browser branch and surfacing mode automatically.

OPTIONS
  --profile <NAME>      Target agent profile (default: "default")
  --url <URL>           Open a specific URL instead of the default start page
  --services <LIST>     Open login pages for specific services (comma-separated:
                        chatgpt, claude, gemini, grok)
```

##### ah browser-profiles import-cookies

```text
ah browser-profiles import-cookies [--profile <NAME>] [--from <BROWSER:PROFILE>]
    [--services <LIST>] [--dry-run]

DESCRIPTION
  Import (or re-sync) AI service cookies from an installed system browser into
  an agent profile. When run without --from, enters interactive mode: discovers
  browsers with AI cookies and prompts for selection.

  This is a legacy/manual utility. It does not use the newer managed
  login-acquisition survey/import pipeline added for Linux M6 and macOS M8.
  In particular, it skips Safari entirely and does not implement the
  fail-closed Full Disk Access handling from the managed macOS workflow.

OPTIONS
  --profile <NAME>              Target agent profile (default: "default")
  --from <BROWSER:PROFILE>     Source browser and profile (e.g. "Chrome:Default")
  --services <LIST>            Only import cookies for specific services
  --dry-run                    Show what would be imported without writing

EXAMPLES
  ah browser-profiles import-cookies
  ah browser-profiles import-cookies --from "Chrome:Default" --profile work
  ah browser-profiles import-cookies --services chatgpt,claude
```

##### ah browser-profiles copy-cookies

```text
ah browser-profiles copy-cookies --from <PROFILE> --to <PROFILE>
    [--services <LIST>] [--dry-run]

DESCRIPTION
  Copy AI service cookies between two agent profiles. Both source and target
  use Chromium storage.

OPTIONS
  --from <PROFILE>     Source agent profile name
  --to <PROFILE>       Target agent profile name
  --services <LIST>    Only copy cookies for specific services
  --dry-run            Show what would be copied without writing
```

##### ah browser-profiles discover

```text
ah browser-profiles discover [--json]

DESCRIPTION
  Discover installed system browsers and show which profiles have AI service
  cookies (ChatGPT, Claude, Gemini, Grok). Useful for debugging before running
  import-cookies.

  This discovery command is also legacy/manual: it reports Chromium-family and
  Firefox profiles only. It does not surface Safari's Full-Disk-Access-gated
  status, and it is not the same browser-survey path used by the managed
  login-acquisition workflow in Linux M6/macOS M8.
```

#### ah login/logout

```text
ah login [--server <NAME|URL>] [--device-name <NAME>] [--unlock <auto|password|os-keychain|tpm|passkey>] [--no-sync] [--browser | --device-code] [--passphrase-file <PATH>] [--json]
ah logout [--server <NAME|URL>] [--forget-device] [--wipe] [--all] [--json]
```

DESCRIPTION

`ah login` is how you connect this machine to a central Agent Harbor control
plane — by default the hosted one at `https://agent-harbor.com`, or any
self-hosted `ah server` via `--server`. It authenticates to the platform,
stores a local platform session, and prepares vault unlock/sync plumbing. It
uses local-browser Authorization-Code + PKCE when available unless
`--device-code` is specified; otherwise it falls back to device flow.

**What logging in gets you.** The session is not only a credential store — it
is what turns a single machine into a fleet:

- **This machine joins your fleet automatically.** There is no enrollment step
  to run and no bootstrap token to paste: the per-user daemon notices the new
  platform session and enrolls the host as an owner-scoped executor for as long
  as it runs (see
  [Executor-Enrollment.md §2.4](../Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)).
  `ah login` pokes the running daemon so this takes effect immediately, and
  spawns one if none is running.
- **Remote control of the whole fleet from one WebUI.** Every machine you sign
  in from appears in the same dashboard; tasks you start there are placed on
  whichever machine can run them.
- **Attach to any session from any terminal.** `ah session attach` works across
  machines once a server mediates — see
  [`ah session attach`](#ah-session-attach).
- **A fleet-wide tray icon.** The menu-bar indicator switches from "agents on
  this laptop" to "agents I am running anywhere"
  ([Agent-Harbor-GUI.md](../Agent-Harbor-GUI.md) §_Fleet scope_).
- **Credential sync**, as specified in
  [Platform-Login-and-Credential-Sync.md](../Platform-Login-and-Credential-Sync.md).

`--no-sync` stops after authentication (no vault enrollment). It does **not**
disable fleet enrollment; use `ah enroll pause <name>` for that, or stay signed
out. If the tenant's policy does not grant `executor.self_enroll`, login
succeeds and reports that this machine cannot join the fleet — you can still
reach the fleet's other machines.

Signing in is optional. Every Agent Harbor feature that does not inherently
require a second machine works fully signed out, and onboarding's sign-in step
is skippable.

`ah logout` revokes the local platform session and locks the local vault. It
also tears down the automatic enrollment for that server and wipes its identity
material, so the machine leaves the fleet; operator-installed enrollments
(`ah enroll install`) on the same host are untouched. `--all` attempts
best-effort remote sign-out, `--wipe` deletes local synced ciphertext objects,
and `--forget-device` is currently a scaffold for platform device
de-enrollment.

#### ah desktop

```text
ah desktop <SUBCOMMAND> [OPTIONS]
```

DESCRIPTION

Accepted desktop automation command family for diagnostics, accessibility tree inspection, UI actions, screenshots/recordings, OCR, speech capture, remote-view sessions, agent-owned browser profiles, and MCP server mode.

Implemented subcommands:

- `doctor`, `tree`, `find`, `element`, `text`, `wait`
- `action`, `focus`, `type`, `key`, `click`, `scroll`, `drag`
- `run-script`, `launch`, `list-apps`
- `screenshot`, `record`, `record-start`, `record-stop`
- `remote-view-start`, `remote-view-stop`, `remote-view-status`
- `login-session`
- `ocr`, `sr-start`, `sr-stop`, `sr-get-speech`, `sr-last-utterance`, `sr-navigate`, `sr-speak-element`, `sr-assert-speech`
- `profile-create`, `profile-login`, `mcp-server`, `session`

On Linux, `ah desktop login-session` chooses its surfacing mode at runtime.
When AH is running on the user's own machine with a usable desktop session
(`$WAYLAND_DISPLAY` or `$DISPLAY` present, no REST/remote-command environment
active, and the CLI attached to an interactive TTY), it opens the login
browser as a real top-level window and skips the nested-compositor/wayvnc
remote-view stack. When AH is remote-managed, REST-backed, or otherwise
headless/non-interactive, it uses the existing WebUI `/remote-view` flow
backed by wayvnc + noVNC.

#### ah desktop login-session

```text
ah desktop login-session [--profile <NAME>] [--service <chatgpt|claude|gemini|grok>] [--novnc <HOST:PORT>] [--vnc <HOST:PORT>]
```

DESCRIPTION

Open an interactive login session for an agent-owned browser profile on Linux.
The command reuses the managed Chromium profile under the selected Agent Browser
Profile, waits until login is detected, and then exits. The login window is
surfaced either as a real top-level desktop window or through the WebUI
`/remote-view` flow, depending on where AH is running.

This command remains Linux-only for the interactive-login surface. macOS M8 now
supports browser survey plus best-effort session import through the broader
managed login-acquisition workflow, but the macOS interactive-login surface is
still deferred to M9.

Current browser selection is provider-driven:

- `gemini` launches a real Chromium-family browser with
  `--password-store=basic` so Google-backed login can complete in a non-Electron
  browser while still writing cookies into the managed profile. The current
  Linux M4 browser survey accepts Google Chrome, Chromium, Microsoft Edge, or
  Brave for this path.
- `chatgpt`, `claude`, and `grok` keep using the Electron automation host for
  the interactive login window in the current Linux M4 implementation.

Surface selection is automatic on Linux:

- Local desktop: chosen only when AH is running locally, a display server is
  available (`$WAYLAND_DISPLAY` or `$DISPLAY`), no REST/remote-command
  environment is active, and the CLI is attached to an interactive TTY.
- Remote/headless: if AH is REST-backed or remote-managed, if no display is
  available, or if stdin/stdout is non-interactive, AH keeps using the nested
  compositor + wayvnc + noVNC path, and the user completes login through the
  WebUI `/remote-view` page.

By default the login lifetime is unbounded and ends when authentication is
detected or the user aborts with Ctrl-C. Set `AH_LOGIN_TIMEOUT_SECS` to an
integer in the range `0..=3600` to enforce a timeout; `0` or an unset variable
means no timeout. For remote-view mode, `--novnc` and `--vnc` must bind to
loopback IP literals only; `localhost` is rejected.

This is also the Linux interactive-login surface used by the managed
login-acquisition workflow from `ah ask` / `ah agent ask-expert` whenever a
browser-backed provider needs reauthentication. On macOS today, that broader
workflow can still recover via browser survey + best-effort session import, but
if import fails it cannot yet surface this interactive command path. That macOS
M8 import support currently applies to the managed login-acquisition flow, not
to the older `ah browser-profiles discover` / `import-cookies` helpers.

Prerequisites and operational notes:

- The selected `--profile` must already exist as an Agent Browser Profile.
  Create it first with `ah browser-profiles create <NAME>` when needed.
- For `--service gemini`, AH launches a real Chromium-family browser and
  expects one to be installed on the host. Linux M4 currently surveys for
  Google Chrome, Chromium, Microsoft Edge, or Brave.
- In remote-view mode, `--novnc` and `--vnc` stay loopback-only by design and
  must use loopback IP literals (`127.0.0.1`, `::1`, or `[::1]`); hostname
  aliases such as `localhost` are rejected.
  The WebUI reaches noVNC through AH's same-origin `/novnc/` proxy rather than
  by exposing those listeners directly.
- Common failure cases are: missing profile, missing Chromium-family browser
  for `gemini`, a login window that exits before authentication is detected, or
  a non-loopback `--novnc`/`--vnc` endpoint in remote-view mode.

OPTIONS

- `--profile <NAME>`: Agent-owned browser profile to update. Default: `default`.
- `--service <chatgpt|claude|gemini|grok>`: Service whose login page to open.
  Default: `chatgpt`.
- `--novnc <HOST:PORT>`: noVNC bind address for remote-view mode. Default:
  `127.0.0.1:6080`.
- `--vnc <HOST:PORT>`: VNC bind address for remote-view mode. Default:
  `127.0.0.1:5900`.

ARGUMENTS

None.

Examples

```bash
# Open a local desktop login window for the default profile.
ah desktop login-session --service chatgpt

# Launch the real Chromium login path for Gemini in a named profile.
ah desktop login-session --profile work --service gemini

# Bind a remote-view login session to 15 minutes.
AH_LOGIN_TIMEOUT_SECS=900 ah desktop login-session --service gemini
```

```text
`ah onboard`

## DESCRIPTION
  Launches an interactive onboarding wizard that configures `ah` for first-time use (or reconfiguration). It auto-detects supported tools on the system, walks through mandatory and optional steps, and persists the selected setup to the `ah` config file.

## OPTIONS
  No options.

## ARGUMENTS
  No arguments.

## EXIT STATUS
  0   Onboarding completed successfully
  1   Onboarding failed (missing requirements, user cancelled, or config write error)
```

**Complete Specification:** See [User-Onboarding.md](../User-Onboarding.md) §TUI Onboarding.

## Examples

```sh
# First-time setup (interactive wizard)
ah onboard

# Re-run onboarding to change multiplexer/agents (uses current config as defaults)
ah onboard

# After successful onboarding
ah tui
```

```

```



---
[← Back to CLI Overview](README.md)
