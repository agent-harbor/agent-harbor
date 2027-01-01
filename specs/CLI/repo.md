<!-- cspell:words HLTH PLCS tccutil hyprctl focuswindow WINDOWID fevil fadmin ccount guiassert -->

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
                                           (with --template: print the template plan, write nothing)
  --template <NAME>                        Apply a workspace template to the repository as a single-repo
                                           workspace instead of delegating to an agent; an alias for
                                           `ah workspace init --template <NAME> <PATH>`. Conflicts with
                                           PROJECT-DESCRIPTION and --agent.
  --set <KEY=VALUE>                        With --template: override a template option (repeatable)
  --with <CONNECTOR>                       With --template: enable a department SaaS connector (repeatable)

ARGUMENTS
  PROJECT-DESCRIPTION                      Description of the project
```

Workspace templates: `ah repo init --template <NAME>` runs no agent. It forwards `--path` (default: the current directory), `--dry-run`, `--set`, `--with` and the global `--json` to [`ah workspace init`](workspace.md#ah-workspace-init) with the repository as the workspace root, so the result is exactly what that command produces; the other flags of this command are the agent-driven flow's and do not apply.

Behavior and defaults:

- Defaults: `--vcs git`, `--task-runner just`, `--devenv nix`, `--devcontainer auto`, `--direnv auto`, `--branch repo-init`.
- Agent-driven initialization: `ah repo init` composes a prompt from `ah-lib/workflows/repo-init.md` and delegates execution to `ah task create` in non-interactive assume-yes mode. The selected flags become prompt fragments, and `--dry-run` prints the composed prompt without launching an agent. Where a handed-over sandbox spec is refused ([Sandbox-Spec § Crossing process boundaries](../Sandboxing/Sandbox-Spec.md#crossing-process-boundaries)), the command is refused too (exit code `2`) and names the ways that work: `--dry-run` with an agent started directly, and `--template`.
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
  runs it via `devcontainer exec --workspace-folder <repo>`. The script
  is the repository's code, so it runs directly on the host only with
  `--host`. When no healthcheck script is present, `--host` runs
  `just health` / `make health` in the repo root instead. Without
  `--host` the command never runs the repository's code on the host.

ARGUMENTS
  PATH                    Repository path (default: current directory).

OPTIONS
  --host                  Skip the `devcontainer exec` path and run
                          the healthcheck, or `just health` /
                          `make health` when the project has no
                          healthcheck script, directly on the host. Useful
                          when iterating on the script itself without
                          rebuilding the container.
  --json                  Forward `--json` to the underlying
                          healthcheck script and echo its structured
                          output verbatim.

BEHAVIOR
  Resolution strategy (in order):
    1. Look for `<repo>/.devcontainer/ah-healthcheck`.
    2. If present AND `--host` was passed, run it directly.
    3. If present AND `devcontainer exec` is available, invoke
       `devcontainer exec --workspace-folder <repo> --
       .devcontainer/ah-healthcheck [--json]`.
    4. If present, without `--host` and with no `devcontainer` CLI on
       PATH, run nothing and exit with an error. The message names the
       missing CLI and `--host`, and says that `--host` runs the
       repository's script on this computer.
    5. If absent AND `--host` was passed, try `just health` /
       `make health` in the repo root.
    6. If absent without `--host`, run nothing and exit with an error,
       with or without the `devcontainer` CLI. The message names the
       script it looked for. When the project has a Justfile or a
       Makefile, it also says that `--host` runs the repository's own
       `just health` or `make health` on this computer.
    7. If none of the above are available, exit with an error.

  _Approved 2026-12-26 by the principles council (q-20261225T105443-37c81e)._
  This covers steps 2, 4, 5 and 6, and what the description and `--host`
  say about running on the host.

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
  --skip-desktop               Skip the desktop automation checks (proposed, HLTH-REQ1)
  --checks <ID,...|all>        Run only the named registry checks and print their issues; with
                               --json prints {schemaVersion, checks, issues} and nothing else
                               (proposed, HLTH-REQ1; the Electron Health page's contract)

SUBCOMMANDS
  fix-proxy-trust              Install or repair proxy CA trust and key custody
  fix-accessibility            macOS: raise the Accessibility grant prompt (proposed, HLTH-REQ2)
  fix-screen-recording         macOS: raise the Screen Recording grant prompt (proposed, HLTH-REQ2)
  fix-daemon                   Restart the daemon from the current build, through launchd on macOS (proposed, D4)
```

Behavior:

