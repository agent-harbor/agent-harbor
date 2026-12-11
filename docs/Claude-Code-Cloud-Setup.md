# Claude Code Cloud Setup

How to run Agent Harbor tasks in Claude Code cloud sessions (claude.ai/code,
the Claude apps, `claude --cloud`, cloud scheduled tasks). This is the
Claude Code counterpart of the `codex-setup` / `jules-setup` /
`copilot-setup` helpers described in
[Cloud-Setup-Mixins.md](../specs/Cloud-Setup-Mixins.md).

## Quick start

1. Open the cloud environment's settings (environment menu in a session's
   title bar → **Edit**) and paste this into **Setup script**:

   ```bash
   #!/bin/bash
   git clone --depth 1 https://github.com/agent-harbor/agent-harbor /opt/agent-harbor
   /opt/agent-harbor/claude-code-setup
   ```

   To pre-install extras, set them inline, because the environment's
   variables are not visible to setup scripts:

   ```bash
   EXTRAS="nix,direnv" /opt/agent-harbor/claude-code-setup
   ```

2. Push an Agent Harbor task branch (`agent-task <branch>` / `ah task`), then
   start a cloud session on that branch with the prompt `go`:

   ```bash
   claude --cloud "go"
   ```

   Any other prompt is recorded on the branch first with `start-work`, as
   on the other providers.

3. Optional: put `GITLAB_TOKEN`, `BITBUCKET_TOKEN`, `EXTRAS` or
   `AH_EXTRAS_BUNDLE_BASE64` in the environment's **Environment variables**.
   The SessionStart hook picks them up. Don't add `GITHUB_TOKEN`: the
   session's GitHub proxy already authenticates github.com.

## How it maps to the legacy flow

Claude Code cloud environments split startup into two phases
([docs](https://code.claude.com/docs/en/cloud-environments#setup-scripts)):

| Phase                                           | Runs                                                | Sees environment variables | Cached                                                  |
| ----------------------------------------------- | --------------------------------------------------- | -------------------------- | ------------------------------------------------------- |
| Setup script (`claude-code-setup`)              | As root, before Claude Code starts                  | No                         | Yes. The filesystem snapshot is reused for about 2 days |
| SessionStart hook (`claude-code-session-start`) | After Claude Code starts, on every start and resume | Yes                        | No                                                      |

Because the snapshot is shared by every later session, the setup script must
not depend on the task. Each legacy step therefore moved to one of the two
phases:

| Legacy step (`codex-setup` + `common-*`)                            | Claude Code                                                                                                                                                   |
| ------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `AGENTS.md` with the "go" / `start-work` protocol                   | `~/.claude/CLAUDE.md` in a marked block; any other content in the file is kept (setup)                                                                        |
| `~/.netrc` from `GITHUB_TOKEN` / `GITLAB_TOKEN` / `BITBUCKET_TOKEN` | GitHub: the proxy handles it. GitLab/Bitbucket: hook, once per VM                                                                                             |
| `get-task --autopush` only when tokens exist                        | Always `--autopush` (the proxy authenticates pushes). `AH_AUTOPUSH=0` opts out (setup)                                                                        |
| `install-extras` (`EXTRAS`, `NIX=1`)                                | Setup when set inline; otherwise the hook, once per VM. Its post-install environment is re-sourced in every session through `$CLAUDE_ENV_FILE`                |
| `get-task --get-setup-env` → `ah_export_setup_env`                  | Hook, every start. Accepted variables are written to `$CLAUDE_ENV_FILE` so Claude's Bash commands see them. The blocklist in `common-setup-env` still applies |
| `download-internet-resources`                                       | Hook, once per VM                                                                                                                                             |
| `.agents/<provider>-setup`, `.agents/common-post-setup`             | `.agents/claude-code-setup`, `.agents/common-post-setup`: hook, once per VM                                                                                   |
| `common-materialize-extensions`                                     | Hook, once per VM. Unpacks into `$HOME`, so bundled `.claude/` content lands in `~/.claude`                                                                   |
| `get-task` / `start-work` symlinks                                  | Setup links them into `/usr/local/bin`                                                                                                                        |
| Move the checkout to `$TMPDIR`                                      | Not needed. `/opt/agent-harbor` is outside the workspace, and the hook needs the files in later sessions                                                      |

"Once per VM" is tracked by a marker under `/var/lib/agent-harbor/session-setup/`.
A VM restored after idling keeps its files, so resumed sessions skip those
steps. The marker is written only after a clean run, so failed steps are
retried on the next start. The hook writes its full output to
`/var/lib/agent-harbor/session-start.log` and prints only one status line,
because SessionStart stdout is added to Claude's context.

## Private artifacts

A setup script has no secret mechanism of its own: it runs before the environment's variables are
set, and Anthropic's agent proxy attaches network secrets only to requests made after Claude Code
starts, and never to GitHub. So:

- A read-only credential may be embedded in the setup script itself (operator decisions of
  2026-12-11). Everyone who uses the environment can read it in the environment's settings, so give
  each environment its own: a private key of the artifact-reader GitHub App, from which the script
  mints a one-hour token for the artifact repository alone. It needs no rotation, and revoking it
  affects only that environment.
- The key lives only in the environment's **Setup script** field, put there by hand or by Agent
  Harbor's provisioning: never in a committed file, a repository, a log or a chat.
- Never print the key or a token, or write either to a file: switch tracing off (`set +x`) around
  every line that sets or uses them, because setup output is logged and the setup snapshot keeps
  whatever the script wrote.
- The `GITLAB_TOKEN` and `BITBUCKET_TOKEN` of step 3 are readable the same way, in the
  environment's variables, so scope them to the repositories sessions need.
- Attach the artifact repository to the environment as well; the session's GitHub proxy serves the
  GitHub API only for attached repositories.
- How the artifacts are created, where they are uploaded and how setup scripts reach them on every
  cloud service is in [Cloud-Private-Artifact-Fetch.md](../specs/Cloud-Private-Artifact-Fetch.md).

## Fallback: registering the hook in the repository

`claude-code-setup` registers the hook in `~/.claude/settings.json`. If your
sessions don't pick up user-level hooks, commit this to the target
repository's `.claude/settings.json` instead. It's safe for local users:
where `/opt/agent-harbor` is absent the command succeeds without running
anything, and the hook itself exits immediately unless
`CLAUDE_CODE_REMOTE=true`. A hook that runs and fails keeps its non-zero
status, so its failure line reaches the user as it does from the user-level
hook:

```json
{
  "hooks": {
    "SessionStart": [
      {
        "matcher": "startup|resume|clear|compact",
        "hooks": [
          {
            "type": "command",
            "command": "[ ! -x /opt/agent-harbor/claude-code-session-start ] || /opt/agent-harbor/claude-code-session-start",
            "timeout": 600
          }
        ]
      }
    ]
  }
}
```

Repository hooks don't run in sessions with several repositories or in project
threads. In those, the setup-script half still installs `get-task`,
`start-work` and the CLAUDE.md protocol, but `@agents-setup` variables and the
once-per-VM steps don't run.

## Testing

```bash
just legacy-test-claude-code-setup
```

The test runs both scripts unprivileged, with a throwaway `HOME`, bin
directory and state directory, against a temporary task-branch repository.
