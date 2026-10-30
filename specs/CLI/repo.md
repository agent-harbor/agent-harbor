# AH CLI: Repositories, Projects, and Instructions

[← Back to CLI Overview](README.md)

---

## 5) Repositories and Projects

### ah repo list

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

### ah repo scan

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

### ah repo show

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

### ah repo add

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

### ah repo remove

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

### ah repo branch

The `ah repo branch` command group provides comprehensive branch management capabilities for repositories in the catalog. All subcommands support the `-C/--directory` option to specify a repository by path, name, or ID from the catalog.

#### ah repo branch list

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

#### ah repo branch show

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

#### ah repo branch create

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

#### ah repo branch delete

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

### ah workspace list

```text
ah workspace list

DESCRIPTION
  List workspaces. Local mode lists local workspace groups; remote mode lists server-defined workspaces. When `--agent codex-cloud` is specified, the list returns workspaces from the Codex Cloud service.
```

### ah workspace create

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

## 5a) Repo Init & Instructions

### ah repo init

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

### Planned Changes: Enabled Practices

☐ Make `ah repo init` enable practice Extensions (`categories = ["practice"]`)
and set their options in the repository's `.agents/config.toml`, using the
existing configuration writer. The setup questions are the practices' option
schemas; exclusive slots (branching model, build tool) are offered as one choice
each. The agents branch workflow and reprobuild are independent choices.

