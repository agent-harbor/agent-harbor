# DevContainer Environment Setup

## Optional Credential Forwarding

The Agent Harbor project devcontainer does not forward common host token
variables automatically. If a container session needs provider credentials,
copy only the intended credentials into the `AH_DEVCONTAINER_*` variables before
starting the devcontainer. The container exposes them under the conventional
tool names at runtime.

### OpenAI Integration

```bash
export AH_DEVCONTAINER_OPENAI_API_KEY="your-openai-api-key"
export AH_DEVCONTAINER_OPENAI_ORG_ID="your-org-id"  # Optional
```

### Git Hosting Integration

Set tokens for any providers you intend to push to from inside the container.
The setup script can create a `~/.netrc` file from the in-container values.

```bash
export AH_DEVCONTAINER_GITHUB_TOKEN="your-github-token"  # Optional
export AH_DEVCONTAINER_GITLAB_TOKEN="your-gitlab-token"  # Optional
export AH_DEVCONTAINER_BITBUCKET_TOKEN="your-bitbucket-token"  # Optional
```

## Setting Environment Variables

### Linux/macOS

Add to your `~/.bashrc`, `~/.zshrc`, or equivalent:

```bash
export AH_DEVCONTAINER_OPENAI_API_KEY="sk-..."
export AH_DEVCONTAINER_GITHUB_TOKEN="ghp_..."
export AH_DEVCONTAINER_GITLAB_TOKEN="glpat-..."
export AH_DEVCONTAINER_BITBUCKET_TOKEN="bbt_..."
```

### Windows

Using PowerShell:

```powershell
$env:AH_DEVCONTAINER_OPENAI_API_KEY = "sk-..."
$env:AH_DEVCONTAINER_GITHUB_TOKEN = "ghp_..."
$env:AH_DEVCONTAINER_GITLAB_TOKEN = "glpat-..."
$env:AH_DEVCONTAINER_BITBUCKET_TOKEN = "bbt_..."
```

Or set permanently via System Properties > Environment Variables.

## Persistent Cache Benefits

The devcontainer uses Docker volumes for caching:

- **Nix Store**: Packages persist between container rebuilds
- **Cargo Cache**: Rust dependencies cached across sessions
- **First run**: May take longer to populate caches
- **Subsequent runs**: Significantly faster due to cached packages

## Security Notes

- API keys are never stored in the container image
- Environment variables are only available during runtime
- Normal host variables such as `OPENAI_API_KEY` and `GITHUB_TOKEN` are not
  forwarded unless copied into the matching `AH_DEVCONTAINER_*` opt-in variable
- Restart the container if you update environment variables

## Health Check Entrypoint (Contract)

- Purpose: Provide a standard, scriptable way for `ah repo check` (host side) to verify that a project's devcontainer is healthy and ready.

- Entrypoint location: `.devcontainer/ah-healthcheck`. `ah repo check` looks for no other name.

- Invocation (host side):
  - If Dev Containers CLI is available, run inside the container workspace:
    - `devcontainer exec --workspace-folder <repo-root> -- .devcontainer/ah-healthcheck --json`
  - Without `--host`, `ah repo check` runs none of the project's code on the host. If the Dev Containers CLI or the script is missing, it runs nothing and exits with an error that names what is missing and `--host`.
  - With `--host`, it runs the script directly on the host. When the script is absent, it tries the project's `just health` or `make health` there instead.
  - _Approved 2026-12-26 by the principles council (q-20261225T105443-37c81e)._ This covers the entrypoint location above, and when `ah repo check` runs code on the host.

- Invocation (inside container):
  - Executable must accept `--json` and default to human‑readable output when omitted.

- Exit codes:
  - 0: All checks passed
  - 1: One or more checks failed (still print per‑check details)
  - 2: Misconfiguration or prerequisite missing (e.g., devshell/toolchain not found)

- JSON output (when `--json`):

```json
{
  "passed": true,
  "checks": [
    { "name": "nix", "ok": true, "details": "nix 2.18.1" },
    { "name": "devshell", "ok": true, "details": "default shell available" },
    { "name": "task-runner", "ok": true, "details": "just 1.26.0" },
    { "name": "git", "ok": true, "details": "git 2.45.1" }
  ]
}
```

- Recommended checks (project may add more):
  - nix: `nix --version` and flakes enabled
  - devshell: evaluate/select default shell (e.g., `nix develop -c true`)
  - task‑runner: `just --version` or `make --version` depending on project config
  - git: `git --version`
  - disk: ensure workspace free space above a threshold (project‑configurable)
  - network (optional): probe known internal mirrors or document offline mode

- Notes:
  - The script must produce stable, parseable JSON when `--json` is passed and no other output on stdout. Human‑readable output should go to stdout when `--json` is not used; diagnostics may go to stderr in both modes.