- **Desktop automation** (☐ proposed, [HLTH-REQ1](#hlth-req1-ah-health-is-the-one-place-that-reports-desktop-automation-readiness)): the capability report that `ah desktop doctor` prints today, as the `desktop_automation` section of `ah health`. See [Check registry and issues](#check-registry-and-issues-proposed).

- **Proxy trust** (🚧 implemented, macOS verification pending; [RLP-REQ4](../Remote-LLM-Proxy.md#rlp-req4-a-privileged-repair-command-named-by-ah-health)): one entry per proxy CA (the local proxy's device CA, the remote proxy's CA of the configured `[llm-proxy]` server, and the CA of `--proxy-state-dir`), reporting whether it is name-constrained, where its private key is kept (OS secret store, a systemd credential, a file, missing) and, on macOS, whether it is trusted for SSL, plus any stale CA Agent Harbor trusted earlier. What each check means is defined in [Remote-LLM-Proxy-Trust.md § CA trust and key custody](../Remote-LLM-Proxy-Trust.md#-ca-trust-and-key-custody). A failing entry is a warning that names `ah health fix-proxy-trust`; it does not change the exit status. With `--json` the section is the `proxy_trust` array, one object per CA with `ca` (`local`, `remote`, `serve-remote`), `sha256`, `name_constrained`, `key_storage` (`os-store`, `systemd-credential`, `file`, `missing`, `none`; `systemd-credential` is a serve-remote key kept as the encrypted systemd credential `agent-harbor.llm-proxy-ca-key`, known from the proxy's own record `ca-key-source.json` or read from `$CREDENTIALS_DIRECTORY` when the command runs inside the unit, decision Q62), `trusted` (macOS; `null` elsewhere) and `problems` (strings), plus `stale: true` on an entry for a CA Agent Harbor trusted earlier that is no longer current (the field is omitted otherwise), and `report_unavailable` (the reason) on an entry for a remote CA Agent Harbor trusted earlier whose currency cannot be told because the server's CA report is unavailable (decision Q105, [Remote-LLM-Proxy-Trust.md § The server's CA report is unavailable](../Remote-LLM-Proxy-Trust.md#the-servers-ca-report-is-unavailable); omitted otherwise). `ah health` asks no server: a remote CA is judged against the one the device last verified, and with none cached the report counts as unavailable. Such an entry passes, keeps its trust, and its line says why. On Linux there is no `local` entry: the local proxy signs with a per-session CA whose key never leaves the proxy process. If the checks cannot run at all, `proxy_trust` is `{ "error": "..." }`.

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

### Requirements for `ah health` `[status:proposed]`

Stated by the operator on 2026-11-02 and captured here as proposed. They become
authoritative only when the developer confirms them
([Spec-Driven-Development](../../ah-lib/guides/Spec-Driven-Development.md#requirements-vs-design)).
Nothing below is implemented unless marked ✓. Decisions awaiting the operator
are in [Open design choices](#open-design-choices-for-ah-health-proposed).

#### HLTH-REQ1: `ah health` is the one place that reports desktop automation readiness

☐ Proposed. `ah health` reports everything `ah desktop doctor` reports, and
`ah desktop doctor` stops being a second diagnostic surface. Observed: on a Mac
without the Accessibility grant, `ah health --json` has a `desktop_automation`
entry for `accessibility-permission` in state `unavailable` with reason code
`accessibility_permission_denied`, and an `issues` entry that names the command
that fixes it; the same run on Linux reports the Linux capability entries and
no grant issue. Why: the operator asked that the doctor surface be retired in
favor of `ah health`; two surfaces for "is this host ready" disagree over time
and a user has to know which one to run.

#### HLTH-REQ2: The macOS grants can be requested from `ah health`

☐ Proposed. `ah health fix-accessibility` and `ah health fix-screen-recording`
make the OS ask the user for the grant, and say what the user must still do in
System Settings. Observed: on a Mac without the grant, running the command
shows the OS prompt (or, where the OS no longer shows it, opens the right
System Settings pane), prints the remaining steps, and exits non-zero until the
grant is present; run again after granting, it makes no request and exits `0`;
on Linux and Windows it says the grant does not exist there and exits `0`.
Why: today the only trigger is `ah desktop doctor --request-permissions`, which
is a flag of a diagnostic command and not discoverable from the place a user
is told the grant is missing.

#### HLTH-REQ3: The Electron app shows the same health, with a fix button per issue

☐ Proposed. Design and states:
[Agent-Harbor-GUI.md § Health page](../Agent-Harbor-GUI.md#health-page-proposed).
Observed: with the daemon stopped, or running as another build, the Health page
still opens and lists that as an issue; with a missing grant it lists the grant
and a button that raises the OS prompt. Why: a user whose desktop automation
silently returns empty accessibility trees should find the cause in the app,
not in a terminal.

### Current behavior (investigated 2026-11-02)

| #   | Fact                                                                                                                                                                                                                                                                                                                                           | Where                                                                                                                                                                                                |
| --- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| H1  | `ah health` is not a registry. `HealthArgs::run` calls each collector in turn and builds the JSON object by hand (`credentials`, `fuse`, `environment`, `browser_doctor`, `local_state`, `session_root`, `leaks`, `proxy_trust`, plus the formatter's agent and `fs_snapshot` keys). There is no common check type, severity or fix reference. | `crates/ah-cli/src/health/mod.rs:164-345`                                                                                                                                                            |
| H2  | The only exit-status effect is an agent that is present but unauthenticated (`1`, unless `--check-agent-credentials=skip` or `debug`). Proxy trust is "reported, never fatal".                                                                                                                                                                 | `health/mod.rs:285-290`, `:412-418`, `:268-272`                                                                                                                                                      |
| H3  | The one fix action is the subcommand `fix-proxy-trust`. It runs the checks, then a `repair` over a `Conversation` trait (`say`, `confirm`), in `Mode::Apply` or `Mode::Explain`; it reports `Change { action, outcome, detail, reason }`; exit `0` only when every check passes and no change failed or was declined.                          | `health/mod.rs:148-153`, `:164-170`; `health/proxy_trust/repair.rs:48-100`, `:125-195`; `health/proxy_trust/production.rs:186-209`                                                                   |
| H4  | Its test seam is debug-build-only: an environment variable names a JSON script, and the command runs against fakes (in-memory key store, scripted `security`). A release build cannot be pointed at it.                                                                                                                                        | `health/proxy_trust/test_seam.rs:1-60`                                                                                                                                                               |
| H5  | `ah health` has no desktop-automation section and no daemon section. `ah desktop doctor` builds a `CapabilityReport { host, executionMode, substrate, capabilities[] }` per OS; `--request-permissions` raises the Accessibility dialog on macOS (native) or calls GuiAssert `permissions --request accessibility` (GuiAssert substrate).      | `use_cmd/desktop/doctor.rs:34-60`, `:464-480`, `:827-905`; `use_cmd/desktop/substrate.rs:1405-1441`; `use_cmd/desktop/mod.rs:86`                                                                     |
| H6  | The native macOS report probes Accessibility (`AXIsProcessTrustedWithOptions`) but not Screen Recording: `screenshot` is reported `available` with the note that it is a distinct grant, "available-but-unverified". The capture code recognises a denied grant only after a failed `screencapture`.                                           | `use_cmd/desktop/macos_substrate.rs:178-186`; `doctor.rs:884-899`; `use_cmd/desktop/macos_capture.rs:416-440`                                                                                        |
| H7  | The GuiAssert contract already has a four-grant `permissions` verb (`screenRecording`, `accessibility`, `inputSynthesis`, `desktopAccess`, each `granted`, `denied`, `not-determined`, `not-applicable`, `unknown`) and `--request screen-recording\|accessibility`; the binding exposes it.                                                   | `crates/ah-desktop-guiassert/src/contract.rs:555-585`; `src/requests.rs:165-168`; `src/client.rs:340`                                                                                                |
| H8  | `ah desktop doctor` is public and documented (CLI spec, Computer-Use spec, docs page), and is called by in-repo scripts and tests as the capability gate.                                                                                                                                                                                      | `specs/CLI/desktop.md:26`; `specs/Computer-Use/Computer-Use.md:436,447`; `tests/computer-use/e2e_linux_doctor_reports_capabilities.sh`; `crates/ah-cli/tests/desktop_substrate_selection.rs:234,277` |
| H9  | The daemon's build identity (channel and checkout id) is in its PID file; a client already compares it with its own and names both builds. Today that is only logged by `ensure_daemon_running`; `ah daemon status` reads the PID file.                                                                                                        | `crates/ah-server/src/client.rs:361-375`, `:623-640`; `crates/ah-cli/src/daemon/mod.rs:187-188`                                                                                                      |
| H10 | On macOS the grant checks and the request run in the calling `ah` process, so they are about the terminal or tmux that hosts it; no part of `ah health` asks the daemon.                                                                                                                                                                       | `use_cmd/desktop/macos_substrate.rs:178-206`; `doctor.rs:464-480`                                                                                                                                    |

The repository holds no earlier record of the instruction to retire the doctor
surface (searched `specs/`, `milestones/`, `issues/`); this section is its
first written form.

### Check registry and issues `(proposed)`

Serves: HLTH-REQ1, HLTH-REQ2, HLTH-REQ3.

The collectors of H1 are not rewritten. A registry is added beside them, and
the checks the Electron page and the fix actions need are written against it.
The existing sections keep their JSON keys and meaning, so no current consumer
changes.

```rust
/// One diagnosis. Cheap to run, read-only, and never raises an OS prompt.
#[async_trait]
trait HealthCheck: Send + Sync {
    fn id(&self) -> &'static str;                    // "desktop", "proxy-trust", "daemon"
    fn applies_to(&self) -> PlatformSet;             // not-applicable checks produce no issue
    async fn run(&self, ctx: &HealthContext) -> CheckReport;
}

struct CheckReport {
    id: &'static str,
    status: CheckStatus,        // ok | warning | failed | not-applicable | unknown
    section: serde_json::Value, // the legacy section, unchanged (e.g. the CapabilityReport)
    findings: Vec<Finding>,
}

struct Finding {
    issue_id: String,           // stable: "desktop.accessibility-grant-missing"
    severity: Severity,         // info | warning | error
    summary: String,            // one sentence, no secrets
    detail: Option<String>,
    fix: Option<FixRef>,        // None: remedy text only
}

struct FixRef {
    action: &'static str,       // "fix-accessibility"
    argv: Vec<String>,          // ["ah","health","fix-accessibility"]
    interactive: bool,          // raises an OS dialog or needs the user at the screen
    privileged: bool,           // true only for the macOS trust change of fix-proxy-trust
}
```

First registry entries: `desktop` (wraps the `CapabilityReport` of H5 and adds
the Screen Recording probe H6 lacks, both read from the daemon through the grant
service below),
`proxy-trust` (wraps the existing check; its problems become findings that
reference `fix-proxy-trust`), and `daemon` (compares the PID-file build
identity with this binary's, H9, and reads `ah daemon status`; it connects to
nothing, so a hung or foreign daemon cannot hang the check). Issue ids:
`desktop.accessibility-grant-missing`, `desktop.screen-recording-grant-missing`,
`desktop.identity-unstable` (macOS),
`desktop.dependency-missing.<feature>` (Linux; remedy text, no fix),
`proxy-trust.<ca>.<problem>`, `daemon.build-mismatch`, `daemon.not-running`, `daemon.unreachable`.

**Inbox wait-state backfill (`inbox`, added 2026-11-18, milestone M16).** The
`inbox` check reads the running daemon's `GET /api/v1/inbox` (rows only, no
session history) with a 5-second timeout, and only when the PID file says the
daemon runs; it starts nothing. While the daemon is still building the
persisted wait state of its sessions
([Session-Activity-States.md § The wait state is kept per session](../Session-Activity-States.md#the-wait-state-is-kept-per-session)),
it reports the `info` finding `inbox.backfill-in-progress`, whose summary is
the progress line (`inbox backfill: 4380/4612 sessions indexed, 232 not yet
indexed`); its status stays `ok`. A daemon that does not answer leaves it
`unknown`, a daemon that is not running `not-applicable`, both without a
finding.

**Browser automation host (`automation-host`, added 2026-11-23, milestone
BPP-M2p).** `ah` starts without the Electron app, so this check lists what a
command that needs the automation host would fail on
([Packaging.md § Package Hierarchy](../Packaging.md#package-hierarchy), last
paragraph: "`ah health` lists the same"). It resolves the app exactly as those
commands do, then runs the dynamic loader's listing (`ldd`, else the glibc
loader's `--list`) on it, and checks for a display; it starts nothing else. Each
problem is a `warning` finding with remedy text and no fix action (the remedy is
a package install), and the check's status is `warning` while any is present:
`automation-host.app-missing` (no app: it is part of the `agent-harbor` package
on Linux, the DMG or cask on macOS, the MSI on Windows),
`automation-host.library-missing` (Linux; the summary names each library the
loader cannot find) and `automation-host.sway-missing` (Linux; neither
`WAYLAND_DISPLAY` nor `DISPLAY` is set and neither `sway` nor the `weston`
fallback is on `PATH`). A command that needs the host fails with the same text.

<!-- M2P-A2 (the `automation-host` check and its three issue ids):
Approved 2026-11-25 by Zahary Karadjov (bpp-answers-2026-11-25.md Part 2). -->

**Snapshot daemon replacement (`snapshot-daemon`, added 2026-11-25, milestone
IS-M6).** The privileged snapshot daemon keeps the state of a replacement it
has not made yet in `/run/agentharborfsd/replacement-status.json`
([Daemon-Hot-Upgrades.md § Under OpenRC: idle re-exec](../Daemon-Hot-Upgrades.md#under-openrc-idle-re-exec),
"Deadline"; approved by Zahary Karadjov, 2026-11-25). This check reads that
file and nothing else; it connects to no socket. A `pending` state is the
`info` finding `snapshot-daemon.replacement-pending` and leaves the status
`ok`; an `overdue` or `failed` state is the `error` finding
`snapshot-daemon.replacement-overdue` or `snapshot-daemon.replacement-failed`
and makes the status `failed`. Each summary names the running version and,
when known, the activated one; the detail names the live work by kind and
count, how long it has waited against its deadline (or the failure's reason),
and `sudo rc-service ah-fs-snapshots-daemon restart` as the step that forces
the replacement, stopping that work. There is no fix action: forcing it stops
live work, which is the operator's decision. No file is `ok`; a host without
`/run/agentharborfsd` (no system snapshot daemon, and every platform but
Linux) is `not-applicable`; a file the user cannot read (not a member of
`agent-harbor`) or cannot parse is `unknown`, with no finding.

<!-- The check id `snapshot-daemon` and its three finding ids (QA5) Approved
by Zahary Karadjov, 2026-11-25 (bpp-answers-2026-11-25.md Part 13). -->

**Session trust files (`session-trust`, added 2026-11-30; 🚧 Linux only, not
yet approved).** A launch hands the agent trust variables that name a CA file
in the launch's directory. A process reads that file when it starts, so once
the file is gone every process the agent starts cannot verify the proxy's
certificates, and Node reports `SELF_SIGNED_CERT_IN_CHAIN`.

- Asked for by main-manager on 2026-11-30, relayed by agent-upgrades. Before
  the launch held its directory
  ([Remote-LLM-Proxy-Launch.md § Q115](../Remote-LLM-Proxy-Launch.md#refusals-that-say-why-and-the-address-a-lookup-leaves-out-decision-q115),
  "The capture directories"), the `/tmp` cleaner deleted that file ten days
  into a session.
- The check reads the environment each of the user's running processes was
  started with (`/proc/<pid>/environ`), whichever version of `ah` launched
  it. For each absolute path that `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`,
  `CURL_CA_BUNDLE`, `CODEX_CA_CERTIFICATE` or `GOOSE_CA_CERT_PATH` names and
  that does not exist, it reports one `warning` finding,
  `session-trust.missing-ca-file`.
- The finding's summary names the file and how many processes trust it. Its
  detail names the variables and up to eight process ids.
- There is no fix action: the remedy is to restart the session.
- The status is `ok` with nothing missing and `warning` with a finding. It
  is `unknown`, with no finding, when `/proc` cannot be listed. A process
  whose environment cannot be read is passed over.
- The check is `not-applicable` on every platform but Linux, until macOS
  reads other processes' environments.

**Daemon resource pressure (`daemon.fd-pressure`, `daemon.udp-sockets`,
`daemon.host-udp-pressure`).** The `daemon` check also reports whether the
daemon is leaking descriptors, so a fleet check-in sees a leak days before it
starves the host (2026-11-13: a daemon's leaked QUIC client sockets took every
ephemeral UDP port of a CI host and, with them, its DNS). Linux only; it reads
`/proc/<pid>/fd`, `/proc/<pid>/limits`, `/proc/net/udp{,6}` and
`/proc/net/sockstat` for the PID the PID file names, so it connects to nothing
and, like the rest of the check, cannot hang on a wedged daemon. Where `/proc`
cannot be read (another user's daemon, a non-Linux host) it adds no finding.

| Finding id                 | Raised when                                                                                                                | Severity                               |
| -------------------------- | -------------------------------------------------------------------------------------------------------------------------- | -------------------------------------- |
| `daemon.fd-pressure`       | the daemon holds more than 50 % of its soft `RLIMIT_NOFILE`, or more than 4096 descriptors                                 | warning; error above 80 % of the limit |
| `daemon.udp-sockets`       | the daemon holds more than 64 UDP sockets (a healthy daemon holds a handful: one QUIC client endpoint, the resolver relay) | warning; error above 1024              |
| `daemon.host-udp-pressure` | `/proc/net/sockstat` `UDP: inuse` exceeds 25 % of the host's ephemeral port range (`net.ipv4.ip_local_port_range`)         | warning; error above 50 %              |

The summary names the counts, e.g. `The Agent Harbor daemon (pid 2398886) holds
28241 UDP sockets.` The remedy is `ah health fix-daemon` (restart from the
current build). The counts are in the finding's summary and `detail`, so
`ah health --json` carries them in `issues[]` for the fleet check-ins. A healthy
daemon raises no finding. Thresholds are constants in the check, not
configuration: the point is a signal that needs no tuning.

**JSON.** `ah health --json` gains two additive keys: `desktop_automation`
(the `CapabilityReport` exactly as `ah desktop doctor --json` prints it today:
`host`, `executionMode`, `substrate`, `capabilities[]` with `feature`, `state`,
`requires`, `reasonCode`, `details`) and `issues[]`, each
`{ id, severity, summary, detail?, fix?: { action, argv, interactive, privileged } }`.
`--checks <ids|all>` runs only registry checks and prints
`{ "schemaVersion": 1, "checks": [{id,status}], "issues": [...] }`, without the
agent probes, credential, browser-profile and file-system sections, so a caller
that needs only issues neither waits for them nor receives account data.
`--skip-desktop` omits the desktop check (the Linux probes start `ffmpeg` and
`appium` and connect to loopback ports with a 250 ms timeout, `doctor.rs:100-175`).

**Exit status.** Unchanged (H2): issues never change it. A script that wants a
verdict reads `issues` or runs the fix command, whose exit status is defined
below.

**Substrate and holder.** On macOS the `desktop` check and the fix actions ask the
**daemon** ([One grant target](#one-grant-target-agent-harbor-daemon-mediated-proposed)),
which uses the substrate the platform default or `AH_DESKTOP_SUBSTRATE` selects.
There is one grant target, Agent Harbor: `holder` is the daemon's signed bundle
identity (or, under the GuiAssert substrate, GuiAssert's `permissions.identity`,
`contract.rs:573`), and is never the terminal. On Linux and Windows the check
runs in the `ah` process as `ah desktop doctor` does today.

#### The grant service (the platform seam)

```rust
trait GrantService {
    fn status(&self, grant: Grant) -> GrantState;          // granted | denied | not-determined | not-applicable | unknown
    fn request(&self, grant: Grant) -> RequestOutcome;     // prompt-raised | already-granted | os-suppressed | not-applicable | failed(detail)
    fn open_settings(&self, grant: Grant) -> Result<(), String>;
    fn holder(&self) -> Option<String>;
}
enum Grant { Accessibility, ScreenRecording }
```

Implementations: `DaemonGrants` (the CLI side: sends `DesktopGrants` and
`RequestGrant` to the daemon over the control socket and maps the reply), which
is the only one `ah health` and the fix actions use on macOS; inside the daemon,
the `DesktopBackend` of DMI-REQ1 implements the same operations with
`NativeMacBackend` (Accessibility through `AXIsProcessTrustedWithOptions`, already
`is_trusted(prompt)` at `macos_substrate.rs:178`; Screen Recording through
`CGPreflightScreenCaptureAccess` and `CGRequestScreenCaptureAccess`, new; the
Settings panes opened with the documented
`x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility`
and `...?Privacy_ScreenCapture` URLs), `GuiAssertBackend` (the `permissions`
verb of H7), and a fake. `NotApplicableGrants` serves Linux and Windows.
`ScriptedGrants`, debug builds only, is a fake daemon-side backend read from a
JSON script named by `AH_TEST_HEALTH_FAKE_GRANTS` in the manner of H4 (a release
build cannot be pointed at it). The check and the fix actions depend only on the
trait, and the OS call is made by the daemon, which is what makes the OS
attribute the grant to Agent Harbor.

### One grant target: Agent Harbor (daemon-mediated) `(proposed)`

Serves: HLTH-REQ1, HLTH-REQ2. Supersedes the earlier per-terminal and
tmux-specific remedies. The operator's finding of 2026-11-02 (🚧 unverified, no
Apple source found; the responsible-process model is relied on in
`macos_isolated.rs:95-105`): an `ah` run inside tmux is attributed by TCC to the
tmux server, so a grant to iTerm or to tmux does not reach it. The requirement
that resolves it is
[DMI-REQ1](../Computer-Use/Computer-Use.md#dmi-req1-one-grant-to-agent-harbor-makes-ah-desktop-work-from-anywhere):
the daemon, not the CLI, performs desktop input and capture, and the user grants
**Agent Harbor** once. For `ah health` this means:

- **The grant state is the daemon's.** The `desktop` check sends
  `DesktopGrants` to the daemon and reports the daemon's snapshot
  (`accessibility`, `screen-recording`, `holder`). The CLI process
  never calls `AXIsProcessTrustedWithOptions` or `CGPreflightScreenCaptureAccess`
  for this purpose, so the answer is the same from any terminal, from tmux and
  from a script.
- **No daemon, no answer.** The check is read-only (a registry check never has a
  side effect), so it does not start a stopped daemon: it reports
  `daemon.not-running` or `daemon.unreachable` and the grant issues as
  `unknown`, never as `denied`. The fix actions start the daemon (the usual
  auto-start; on macOS through launchd) before they raise a request.
- **Issue text names Agent Harbor, never the terminal or tmux**:
  `desktop.accessibility-grant-missing`: "Agent Harbor does not have the
  Accessibility permission, so desktop automation cannot read or control
  applications. Run `ah health fix-accessibility`, then switch on Agent Harbor
  in System Settings → Privacy & Security → Accessibility."
  `desktop.screen-recording-grant-missing` is the same for Screen Recording.
  `desktop.identity-unstable`: "This build of Agent Harbor is not the signed
  app, so permissions you grant it are lost when it is rebuilt or updated."
- **There are no per-terminal remedies to offer.** Granting a terminal, tmux or
  the `ah` binary, and launching outside tmux, are not recommended and `ah
health` does not suggest them; a Linux or Windows host has no such grant.

### Test strategy for `ah health` `(proposed)`

Hermetic; nothing here needs a Mac, a prompt or a network.

- **Grant service fake, justified.** A real grant prompt cannot be raised or
  answered in CI, and the OS cannot be made to hold or lose a grant on demand.
  The fake (`ScriptedGrants`, debug builds only) replaces only the OS call; the
  command, its arguments, the check, the repair logic, the JSON and the exit
  statuses are the real ones, run through the real binary. Its header comment
  states this, as `test_seam.rs` does for the trust tool.
- **CLI tests** (`crates/ah-cli/tests/health_desktop_grants.rs`): for each of
  the two grants, with the script `denied`, `granted`, `not-determined`,
  `os-suppressed` and a request that fails: the outcome, `changes`, exit
  status and `next_steps`; `--dry-run` and no-terminal runs request nothing
  (the script records every call and the test asserts none); a second run on
  `granted` makes no call (idempotence); `not-applicable` exits `0` with the
  message; `--yes` conflicts with `--dry-run`; a run under a fake root user is
  refused; no `sudo`, `osascript` or `tccutil` is ever spawned (a spy on the
  command runner records every spawn).
- **Registry and JSON**: the `desktop` check on the Linux capability fixtures
  already used by `doctor.rs` tests produces the same `CapabilityReport` as
  `ah desktop doctor --json` (golden comparison); issue ids and `fix`
  references per fixture; `--checks` prints no credential, agent or file-system
  key (asserted by key set); `--skip-desktop`; the daemon check against PID-file
  fixtures (same build, other channel, other checkout, no identity, dead pid)
  connects to nothing (a closed loopback port is never dialled).
- **Daemon-held grants** (`crates/ah-cli/tests/health_daemon_grants.rs`): the
  `desktop` check and both fix actions run against a real daemon started in a
  temp state directory with the `FakeBackend` (DMI-REQ1 test strategy; the fake
  replaces only the OS calls, justified there). Cases: each grant `granted`,
  `denied`, `not-determined`; `identity-unstable`; an
  unreachable daemon (grants `unknown`, never `denied`); a wrong-build daemon; a
  daemon that dies between check and fix. Issue text is asserted to name "Agent
  Harbor" and to contain none of `tmux`, `iTerm`, `Terminal` or a terminal-app
  name. The fix actions' OS request is asserted to be recorded by the daemon's
  fake (its pid), and the CLI process makes none (process-boundary test of
  DMI-REQ1).
- **Alias regression** (`crates/ah-cli/tests/desktop_doctor_alias.rs`): until
  the removal milestone, `ah desktop doctor` and `ah desktop doctor --json`
  print the same stdout as before the change (the existing assertions of
  `desktop_substrate_selection.rs:234-282` stay and must pass unchanged), exit
  `0`, write the deprecation notice only to stderr, and
  `--request-permissions` reaches the same grant service as `fix-accessibility`.
  The in-repo callers (`tests/computer-use/*`) are migrated to
  `ah health --checks desktop --json` in the same milestone, with the alias test
  kept as the only remaining `doctor` caller.
- **NEEDS-LIVE** (operator, on a real Mac): the real Accessibility dialog from a
  terminal and from the Electron app (which process the dialog names); the
  Screen Recording request, its one-time behavior and the restart requirement;
  the Settings panes open on the right entry; `holder` matches what the OS lists
  ("Agent Harbor"); the same fix run from a tmux-hosted terminal lists the same
  entry (the operator's finding and DMI-REQ1's question M7).

### Open design choices for `ah health` `(proposed)`

Each has a recommended default, pending the operator. If no answer comes,
implement the default and record it.

| #   | Choice                                               | Recommended default                                                                                                                                                                                                                                                                                                                                                            |
| --- | ---------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| D1  | Two commands or one                                  | Two (`fix-accessibility`, `fix-screen-recording`), as asked; both are thin wrappers over one `PermissionFix` parameterised by `Grant`.                                                                                                                                                                                                                                         |
| D2  | `ah desktop doctor` after the change                 | Kept as a deprecated alias: it runs the same desktop check and prints the same report, with the same exit codes, and writes one notice to stderr (below). Removed with GA6 or two releases after the one that adds `desktop_automation`, whichever is later, and only when no in-repo caller remains. `--request-permissions` becomes an alias of running `fix-accessibility`. |
| D3  | Default for the desktop check                        | On by default (`--skip-desktop` opts out).                                                                                                                                                                                                                                                                                                                                     |
| D4  | A fix for `daemon.build-mismatch`                    | `ah health fix-daemon` in the same campaign, built on the existing hand-over (`Daemon-Hot-Upgrades.md`) and, on macOS, the launchd start of DMI-REQ1 D6; it restarts the daemon from the signed bundle through launchd.                                                                                                                                                        |
| D5  | Does the fix command open System Settings            | Yes, once per run, only when the OS will not show the prompt (a denied Screen Recording request is not shown again) or after the prompt for a grant that is applied only on restart; `--no-open-settings` suppresses it.                                                                                                                                                       |
| D6  | Which process holds the macOS grant                  | The daemon, started by launchd from the signed bundle (DMI-REQ1 D6); no per-terminal, tmux or `ah`-binary grant is offered.                                                                                                                                                                                                                                                    |
| D7  | `ah desktop` when the daemon is unreachable on macOS | Fail with a clear message; never perform input in the CLI process (DMI-REQ1 "Failure modes").                                                                                                                                                                                                                                                                                  |

#### `ah desktop doctor`: the deprecated alias `(proposed)`

For the period named in D2: the same output on stdout in both formats (so
`jq`-based callers keep working), the same exit statuses (`0` after printing; a
usage error `2`), and a single line on stderr, never on stdout and not under
`--json` when stderr is not a terminal: `ah desktop doctor is deprecated and
will be removed in <release>; use ah health (desktop automation section).` A
regression test (HLTH tests, below) keeps this true until the removal
milestone deletes the test with the alias.

### ah health fix-proxy-trust

> 🚧 Implemented ([RLP-REQ4](../Remote-LLM-Proxy.md#rlp-req4-a-privileged-repair-command-named-by-ah-health)); the privileged macOS steps await their verification on a Mac.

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

### ah health fix-accessibility

> ☐ Proposed ([HLTH-REQ2](#hlth-req2-the-macos-grants-can-be-requested-from-ah-health)); not implemented.

```text
ah health fix-accessibility [OPTIONS]

DESCRIPTION
  macOS: ask the OS to prompt for the Accessibility grant that desktop automation
  needs, and say what remains to be done in System Settings.

OPTIONS
  --dry-run                    Explain what would be requested and request nothing
  --json                       Emit the result as JSON
  --yes                        Raise the request without asking and without a terminal
                               (the Electron Health page's button is the confirmation)
  --no-open-settings           Never open the System Settings pane
```

`ah health fix-screen-recording` takes the same options and behaves the same for
the Screen Recording grant. Both are one implementation over the grant service
([Check registry and issues](#check-registry-and-issues-proposed)).

Behavior:

- **What it raises.** One OS request per run for its grant: the Accessibility
  dialog, or the Screen Recording request. The request is made **by the
  daemon** (`RequestGrant`), so the OS attributes the grant to Agent Harbor
  whatever terminal, tmux or script ran the command, and the dialog and System
  Settings list "Agent Harbor". The command explains first and asks `[y/N]` on a
  terminal, unless `--yes`. If the daemon is not running it starts it through
  launchd, and a daemon running outside launchd is handed over to a
  launchd-started one first (DMI-REQ1 decision D6), so the request never
  attaches to the wrong process.
- **What the user must still do.** The OS grants nothing on its own: the user
  presses the dialog's button or switches the entry on in System Settings →
  Privacy & Security. The command cannot do that for the user, and never tries
  (no scripted clicks, no editing of the TCC database, no `tccutil`). Where the
  grant takes effect only after the application restarts (Screen Recording), the
  result says `restart_required` and the text names the application to restart.
  A grant the user previously denied is not asked again by the OS; the command
  then opens the matching Settings pane (unless `--no-open-settings`) and says
  which entry to switch on. 🚧 These macOS behaviors are the documented ones and
  are unverified on a Mac (NEEDS-LIVE).
- **Idempotent.** When the grant is present it makes no request and no change,
  prints `already granted`, and exits `0`. A second run while the grant is
  missing raises at most one request again; it never accumulates dialogs.
- **Daemon-side.** The check reads the grant from the daemon and the request is
  made by it (above); `ah health` and the fix actions work the same from tmux,
  `screen`, `ssh` or a script.
- **Not applicable.** On Linux and Windows the grant does not exist: it prints
  `Accessibility needs no grant on this platform; nothing to do.` and exits `0`
  (a failure there would make a cross-platform script fail for no reason).
- **Without a terminal** (stdin or stdout not a TTY) and without `--yes` it
  makes no request, prints what it would do, and exits `1` while the grant is
  missing, as `--dry-run` does: a background agent run must not block on a modal.
- **No escalation.** The action needs no administrator and never runs `sudo`,
  `osascript` or any other privileged helper; it refuses to run under `sudo`
  (the grant would attach to root). An agent session must not answer the dialog;
  the managed-image model pre-grants instead
  ([Computer-Use.md § Signed Bundle Identity](../Computer-Use/Computer-Use.md#signed-bundle-identity)).

Output and exit codes:

- `0`: the grant is present after the run (already present, or granted while the
  command waited: it re-reads the state once, after 2 s, and does not poll), or
  the grant does not exist on this platform.
- `1`: the grant is still missing: the request was raised and awaits the user, the
  request was refused or failed, or nothing was requested (`--dry-run`, no terminal).
- `2`: invalid arguments.
- With `--json`: `{ "grant", "applicable", "before", "after", "outcome", "holder", "restart_required", "changes": [ { "action", "outcome", "detail"?, "reason"? } ], "next_steps": [ "..." ] }`.
  `grant` is `accessibility` or `screen-recording`; `before` and `after` are the
  grant states of the grant service; `outcome` is `granted`, `already-granted`,
  `needs-user-action`, `failed` or `not-applicable`; a change's `action` is
  `raise-accessibility-prompt`, `raise-screen-recording-prompt` or
  `open-settings-pane` and its `outcome` is `done`, `declined`, `failed` or
  `skipped` (the vocabulary of `fix-proxy-trust`). With `--json` the question
  and explanations go to stderr. `outcome: needs-user-action` is what the
  Electron Health page shows as "waiting for you".

### ah health fix-screen-recording

> ☐ Proposed ([HLTH-REQ2](#hlth-req2-the-macos-grants-can-be-requested-from-ah-health)); not implemented.

```text
ah health fix-screen-recording [OPTIONS]
```

The options, behavior, exit codes and JSON are those of
[`ah health fix-accessibility`](#ah-health-fix-accessibility), for the Screen
Recording grant (`grant: screen-recording`). The check behind it fills the gap
H6 records: the native macOS report today does not probe this grant.

### ah health fix-daemon

> ☐ Proposed (decision D4); not implemented.

```text
ah health fix-daemon [--dry-run] [--json] [--yes]
```

Replaces a daemon of another build, or (on macOS) one started outside launchd,
with one started from this
installation's signed bundle (on macOS through launchd, so the OS treats it as
its own responsible process), using the hot-upgrade hand-over where the daemon
supports it ([Daemon-Hot-Upgrades.md](../Daemon-Hot-Upgrades.md)) and a drain of
desktop requests first. Exit codes and JSON follow
[`fix-accessibility`](#ah-health-fix-accessibility) (`changes[].action` is
`restart-daemon`). It never kills a daemon that is running a task without the
hand-over or `--yes`.

---

[← Back to CLI Overview](README.md)