Existing tooling flags map to practices as they become available
(`--task-runner repro` and `--devenv repro` select `reprobuild`). Preserve
explicit selections on rerun, respect pins and slot conflicts, and show inferred
selections for user choice. Dry run displays the proposed configuration delta,
assembled prompt, and practice-owned schedules and persistent agents without
writes, registration, or task launch. Later sessions assemble prompts from the
effective configuration, and the server reconciles owned resources from it. See
[Enabled Practices](../Enabled-Practices.md#repository-initialization).

Practice selection happens in the `ah repo init` process, **before** the
agentic task launches. The delegated task keeps running in non-interactive
assume-yes mode and asks no practice question; it starts after the selections
are written, so its session assembles its prompt from them. Selections come
from option flags, an interactive front end, or both:

```text
  --practice <NAME>                        Enable a practice at repository scope (repeatable)
  --no-practice <NAME>                     Write an explicit `enabled = false` (repeatable)
  --practice-option <NAME>.<KEY>=<VALUE>   Set a practice option (repeatable)
  --accept-inferred                        Apply the selections inferred from repository files
  --non-interactive                        Never ask; fail where an answer is missing
```

- **Interactive** — when standard input and output are terminals and
  `--non-interactive` is absent. Each exclusive slot is one question whose
  choices are its providers and "none"; every other practice is a yes/no
  question; each enabled practice's options are then asked from its option
  schema, with existing explicit values or defaults pre-filled. An inferred
  selection is pre-selected and shown with the file or branch that suggested it,
  but takes effect only when the user accepts that answer. A question answered
  by a flag is not asked.
- **Non-interactive** — otherwise. Nothing is asked. Flags apply; existing
  explicit values are kept; options take their schema defaults. Inferred
  selections are listed with their evidence and applied only with
  `--accept-inferred`. A required option with no value, a pinned key, or a
  second provider of an exclusive slot is reported, naming the flag that would
  resolve it or the pinning scope, and nothing is written.

Inference reads repository files and remote branch names only, and enables
nothing on its own: `repro.nim` or `repro-workspace.toml` suggests
`reprobuild`; an `agents` branch on the remote suggests
`agents-branch-workflow` with `repository-class = "product"`; a `specs/`
directory with `.milestones.org` files keeps `spec-driven-development`.

`--dry-run` resolves selections the same way (and may ask in a terminal), then
prints, without writing, registering or launching: the configuration delta (each
key with its current value and origin and its new value), the assembled prompt
of the initialization task, and the schedules and persistent agents the
practices would own. It replaces today's output, which is the composed task
prompt alone. `--json` adds a `practices` object to the result — `selected`,
`inferred` (with evidence), `applied`, `conflicts` — and, for a dry run, the
`delta`, `prompt` and `ownedResources` fields.

### Repo init templates — Provisional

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

### ah repo instructions create — Provisional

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

### ah repo instructions link — Provisional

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

### ah health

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
  --proxy-state-dir <DIR>      Also check the CA of the `llm-api-proxy serve-remote --state-dir` DIR on this host
```

Behavior:

- **Proxy trust** (🚧 implemented, macOS verification pending; [RLP-AREQ4](../Remote-LLM-Proxy.md#rlp-areq4-a-privileged-repair-command-named-by-ah-health)): one entry per proxy CA (the local proxy's device CA, the remote proxy's CA of the configured `[llm-proxy]` server, and the CA of `--proxy-state-dir`), reporting whether it is name-constrained, where its private key is kept (OS secret store, a systemd credential, a file, missing) and, on macOS, whether it is trusted for SSL, plus any stale CA Agent Harbor trusted earlier. What each check means is defined in [Remote-LLM-Proxy-Trust.md § CA trust and key custody](../Remote-LLM-Proxy-Trust.md#-ca-trust-and-key-custody). A failing entry is a warning that names `ah health fix-proxy-trust`; it does not change the exit status. With `--json` the section is the `proxy_trust` array, one object per CA with `ca` (`local`, `remote`, `serve-remote`), `sha256`, `name_constrained`, `key_storage` (`os-store`, `systemd-credential`, `file`, `missing`, `none`; `systemd-credential` is a serve-remote key kept as the encrypted systemd credential `agent-harbor.llm-proxy-ca-key`, known from the proxy's own record `ca-key-source.json` or read from `$CREDENTIALS_DIRECTORY` when the command runs inside the unit, decision Q62), `trusted` (macOS; `null` elsewhere) and `problems` (strings), plus `stale: true` on an entry for a CA Agent Harbor trusted earlier that is no longer current (the field is omitted otherwise), and `report_unavailable` (the reason) on an entry for a remote CA Agent Harbor trusted earlier whose currency cannot be told because the server's CA report is unavailable (decision Q105, [Remote-LLM-Proxy-Trust.md § The server's CA report is unavailable](../Remote-LLM-Proxy-Trust.md#the-servers-ca-report-is-unavailable); omitted otherwise). `ah health` asks no server: a remote CA is judged against the one the device last verified, and with none cached the report counts as unavailable. Such an entry passes, keeps its trust, and its line says why. On Linux there is no `local` entry: the local proxy signs with a per-session CA whose key never leaves the proxy process. If the checks cannot run at all, `proxy_trust` is `{ "error": "..." }`.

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

### ah health fix-proxy-trust

> 🚧 Implemented ([RLP-AREQ4](../Remote-LLM-Proxy.md#rlp-areq4-a-privileged-repair-command-named-by-ah-health)); the privileged macOS steps await their verification on a Mac.

```text
ah health fix-proxy-trust [OPTIONS]

DESCRIPTION
  Install or repair the trust of Agent Harbor's proxy CAs and the custody of
  their private keys, explaining each change and asking before making it.

OPTIONS
  --proxy-state-dir <DIR>      Also repair the CA of the `llm-api-proxy serve-remote --state-dir` DIR on this host
  --dry-run                    Explain the changes that would be made and make none
  --json                       Emit the checks and the changes as JSON
  --yes                        Answer yes to every question except deleting a key file, and make the
                               changes without a terminal (the installer's step)
```

Behavior:

- Runs the proxy trust checks of `ah health` and repairs each failing one, as specified in [Remote-LLM-Proxy-Trust.md § CA trust and key custody](../Remote-LLM-Proxy-Trust.md#-ca-trust-and-key-custody): it creates a missing device CA, moves a CA private key stored in a file into the OS secret store, and on macOS trusts the current proxy CAs and removes the trust of stale ones Agent Harbor added.
- **Each change is explained, then confirmed.** Before each change it prints what it will change and why (the CA's fingerprint and role, the file or trust setting concerned) and asks `[y/N]` on the terminal. Deleting a key file is a separate question, asked only after the key was stored in the OS secret store and read back identical. A declined change is skipped and reported.
- **An administrator's authorization** is needed only for the macOS trust settings, and since macOS 11 such a change needs an interactive authorization that macOS shows on the Mac's own screen, even for root. The command runs `security` as the user, from its own process (no root, no `sudo`, no `osascript`), so that macOS shows its own dialog asking for an administrator's name and password: `security add-trusted-cert -d -r trustRoot -p ssl -k <login keychain>` trusts a CA in the admin trust settings with the certificate in the user's login keychain, and `security remove-trusted-cert -d` followed by `security delete-certificate -Z <SHA-1> <login keychain>` removes a stale one (🚧 decision Q107, unverified on a Mac; [Remote-LLM-Proxy-Trust.md § Trusting a CA without root](../Remote-LLM-Proxy-Trust.md#trusting-a-ca-without-root)). Run under `sudo`, it refuses the trust changes, since the certificate would go into root's keychain. A copy of a stale CA in the System keychain (an earlier version's) is left there untrusted, and the command names the `sudo security delete-certificate` that deletes it. The command never reads, stores or passes the password. On Linux no change needs administrator rights.
- **A session that cannot answer the authorization** (🚧 decision Q102, unverified on a Mac; [Remote-LLM-Proxy-Trust.md § A session that cannot answer the authorization prompt](../Remote-LLM-Proxy-Trust.md#a-session-that-cannot-answer-the-authorization-prompt)). The command makes no trust change, and does not ask about one, in three cases: it runs outside the Mac's graphical login session (an SSH session), nobody is at the Mac's screen, or another user is. Each trust change is then `failed` with `reason: needs-console-user`. The message says that the change needs the user at the Mac's own screen, or over Screen Sharing, and names the command to run from a terminal there. The message is printed before the changes and again as the last line, and the command exits `1`. A session that only looks remote while its user is at the screen (an SSH or tmux session in that user's graphical session) still attempts the change, after a notice that the authorization appears on the Mac's own screen. A change that fails, is cancelled or is refused is reported with the cause: `interaction-not-possible` (macOS could not present the authorization; this is not always because nobody was at the screen), `authorization-canceled` or `authorization-denied`.
- **Without a terminal** (stdin or stdout not a TTY) it makes no change, prints the changes it would make, and exits `1` when any check fails. `--dry-run` does the same on a terminal.
- **`--yes`** (the installer's step, [Remote-LLM-Proxy-Trust.md § Installation hooks](../Remote-LLM-Proxy-Trust.md#installation-hooks)) makes every change but deleting a key file without asking and without a terminal; each change is still explained. The key-file deletion is declined, so the file stays and its check keeps failing until the operator runs the command without `--yes`.
- It also restores a stored key's Keychain access list that lets any application read the key or names other binaries than this installation's `ah` and `llm-api-proxy`, or whose device CA key this build of `ah` may not read without an approval, as after an upgrade (it stores the key again; macOS first asks to release the old item to this build, and "Always Allow" is the one approval an upgrade needs; decision Q108, [Remote-LLM-Proxy-Trust.md § Keychain access after an upgrade](../Remote-LLM-Proxy-Trust.md#keychain-access-after-an-upgrade)). On a headless Linux proxy host it names the steps that keep a serve-remote key as a systemd credential instead (decision Q62, [Remote-LLM-Proxy-Trust.md § A headless Linux proxy host](../Remote-LLM-Proxy-Trust.md#a-headless-linux-proxy-host)), and when it runs in the serve-remote unit's credential context (`systemd-run` with the unit's `User=` and `LoadCredentialEncrypted=`) and reads that credential holding the key, it asks before deleting the key file, as it does once the OS secret store holds the key; on serve-remote's record of an earlier load alone it keeps the file and names that command. A key it cannot place (no OS secret store on a Linux host; a serve-remote key that is gone, which needs `llm-api-proxy serve-remote rotate-ca`) is reported as a `skipped` change with the reason.
- **A remote CA is removed only on a valid report** (decision Q105, [Remote-LLM-Proxy-Trust.md § The server's CA report is unavailable](../Remote-LLM-Proxy-Trust.md#the-servers-ca-report-is-unavailable)). When a remote CA Agent Harbor trusted earlier is not the one the device last verified, the command asks the server for its CA report (`GET /api/v1/llm-proxy/registration`, at most 20 seconds). Only a valid report naming another CA makes it stale and offers to remove its trust. When the report is unavailable (no answer, a non-`200` status, an answer that is not JSON, such as a web page, or not a registration) the CA keeps its trust, no removal is offered, and its entry says "the server's CA report is unavailable (<reason>)"; this fails no check. A report the configured `ca-sha256` pin disagrees with also keeps the trust and offers no removal, but it is a problem on the entry that names both fingerprints, so the run exits `1`.
- It never trusts a CA that lacks the name constraints or whose fingerprint differs from the server's report, and never disables certificate verification.

Output and exit codes:

- `0`: every proxy trust check passes after the run (or already passed), and no change failed or was declined. An unavailable server CA report (Q105) fails no check; the summary then reads `Proxy trust: OK, but the server's CA report is unavailable (see below)`.
- `1`: the repair did not complete. Either a check still fails, or a change failed or was declined (even when the checks read afterwards pass). Causes include a declined change, a refused or cancelled authorization prompt, a session that cannot answer the prompt (Q102), a change that failed, and a run that made no change because there was no terminal or `--dry-run` was given. The summary's `Proxy trust: WARNING` and exit `1` always go together.
- `2`: invalid arguments.
- With `--json`: `{ "checks": [...], "changes": [ { "ca", "sha256", "action", "outcome" } ] }`, where `checks` has the shape of `ah health --json`'s `proxy_trust`, `action` is one of `create-device-ca`, `move-key-to-os-store`, `delete-key-file`, `restrict-key-access`, `trust-ca`, `untrust-stale-ca`, and `outcome` one of `done`, `declined`, `failed`, `skipped`; a `failed` change, and one `skipped` because it cannot be made on this host, also carries `detail`, the reason. A failed trust change whose cause is known carries `reason` (`needs-console-user`, `interaction-not-possible`, `authorization-canceled`, `authorization-denied`; Q102). A rollout can use it to tell a Mac that needs someone at its screen, or whose authorization could not be presented, from another failure. With `--json` the explanations and questions go to stderr.

---

[← Back to CLI Overview](README.md)
