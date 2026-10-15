<!-- cspell:ignore claudeai gpgsign signingkey -->

# Credentials Management

## Summary

The Credentials Management system enables users to maintain multiple accounts for AI agents (Codex, Claude, Cursor, etc.) and seamlessly select appropriate credentials when launching agent sessions. Credentials are securely stored in Agent Harbor's data directory with user-defined labels for easy identification and management.

The system provides:

- **Multi-account support** for each agent type
- **Secure credential storage** with encryption at rest
- **Account selection** during task creation
- **Health monitoring** across all accounts
- **Interactive credential acquisition** via specialized CLI commands

### Related specifications

This spec owns the local credential **registry, storage, multi-account selection, and managed-home
projection**. The credential _lifecycle-automation_ initiative builds on it:

- [Credential-Automation.md](Credential-Automation.md) — automated refresh, expiry/health, unattended
  2FA, the WebUI/TUI Credentials page; with its discovery findings in
  [Credential-Automation-Discovery.md](Credential-Automation-Discovery.md) and the
  subscription-token landscape in [Agent-Subscription-Auth.md](Agent-Subscription-Auth.md).
- [Browser-Session-Migration.md](Browser-Session-Migration.md) and
  [Email-Login-Link-Forwarding.md](Email-Login-Link-Forwarding.md) — supporting mechanisms.
- [Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md) — the vault (storage
  - cross-executor sync).
- **Canonical per-agent detail** (each agent's native credential files, auth modes, headless token)
  lives in `specs/3rd-Party-Agents/<Agent>.md` §Credentials; the docs above are
  cross-cutting _views_ over those per-agent homes.

## Architecture

### Storage Structure

Credentials are stored in Agent Harbor's standard configuration directory under a dedicated `credentials/` subdirectory (see [Configuration.md](Configuration.md) for exact paths):

```
{config-dir}/credentials/
├── accounts.toml          # Account metadata and registry
├── keys/                  # Credential storage (hierarchical by account)
│   ├── work/              # Account folder (can contain multiple agents)
│   │   ├── codex.json     # Codex credentials for "work" account
│   │   └── claude.json    # Claude credentials for "work" account
│   ├── personal/
│   │   └── cursor.json    # Cursor credentials for "personal" account
│   └── blocksense/
│       ├── codex.json
│       ├── claude.json
│       └── cursor.json    # All three agents under same account name
└── temp/                  # Temporary directories for credential acquisition
```

**Note**: The hierarchical `keys/{account}/{agent}.json` layout allows the same account name to be used across different agents. This is useful for organizing credentials by organization or purpose (e.g., "work", "personal", "blocksense") rather than by agent type. Encrypted credentials use the `.enc` extension instead of `.json`.

Where `{config-dir}` follows Agent Harbor's user configuration directory in the[configuration hierarchy](Configuration.md) (typically `~/.config/agent-harbor/` on Linux, `$HOME/Library/Application Support/agent-harbor/` on macOS, or `%APPDATA%/agent-harbor/` on Windows).

### Account Metadata

The `accounts.toml` file maintains account registry with user-friendly names, automatically derived aliases, and per-account encryption settings. Account uniqueness is determined by the (name, agent) pair, allowing the same name to be reused across different agents:

```toml
[[accounts]]
name = "work"
agent = "codex"
aliases = ["john.doe@company.com"]
encrypted = false  # Default: false, can be set to true for sensitive accounts
created = "2025-01-15T10:30:00Z"
last_used = "2025-01-20T14:22:00Z"
status = "active"

[[accounts]]
name = "work"
agent = "claude"
aliases = ["john.doe@company.com"]
encrypted = false
created = "2025-01-10T09:15:00Z"
last_used = "2025-01-19T16:45:00Z"
status = "active"

[[accounts]]
name = "blocksense"
agent = "codex"
aliases = ["dev@blocksense.io"]
encrypted = false
created = "2025-01-12T11:20:00Z"
last_used = "2025-01-18T13:10:00Z"
status = "active"

[[accounts]]
name = "blocksense"
agent = "claude"
aliases = []
encrypted = true   # This account requires passphrase for access
created = "2025-01-12T11:20:00Z"
last_used = "2025-01-18T13:10:00Z"
status = "active"
```

**Note**: Aliases must be globally unique across all accounts (unlike names which can be shared across agents). This prevents ambiguity when looking up accounts by alias.

### Credential Encryption (Optional)

Credentials can be optionally encrypted at rest using AES-256-GCM:

- **Default behavior**: Credentials stored in plaintext for immediate access
- **Optional encryption**: Users can enable encryption with a passphrase
- **Master key derivation**: Argon2id from user-provided passphrase when encryption enabled (defaults ≥ 64 MiB memory, ≥ 3 iterations, parallelism 1, tuned to ≈ 1 s; parameters stored with the encrypted blob so costs can be raised over time). See `Platform-Login-and-Credential-Sync.md` §"Two-Secret Key Derivation".
- **Interactive unlock**: Encrypted credentials require passphrase entry on first use per session
- **File format**: Plain JSON by default, encrypted JSON with authentication tags when enabled
- **Key rotation**: Support for credential re-encryption with new keys
- **Backup compatibility**: Encrypted files can be safely backed up and restored

## CLI Commands

### `ah credentials add <agent> [name]`

Interactively acquires and stores credentials for a specific agent:

```bash
# Add a new Codex account named "work"
ah credentials add codex work

# Add Claude account with same "work" name (stored separately)
ah credentials add claude work

# Add Codex account with auto-generated name
ah credentials add codex

# Add Grok from a deterministic xAI API key fixture
XAI_API_KEY=xai-... ah credentials add grok metered-xai
```

**Process Flow:**

1. **Validation**: Check if agent type is supported and credentials can be acquired
2. **Temporary Environment**: Create isolated `$HOME` directory for credential acquisition
3. **Agent Launch**: Run agent software in interactive mode, expecting user to log in during execution
4. **User Login**: User completes authentication flow within the running agent software
5. **Agent Exit**: Agent software exits after successful login and credential storage
6. **Credential Extraction**: Extract authentication tokens from the temporary environment
7. **Storage**: Store credentials with user-provided name and auto-generated aliases
8. **Verification**: Test credentials by checking account status/limits

**Supported Agents:**

- **Codex**: Launch Codex CLI, user logs in interactively, extract access tokens from `~/.codex/auth.json` after exit
- **Claude**: Launch Claude CLI, user logs in interactively, extract API keys and session tokens after exit
- **Cursor**: Launch Cursor IDE, user logs in interactively, extract session tokens from SQLite database after exit
- **Grok**: Launch `grok login` in an isolated HOME and extract `$GROK_HOME/auth.json`; when
  `XAI_API_KEY` or `GROK_CODE_XAI_API_KEY` is present and no browser wrapper is requested, AH seeds
  deterministic `api_key` credentials without opening an interactive browser. Upstream Grok exposes
  `grok login --device-auth`, but AH's current `credentials add` command surface has no Grok-specific
  device-auth method flag; CI should use the API-key path or run native Grok login separately and
  then import the resulting `auth.json`.

### `ah credentials list`

Display all stored accounts with current status:

```bash
ah credentials list

Agent Harbor Credentials
═════════════════════════

Codex Accounts:
├── work (john.doe@company.com) - Active
├── blocksense (dev@blocksense.io) - Active
└── personal (john.doe@gmail.com) - Active

Claude Accounts:
├── work (john.doe@company.com) - Active
├── blocksense - Active
└── personal (john.doe@gmail.com) - Active

Cursor Accounts:
├── work (john.doe@company.com) - Expired
└── personal (john.doe@gmail.com) - Active

Total: 8 accounts
```

Note: Account names like "work" and "blocksense" can appear under multiple agent types since uniqueness is determined by (name, agent) pairs.

**Display Features:**

- **Color coding**: Green for active, yellow for expired, red for invalid
- **Grouping**: Accounts grouped by agent type
- **Status indicators**: Last used timestamp and current validity
- **Compact view**: `--compact` flag for dense output

### `ah credentials remove <agent> <account-name>`

Remove stored credentials for a specific agent/account pair:

```bash
ah credentials remove codex work
Removed credentials for account: work (codex)

# Can also use fully qualified format
ah credentials remove claude blocksense
Removed credentials for account: blocksense (claude)
```

**Safety Features:**

- **Confirmation prompt**: Require explicit confirmation for removal
- **Active session check**: Warn if account is currently in use
- **Backup suggestion**: Recommend backing up before removal

### `ah credentials verify <account-name>`

Test credential validity and fetch current limits:

```bash
ah credentials verify codex-work

Verifying credentials for: codex-work (Codex)
✓ Authentication successful
✓ Rate limits retrieved

Plan: team
Primary: 0% used (resets in 2h 15m)
Secondary: 100% used (resets in 16h 30m)
Credits: 500.00 remaining
```

`ah credentials verify --json` includes the latest browser-backed usage observation when one has
been recorded in account telemetry. The nullable `usage` object includes message/request counts,
the explicit window length, reset time, observation time, and usage percentage.

### `ah credentials refresh-usage [account-name]`

Refresh browser-backed Claude and Gemini usage telemetry into `accounts.toml`:

```bash
# Run one pass for every supported active account
ah credentials refresh-usage --once

# Run one pass for a single account and emit the refresh report as JSON
ah credentials refresh-usage claude-work --once --json
```

Unattended refresh is opt-in through `credentials.usage-refresh.enabled`, with a default interval
of 30 minutes. Production refresh uses the account's persisted `browser_profile` binding when one
exists, falling back to the account name only for legacy accounts whose browser profile intentionally
shares the account name. Web re-authentication records this binding when run with
`--method web --browser-profile <profile>`.

Grok accounts can be verified as stored JSON, but AH does not refresh Grok/xAI usage telemetry until
xAI exposes account-limit metadata through a stable browser or API surface.

<a id="ah-credentials-reauth"></a>

### `ah credentials reauth <account-name>`

Re-acquire credentials for an existing account:

```bash
ah credentials reauth cursor-work

# Route browser-based subscription login through an AH browser profile
ah credentials reauth codex-work --method web --browser-profile work-chatgpt
```

`--method native` runs the agent's normal terminal login flow in an isolated acquisition HOME.
`--method web` still runs the native agent login command, but sets `BROWSER` to an Agent
Harbor-owned wrapper that opens the provider OAuth or subscription login in a selected Agent
Browser Profile. Use `--timeout-seconds <N>` to control the maximum acquisition duration; the web
method defaults to 30 minutes so a user can complete 2FA, CAPTCHA, SSO, or account-selection
screens.

The web method is for subscription-provider credentials, not metered API-key setup. It is currently
supported for Codex, Claude Code, Cursor Agent, Gemini CLI, and Grok Build:

- Codex uses the ChatGPT/OpenAI login flow documented for Codex ChatGPT plan authentication
  (<https://developers.openai.com/codex/auth>).
- Claude Code uses Claude.ai subscription OAuth. AH writes a temporary
  `forceLoginMethod = "claudeai"` configuration so the login flow does not fall back to Anthropic
  Console API-key auth.
  Claude's documented precedence still applies after acquisition: API-key environment variables can
  override subscription credentials if the runtime environment sets them
  (<https://code.claude.com/docs/en/iam>).
- Cursor Agent uses `cursor-agent login`, which Cursor documents as a browser-based login flow
  separate from API keys (<https://docs.cursor.com/en/cli/reference/authentication>).
- Gemini CLI preselects `security.auth.selectedType = "oauth-personal"` and opens the Google login
  path. Google documents this as the recommended path for Google AI Pro and Ultra subscribers
  (<https://google-gemini.github.io/gemini-cli/docs/get-started/authentication.html>).
- Grok Build uses `grok login` with AH's browser wrapper pointed at `grok.com`. AH treats
  `grok.com`, `auth.x.ai`, and `x.ai` as the expected xAI/Grok login origins for the selected
  Agent Browser Profile.

After the provider login completes, AH extracts the native credential files written in the
temporary acquisition HOME and stores the result in the credential registry. The provider browser
profile remains AH-owned persistent state so future re-auth attempts can reuse cookies and only
surface interactive login when the provider actually requires it.

### `ah credentials import <agent> [name]`

Import credentials from the user's system (home directory, keychain, environment variables) without re-authenticating:

```bash
# Import Codex credentials from ~/.codex/auth.json
ah credentials import codex blocksense

# Import Codex from custom location via CODEX_HOME
CODEX_HOME=~/.codex/work ah credentials import codex work

# Import Claude credentials from system keychain (macOS) or config files (Linux)
ah credentials import claude personal

# Import Grok credentials from $GROK_HOME/auth.json or ~/.grok/auth.json
ah credentials import grok work

# Import with encryption
ah credentials import --encrypted codex sensitive
```

**Import Sources:**

- **Codex**: Reads from `$CODEX_HOME/auth.json` if set, otherwise `~/.codex/auth.json`
- **Claude**: Reads from macOS Keychain (`claude.ai` entries) or `~/.config/claude/` on Linux
- **Cursor**: Reads from Cursor's SQLite database in the application data directory
- **Grok**: Reads from `$GROK_HOME/auth.json` when set, otherwise `~/.grok/auth.json`; if neither
  exists, `XAI_API_KEY` or `GROK_CODE_XAI_API_KEY` can be imported as deterministic metered xAI
  API-key credentials.

### `ah credentials encrypt <account-name>`

Encrypt a specific account's credentials:

```bash
# Encrypt a sensitive account
ah credentials encrypt cursor-sensitive
# Prompts for passphrase and encrypts the account's credentials

# Encrypt with specific cipher
ah credentials encrypt --cipher aes-256-gcm codex-work
```

### `ah credentials decrypt <account-name>`

Decrypt a specific account's credentials:

```bash
# Decrypt an account (removes encryption)
ah credentials decrypt cursor-sensitive
# Prompts for passphrase and decrypts the account's credentials
```

### `ah credentials encrypt-status [account-name]`

Check encryption status for accounts:

```bash
# Check all accounts
ah credentials encrypt-status

# Check specific account
ah credentials encrypt-status cursor-sensitive
# Shows: "cursor-sensitive: encrypted (AES-256-GCM)"
```

## Agent Session Integration

### Account Selection in `ah agent start`

The `ah agent start` command automatically selects appropriate credentials:

```bash
# Use specific account for a specific agent
ah agent start --agent codex --account work task-123

# Use default account for agent type
ah agent start --agent codex task-456  # Uses first active Codex account

# List available accounts for selection
ah agent start --agent codex --account ? task-789
```

**Selection Logic:**

1. **Explicit account**: Use `--agent` and `--account` flags if provided
2. **Task metadata**: Check if task specifies required agent and account
3. **Agent default**: Use most recently used active account for the agent type
4. **Interactive selection**: Prompt user if multiple accounts exist and none specified

**Note**: The `--agent` flag is required to specify which agent type to use. The `--account` flag selects a specific account within that agent type.

### Account Resolution

```rust
// Pseudocode for account resolution
fn resolve_account(
    agent: AgentType,
    requested_account: Option<String>
) -> Result<Account> {
    let accounts = get_accounts_for_agent(agent)?;

    match requested_account {
        Some(name) => {
            // Look up by (name, agent) pair
            accounts.find_by_name(&name)
                .ok_or(Error::AccountNotFound(name, agent))
        }
        None => {
            // Use most recently used active account for this agent
            accounts.iter()
                .filter(|a| a.status == Active)
                .max_by_key(|a| a.last_used)
                .ok_or(Error::NoActiveAccount(agent))
        }
    }
}
```

**Note**: Since the same account name can exist for different agents, the `--agent` flag is required to disambiguate. The account name alone is not sufficient for lookup.

### Credential Precedence for Proxied Agent Sessions

When a session is routed through Agent Harbor's LLM proxy, the agent's base URL
is pinned unconditionally, but its **credential** is resolved by precedence:

1. **A credential configured for the deployment** — an `[[llm-provider]]`
   preset's `api-key-file` / `api-key-env` / `api-key` for that endpoint, an
   explicit `--llm-api-key`, a resolved account, or a key the proxy issued for
   the session. A deliberate deployment choice wins.
2. **A credential the user has already exported.** `ANTHROPIC_API_KEY`,
   `OPENAI_API_KEY` / `CODEX_API_KEY`, `GEMINI_API_KEY` / `GOOGLE_API_KEY`,
   `AMP_API_KEY`, `GH_TOKEN` / `GITHUB_TOKEN` / `COPILOT_PROVIDER_API_KEY`, and
   the subscription forms `ANTHROPIC_AUTH_TOKEN` / `CLAUDE_CODE_OAUTH_TOKEN`,
   are **left untouched** when the user has set them. Agent Harbor recreates the
   effect those variables would have had on the agent, and the credential
   reaches the proxy verbatim.
3. **A start-up placeholder**, only when neither of the above applies, because
   several agent CLIs refuse to launch without a credential present. A
   placeholder is not a credential and never displaces one.

**The user can always override the credentials, and doing so does not take the
agent off the proxy.** Pinning and capture stay in force; only which credential
the proxy is asked to forward or substitute changes.

The same precedence applies to the `ah ask` agent dispatch, which shares the
per-agent variable table with the session launchers. The full statement,
including how credential aliases are grouped, lives in
[LLM Request Capture](LLM-Request-Capture.md#credential-precedence-for-a-proxied-agent).

### AH-Managed Agent Homes and Subscription Token Refresh

As of 2026-05-22, isolated runtime homes are not treated as throwaway session scratch space. Agent
Harbor uses a persistent AH-managed home for each third-party agent family under
`$AH_HOME/agents/<agent>/` while still keeping the user's real HOME out of the write path.

The rationale is credential freshness. Subscription-based agents commonly refresh local cached
access and refresh tokens during ordinary operation, and that refresh may invalidate the previous
token. If AH launched every session from a fresh home populated only from the credential registry,
then a valid token refresh performed by the third-party agent could be lost when the session ends.
The next launch would copy the older registry payload into the new home and may start with an
already invalid credential. A background file watcher or end-of-session import is not sufficient by
itself because a new session can start immediately after the agent writes refreshed credentials and
before AH has noticed the change.

The persistent AH-managed home solves that race while preserving the original isolation goals:

- The real user HOME is still protected. Third-party agents write token refreshes, settings, and
  native session files under AH-owned state, not into `~/.codex`, `~/.claude`, `~/.config/cursor`,
  or other host locations.
- The native credential file in the AH-managed home is allowed to carry forward the agent's own
  multi-session token refresh behavior.
- Native session transcripts remain redundant with AHR capture and are pruned from the AH-managed
  home after supervised sessions where AH regains control. Credential files, account projection
  markers, selected-model state, skills, and minimal agent configuration must be preserved.

Credential authority rules:

1. On first launch for an account, AH projects the selected registry credential into the agent's
   native credential path in the AH-managed home.
2. AH writes a projection marker recording the `(agent, account)` that owns that native credential
   file. When another account is selected later, the marker causes registry credentials for the new
   account to be projected instead of accidentally reusing the previous account's refreshed token.
3. On later launches of the same marked account, AH compares explicit freshness fields when the
   credential format exposes them (`expiresAt`, `expires_at`, `last_refresh`, and related
   agent-specific fields) and otherwise falls back to file modification time. If the AH-managed
   native credential file is fresher than the registry copy and has the same provider/auth/billing
   shape, AH treats the home copy as authoritative and re-imports it into the credential registry
   before launch.
4. At startup, AH also reads the user's real-home native credential locations as import sources.
   These host files are source-only: AH must not mutate `~/.codex`, `~/.claude`,
   `~/.config/cursor`, or similar native paths directly. If a host credential is fresher, has a
   compatible auth shape, and can be attributed to the selected account (or no multi-account
   ambiguity exists), AH imports it into the selected AH account and then projects the AH-owned copy
   into the managed home. This covers the case where the user ran the same agent outside Agent
   Harbor and refreshed local subscription tokens there.
5. If a host credential conflicts with the selected account identity, AH must not replace the
   selected account. If a host credential is fresher but unattributed while multiple active accounts
   exist for the same agent, AH must fail closed rather than silently use it for the wrong account.
   The desired next capability is a first-class "candidate credential" account state: import the
   payload under AH-owned storage, mark it as pending verification/attribution, and make it
   available only to explicit verification or a policy that allows trying unattributed alternates.
6. If the registry copy is fresher, such as after `ah credentials reauth` or `ah credentials import`,
   AH projects the registry copy into the persistent home.
7. When the proxy observes a production credential fault, it checks the primary account's native
   credential file in the AH-managed home before switching accounts. If the third-party agent has
   refreshed the primary token since launch, that refreshed primary credential is retried and
   re-imported into the registry. Only then does the proxy rotate to a compatible alternate.
8. After supervised launches where AH waits for the agent process to exit, AH removes known
   redundant native transcript/session artifacts from the persistent home. The current cleanup set
   includes Claude Code `.claude/projects`, Codex `.codex/sessions` and prompt history, Goose
   session/log directories, and OpenCode session/message/part storage. Pure exec launches that
   replace the AH process cannot run post-exit cleanup; those homes are cleaned on the next
   supervised launch for the same agent family.

This design means AH does not need to trust a stale registry snapshot when the third-party agent has
already refreshed its own subscription tokens. It also avoids relying on host-home symlinks or
custom provider configuration, both of which can bypass normal subscription-handling paths.

### Git Identity In An AH-Managed Home

The managed home is scoped at _credentials_ — it exists so third-party agents refresh their own
subscription tokens without writing into the user's real HOME. But `HOME` is not a
credential-only switch: it also relocates every path git resolves its configuration from
(`$HOME/.gitconfig` and `$HOME/.config/git/config`, absent `GIT_CONFIG_GLOBAL`/`XDG_CONFIG_HOME`).
An AH-managed home contains neither, so an agent launched into one has **no git identity at all**,
even though the caller has a perfectly good one.

The agent is nonetheless expected to commit: `ah task create` hands it a prepared worktree and the
task prompt routinely ends in "commit your work". So the first `git commit` fails with
`Author identity unknown` / `unable to auto-detect email address`, and what happens next is decided
by the agent rather than by Agent Harbor. Both observed outcomes are bad:

- The agent invents an identity and persists it, e.g.
  `git config --global user.email "<user>@agent-harbor.dev"`. Because the managed home is
  **persistent** (that is the whole point of the section above), the fabricated identity is written
  to `$AH_HOME/agents/<agent>/.gitconfig` and silently authors every later commit by that agent
  family — an attribution error that outlives the session that created it.
- The agent goes looking for the caller's real identity and passes it via `git -c user.email=…`.
  Attribution is then correct but incidental, it depends on the agent being resourceful enough to
  find it, and any `commit.gpgsign` the user configured is silently dropped.

Neither is a decision Agent Harbor made; both are an agent papering over a missing input.

The in-VM launch path already answers this question, and answers it differently: it seeds
`GIT_AUTHOR_NAME`/`GIT_AUTHOR_EMAIL`/`GIT_COMMITTER_NAME`/`GIT_COMMITTER_EMAIL` as
`Agent Harbor Agent <agent@agent-harbor.local>` before launching the agent. The local isolated-home
path has no counterpart.

> **Status — unspecified and unimplemented.** As of 2026-09 nothing supplies a git identity to an
> agent launched into an AH-managed home on the local path, and the two candidate answers differ in
> what a resulting commit _means_:
>
> 1. **Inherit the caller's identity.** Home isolation is aimed at credentials, so severing git
>    identity is collateral damage; restoring it returns the behaviour the user would have had
>    without isolation. Commits are attributed to the human who asked for them. This must resolve
>    the identity from the caller's real home _before_ `HOME` is overridden, and should carry
>    `commit.gpgsign` and `user.signingkey` with it or deliberately disable signing rather than
>    fail on it.
> 2. **Use a distinct agent identity**, matching the in-VM path. Commits are honestly marked as
>    machine-authored and are greppable after the fact, at the cost of no longer identifying the
>    responsible human in `git log` without consulting AH's own session records.
>
> The choice is a product decision about attribution of pushed commits, not an implementation
> detail, and it should be settled for the local and in-VM paths together — they disagree today.
> Until it is settled, agents will keep inventing identities, and any commit authored by an agent
> in an AH-managed home should be treated as having unreliable authorship.

### Developer Caches In An AH-Managed Home

The same `HOME` switch also relocates every cache a tool derives from `HOME`. Build caches are
not what the managed home exists to isolate, and moving them breaks the developer illusion
([Local-Sandboxing-on-Linux.md §1](Sandboxing/Local-Sandboxing-on-Linux.md): "host build caches are
immediately usable under the same paths"). The repository dev shell keys `CARGO_TARGET_DIR` on
`${XDG_CACHE_HOME:-$HOME/.cache}`. Measured on 2026-10-13, an agent launched with
`HOME=$AH_HOME/agents/claude` and no `XDG_CACHE_HOME`:

- built cold, although the developer's build at the same preserved path was warm;
- wrote its build into the managed home. That is live host state, carried across a branch view
  rather than cloned, so the writes left the branch;
- shared one target directory with every concurrent branch of the same agent family;
- left output that nothing reclaimed: 301 GB under `agents/claude/.cache` and 63 GB under
  `agents/codex/.cache` on the reporting host.

**Rule.** An agent launched into an AH-managed home sees the **launcher's** cache locations. Only
the tool-cache locations that an environment variable names in the sandbox's default tool-cache
table ([Local-Sandboxing-on-Linux.md §5.4.1](Sandboxing/Local-Sandboxing-on-Linux.md), "Default
tool‑cache overlays") are covered:

- `XDG_CACHE_HOME` is always set. Its value is the launcher's `XDG_CACHE_HOME`, or the launcher's
  `$HOME/.cache` when that is unset. The XDG Base Directory specification defines an unset
  `XDG_CACHE_HOME` as `$HOME/.cache`, so to every conforming consumer the explicit value is the
  same as the developer's default. No agent adapter points it into the managed home. OpenCode
  and Goose isolate `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_STATE_HOME`, which hold their
  credentials, sessions and settings, and their caches follow the developer's.
- `CARGO_HOME`, `RUSTUP_HOME` and `GOPATH` are passed on when the launcher sets them. AH never
  invents them when the launcher leaves them unset, because an environment may treat "unset"
  differently from the tool's default path. The repository dev shell moves an unset `CARGO_HOME`
  under `XDG_CACHE_HOME`, and a different `CARGO_HOME` changes the fingerprint of every registry
  dependency, which forces a full rebuild.
- Path-keyed variables such as `CARGO_TARGET_DIR` are not passed on. The launcher derived them from
  its own working directory, which need not be the agent's. The agent's environment derives them
  again from the cache locations above.

The values are paths, not mounts. Inside a path-preserving branch view
([FS-Snapshots-Overview.md](FS-Snapshots/FS-Snapshots-Overview.md)), the developer's cache path is
the branch's copy, so the agent reuses the warm build and its build writes land in the clone. An
unsandboxed launch, or a launch outside a branch, writes to the developer's caches exactly as the
developer's own build would. The rule applies to every launch with an AH-managed home, sandboxed
or not, through every agent adapter. The launcher exports these values into its own environment
before it prepares the agent, so every execution path inherits them. They are the launcher's own
effective locations, so the launcher's behaviour does not change. The Linux sandbox's bounded
agent environment allows the tool-cache variables. `--home-isolation host` launches inherit the
developer's environment unchanged.

What remains under the managed home: tool caches whose location no environment variable names
(`~/.npm`, `~/.gradle`, …), and `~/.cargo`/`~/.rustup` when the launcher leaves their variables
unset. `ah gc agent-home-caches` ([CLI/gc.md](CLI/gc.md)) reports these directories, and the
`.cache` that earlier launches filled. It deletes nothing; reclaiming them is the user's decision.

Implementation: [`crates/ah-cli/src/agent/managed_home_env.rs`](../crates/ah-cli/src/agent/managed_home_env.rs);
tests in [`crates/ah-cli/tests/agent_launch_developer_caches.rs`](../crates/ah-cli/tests/agent_launch_developer_caches.rs).

## Multi-Account Selection Policy

### Problem Statement (stand-alone)

This subsection describes the problem in isolation, without commitment to a particular
implementation. The selection algorithm described under "Current Policy" below is one solution that
we expect to evolve as we gather operational data and as each LLM provider's exact accounting
model gets pinned down.

Operators of Agent Harbor frequently hold multiple credential accounts for the same agent type —
e.g. several Claude Pro / Claude Max accounts, several Codex Pro accounts, several Cursor seats —
and want Agent Harbor's session launchers to use those accounts intelligently. The selection
policy must balance four competing objectives:

1. **Depletion goal.** Most subscription plans bill on a fixed window (commonly weekly). Quota
   that is _unused_ by the window's reset is lost — money paid, value evaporated. The policy
   should leave no quota on the table by the window boundary.

2. **Fresh-window-grab goal.** Providers reset quotas at the start of each new window. Every
   idle minute at the start of a fresh window is wasted capacity that cannot be recovered later
   in the same window. An account that has just rolled into a new window should be prioritized
   strongly enough that an early session uses it.

3. **Rolling-cap-risk goal.** Providers also enforce a _rolling_ cap — for Claude this is the
   well-known 5-hour message cap. Driving too many concurrent sessions through one account
   trips this cap, surfaces production 429s, and forces credential switching mid-session. The
   policy should keep per-account concurrent load below the rolling cap with margin to spare.

4. **Robustness under partial information.** The exact window length, reset time, current
   usage, and rolling-cap residue differ by provider, by plan tier, and by the headers the
   provider exposes. Agent Harbor must implement provider-specific telemetry adapters
   gradually. The selection policy must therefore work usefully with _zero_ telemetry (just
   round-robin + a sane concurrency cap), get better as each adapter lands, and never fail
   closed because one signal is missing.

These goals interact and sometimes conflict. A naive "highest remaining quota" would over-use
fresh-window accounts at the expense of accounts about to expire. A naive "round-robin" wastes
both the depletion and fresh-window opportunities. A naive "always the same account" trips the
rolling cap immediately. The policy must combine signals, not pick one.

Per-provider variance is real and will continue to grow. Anthropic's Claude Max plan, OpenAI's
Codex Pro plan, Cursor's seats, and Google's Gemini all bill differently; some use rolling
windows, some calendar windows, some both; some surface remaining quota in response headers,
some don't. The problem statement above is intentionally provider-agnostic. Each provider gets a
telemetry adapter that populates `HealthTelemetry::rate_limits` and friends; the policy reads
the (optional) fields uniformly.

### Current Policy (subject to change)

The current solution exposes the scoring policy as `SelectionStrategy::Auto` alongside the
existing `Default`, `RoundRobin`, and `HighestLimit` strategies. All four ship in parallel so
operators can compare them on real workloads; we'll drop the ones that don't earn their keep
once we have enough data to pick.

`Auto` evaluates each candidate account with a pure scoring function
(`ah_credentials::selection::score_account`) and ranks candidates highest-first. The selector
(`select_assignments`) is multi-slot aware: a caller asking for N concurrent sessions receives
an assignment that rotates across eligible accounts in score order while respecting a per-account
concurrency cap, doubling up only after every eligible account has taken at least one slot.

Hard exclusions remove a candidate from consideration entirely:

- `AccountStatus != Active`
- `concurrent_sessions >= max_concurrent_per_account` (default 2)
- inside the health-probe back-off window (`telemetry.next_verify_after > now`)
- past `telemetry.expires_at`

Soft scoring components combine additively:

- **`weekly_pressure`** — `clamp(log2(remaining_quota_fraction / remaining_time_fraction), -2, 5) *
W_PRESSURE`. The pressure ratio asymptotes high as a window nears reset with quota still on the
  table, capturing the depletion goal.
- **`new_window_bonus`** — linear decay from `W_FRESH` at the moment of window reset to zero
  after `fresh_window_seconds` (default one hour). Captures the fresh-window-grab goal.
- **`five_hour_risk`** — quadratic in inverse headroom times the current concurrent load.
  Penalizes low-headroom accounts under load. Drives the rolling-cap-risk goal.
- **`failure_backoff`** — quadratic in `consecutive_failures` from the health probe. Soft
  back-off outside the hard back-off window.
- **`rotation_jitter`** — tiny ε-weight bonus for the `RotationState`-preferred index, so tied
  candidates rotate deterministically across runs.

Each soft component checks whether its required inputs are present and contributes `0.0` if
not. With no telemetry adapter wired up for an agent the policy reduces to "round-robin across
active accounts, capped at `max_concurrent_per_account` per account, with health-probe back-off"
— strictly stronger than `RoundRobin` because of the concurrency cap and the back-off check.
As each provider's adapter populates `HealthTelemetry::rate_limits` and friends the policy
automatically gets sharper for that agent without changes to the policy code.

The full set of weights (`PolicyWeights`) is configurable per agent in `accounts.toml` so an
operator can tune a single provider without disturbing the others. The current defaults
(`PolicyWeights::default()`) are the agent-agnostic starting point and are explicitly part of
"subject to change" — they should be revised once we have operational data on which signals are
dominant in practice for each provider.

`Auto` falls back to most-recently-used when every candidate is hard-excluded (everything in
back-off / past expiry / at the concurrency cap), surfaced via
`SelectionReason::PolicyFallbackMostRecentlyUsed` so operators can distinguish "policy was
happy" from "policy gave up and we picked the least-bad option".

The single-account fast path (`SelectionReason::OnlyAccount`) short-circuits above the strategy
dispatch and is unaffected by `Auto`.

### Weekly-Limit Resets and Capacity Planning (provider-gated)

Some providers (currently OpenAI Codex/ChatGPT) grant a periodic stock of **usage-limit
resets** — consumable tokens that reset an account's weekly limit ahead of its natural window
boundary, and that **themselves expire if unused**. This adds a _second_ scarce, expiring
resource on top of the natural window, and it turns account selection from a stateless picker
into a **horizon-aware capacity planner**: the reset-spend decision and the everyday routing
decision are one joint optimization, not two. It is modeled behind a provider capability flag
(`supports_usage_reset`); accounts for providers without it are unaffected.

**Additional state** (extends `RateLimitInfo`): per account, `available_resets: u32` and, per
reset, an `expires_at`, observed by the same usage-telemetry path that populates `rate_limits`
(`ah credentials refresh-usage` / the usage loop). Concretely (D6, confirmed 2026-09-09): Codex/
ChatGPT "banked resets" — one granted to every Plus/Pro subscriber at launch, more earned via
promotions/referrals — each **expire 30 days after grant** and vanish if unredeemed; that 30-day
window is the `expires_at` the planner tracks. Triggering a reset is a provider **action** — a
"reset adapter" analogous to the refresh adapters, driven via the provider's CLI or WebUI; the exact
headless trigger API (CLI subcommand vs a WebUI action AH must drive) is the remaining open item of
discovery **S6/D6** in [Credential-Automation.md](Credential-Automation.md).

**Objective.** Maximize total usable capacity over a planning horizon. A reset token is
_convertible-but-forfeitable_ capacity — worth roughly one extra window **iff** it is spent on
an account that is at its limit, before the token expires, with enough runway afterward to use
the reclaimed quota. Two consequences fall out of this single objective:

1. **Which account to reset.** Among limited accounts, prefer the one **furthest from its natural
   window reset** — resetting an account that would naturally reset tomorrow buys ~1 day; one that
   resets in 6 days buys ~6. As a token nears its own `expires_at`, its spend-priority rises
   (use-it-or-lose-it): eventually "spend it suboptimally" beats "waste it entirely".
2. **How hard to lean on an account (routing feedback).** A reset is only cashable against an
   account that is _actually at its limit_. So an expiring reset can **invert** the selector's
   normal spread/preserve bias into **concentrate**: deliberately route more traffic onto the
   intended reset-target to drive it to its limit before the token expires, converting
   soon-to-be-lost potential into a real extra window. Reset-urgency therefore feeds _back_ into
   how often the account is chosen in the first place.

**Guardrails.** Concentrate-to-unlock is only rational when: **(reachable)** a lightweight demand
forecast (e.g. recent usage rate) says the target can realistically hit its limit before the
token expires — otherwise the token is lost regardless and routing must not be distorted;
**(runway)** enough time remains after the reset to actually spend the reclaimed window; and
**(autonomy-gated)** because this changes AH's spend/usage _pattern_, not just a one-off action,
it rides the unattended-authentication autonomy dial
([Credential-Automation.md](Credential-Automation.md)) — conservative/off by default, or surfaced
as a recommendation ("lean on `work-2` to cash a reset expiring Friday"), with an opt-in auto
mode.

**Policy shape.** Capacity planning is an additional, pluggable scoring dimension plus a
reset-spend action layered on `SelectionStrategy::Auto`. Inputs: per-account usage + natural
`reset_at`, the reset stock + expiries, and the demand forecast. Output: the joint decision —
which account to route to now **and** when/where to spend a reset. The heuristics above are the
default; alternative planners (demand-aware, reserve-holding) plug into the same objective. It is
surfaced in the WebUI Credentials page as available-resets + expiries + the planner's
recommendation.

<a id="known-gaps"></a>

### Known Gaps (work in progress)

- **Explicit window-length telemetry (shipped in AH-Browser M6)**: `RateLimitInfo` carries
  `window_seconds` and `observed_at`, and `SelectionStrategy::Auto` consumes the explicit window
  length for `weekly_pressure` and `new_window_bonus`. Legacy accounts without `window_seconds`
  still deserialize and keep those score components neutral.

- **Usage-limit collector (shipped in AH-Browser M5/M6)**: Claude and Gemini browser adapters
  populate `UsageRecord`, and `ah credentials refresh-usage` persists those observations into
  `HealthTelemetry::rate_limits`. The refresh worker is intentionally opt-in because it depends on
  authenticated browser profiles that may require human maintenance outside CI.

- **Daemon-side `concurrent_sessions`**: the per-account concurrent-session count requires
  daemon visibility into which session is using which account. Today `concurrent_sessions` is
  hardcoded to `0` for every candidate in the single-account `select_credential` path. Persisting
  each session's `associated_account` on `SessionRecord` (see
  [Session-to-Account Affinity and Persistence](#session-to-account-affinity-and-persistence))
  supplies the authoritative live-session count per `(agent, account)` and closes this gap.

- **Per-invocation strategy override (shipped)**: every direct launcher
  (`ah claude`, `ah codex`, …), `ah agent start`, and `ah review`
  commands accept `--accounts-strategy <STRATEGY>` to override
  `accounts.toml` for one invocation. Values: `default` |
  `round-robin` | `highest-limit` | `auto`. Has no effect when
  `--account NAME` pins a single account.

- **Multi-slot wiring in `ah review codebase` (shipped)**: with
  `--accounts-strategy auto` (or `accounts.toml`'s
  `selection-strategy = "auto"`) and 2+ active accounts for the agent,
  the per-reviewer launcher loop calls
  `select_assignments(slots_needed = reviewer_count)` and forwards a
  distinct `--account NAME` per reviewer (e.g. 6 reviewers × 3 accounts
  → 2-2-2). Failures loading the registry are non-fatal and degrade
  gracefully back to the per-launcher single-account resolver.

- **`SelectionStrategy::Auto` activation defaults (partly shipped)**: `ah review codebase`
  defaults to `Auto` when no explicit `--account` or `--accounts-strategy` is supplied. Other
  commands still require `--accounts-strategy auto` or `accounts.toml` opt-in; `RoundRobin` and
  `HighestLimit` remain selectable indefinitely.

## Repository-Scoped Provider and Account Routing & Restrictions

Users of Agent Harbor commonly hold multiple LLM accounts across several providers while working on
a mix of **open-source**, **personal private**, and **proprietary company-governed** projects.
Sending proprietary company code to a personal LLM account (or to a different client's corporate
account, or to an unapproved LLM provider) is a compliance and data-governance violation; conversely,
burning a company's paid quota on personal or unrelated open-source repositories violates employer
policy.

Because a [Workspace](Workspaces.md) is a collection of repositories — and because a
[Manager session](Manager-Agent.md) typically narrows that collection to a focused subset before
spawning implementation agents — provider and account eligibility is governed at the **repository
level** and evaluated over the **remaining list of repositories** in a session's active workspace
view.

### Per-Repository Governance Metadata and Declarative Routing Rules

Each repository $r$ can have associated LLM governance metadata restricting:

1. **Allowed LLM providers (`allowed-providers`)**: Which upstream LLM providers (e.g.
   `anthropic`, `openai`, `google`, `xai`, `cursor`, `github`, `openrouter`) are permitted to see
   code from repository $r$.
2. **Allowed LLM accounts (`allowed-accounts`)**: Which specific named Agent Harbor credential
   accounts (e.g. `personal`, `company-a`, `blocksense`, or agent-qualified `<agent>:<account>`
   such as `claude:company-a`) are permitted to see code from repository $r$.
3. **Classification and matching attributes (`classification`, `organization`, `tags`)**: Optional
   repository labels (`classification` ∈ `open-source` | `personal` | `proprietary`, `organization`
   owner slug, free-form `tags`) that declarative routing rules match against so repositories do not
   have to hardcode a developer's local account names in committed files.

Metadata and restrictions come from two sources that compose through the standard
[configuration hierarchy](Configuration.md):

- **Direct repository / workspace metadata**:
  - In-tree `<repo>/.agents/config.toml` and `<repo>/.agents/config.user.toml` under
    `[repo.llm-policy]` (`allowed-providers`, `allowed-accounts`, `classification`, `organization`,
    `tags`).
  - Workspace membership entries in `.agents/projects.toml` (for the `plain-git` materializer) or
    `.agents/workspace.toml` (`[repositories.<id>.llm-policy]`), and the server-side **DB repo**
    and **DB workspace** configuration fragments.
- **Declarative account-routing rules (`[[credentials.routing.rules]]`)**:
  - Defined in User, Workspace, DB Team, DB Org, or System configuration. Each rule matches a
    repository by one or more predicates — `repo-id`, `remote-regex` / `remote-glob` (matched
    against normalized Git remote URLs), `organization` (derived from the Git remote owner/org or
    explicit repo metadata), `path-glob`, `classification` (`open-source` | `personal` |
    `proprietary`), or `tags` — and contributes `allowed-providers`, `allowed-accounts`, and optional
    `preferred-accounts`.
  - **Example (personal vs. multi-company routing)**: A developer with a `personal` account, a
    `company-a` account, and a `company-b` account configures rules in their user
    `config.toml` stating that repositories under `github.com/company-a/*` (or
    `organization = "company-a"`) allow only `allowed-accounts = ["company-a"]`, repositories under
    `gitlab.company-b.com/*` allow only `allowed-accounts = ["company-b"]`, and repositories with
    `classification = "personal"` or `classification = "open-source"` allow
    `allowed-accounts = ["personal"]`. Neither company's repository needs to know about the user's
    other accounts, and open-source repositories need not commit personal account names into
    `.agents/config.toml`.

### Intersection Over the Remaining Repository Set

When a task starts in a multi-repository workspace, it is typically received first by a
[Manager session](Manager-Agent.md), which may reduce the set of repositories in the workspace
(via sub-session `repositories` grants, `ah repo select`, or execution-profile narrowing; see
[Workspace-Repositories.md §Full workspace starting points and session views](Workspace-Repositories.md#full-workspace-starting-points-and-session-views))
so implementation agents see only the repositories relevant to their work while excluded
repositories are parked in `<session-root>/.ah-parked/<repo-id>` and hidden by the sandbox.

When an implementation session (or any session $S$) prepares to launch or switch credentials, let
$\text{RemainingRepos}(S)$ be the non-empty set of repositories present in $S$'s active workspace
view. For each repository $r \in \text{RemainingRepos}(S)$:

1. **Per-repository effective policy**: Combine the direct metadata on $r$ with all matching
   `[[credentials.routing.rules]]` across configuration layers. Because provider and account
   restrictions are **security-critical data-governance controls**
   ([Configuration.md §Security-critical keys and the monotonic policy floor](Configuration.md#security-critical-keys-and-the-monotonic-policy-floor)),
   untrusted in-tree layers (`repo`, `repo-user`, unenrolled `workspace.toml`) may **narrow**
   (intersect) the allowed provider/account set established by trusted layers (System, DB Org, DB
   Team, User, DB Workspace, DB Repo), but **never widen** it outside what a trusted layer's
   routing rule or pin permits. An omitted `allowed-providers` or `allowed-accounts` field means
   unrestricted ($\top$) at that layer.
2. **Cross-repository intersection**: The session's effective policy is the intersection across
   every repository remaining in the session's workspace view:
   $$\text{EffectiveProviders}(S) = \bigcap_{r \in \text{RemainingRepos}(S)} \text{AllowedProviders}(r)$$
   $$\text{EffectiveAccounts}(S) = \bigcap_{r \in \text{RemainingRepos}(S)} \text{AllowedAccounts}(r)$$
3. **Why workspace reduction unlocks disjoint repositories**: A top-level workspace may contain
   both a personal repository ($r_1$, allowing only `personal`) and a company repository ($r_2$,
   allowing only `company-a`). Across the unreduced workspace $\{r_1, r_2\}$, the code-bearing
   intersection $\text{AllowedAccounts}(r_1) \cap \text{AllowedAccounts}(r_2)$ is empty ($\emptyset$).
   Once the Manager session reduces an implementation agent's workspace view to $\{r_2\}$,
   $\text{RemainingRepos}(S) = \{r_2\}$ has $\text{EffectiveAccounts}(S) = \{\text{company-a}\}$,
   allowing the implementation session to run with `company-a` while $r_1$ is parked and hidden.
   (For the Manager session itself, its credential eligibility is evaluated against the workspace's
   configured `[manager_agent.llm-policy]` or the repositories actually exposed to the Manager; if
   the Manager operates in metadata-only routing mode before repo materialization, it uses the
   workspace root's policy and delegates code-reading to narrowed sub-sessions.)
4. **Fail-closed on empty intersection**: If $\text{EffectiveProviders}(S) = \emptyset$ or no
   configured account for the requested agent satisfies both $\text{EffectiveProviders}(S)$ and
   $\text{EffectiveAccounts}(S)$, session launch **fails closed** with a typed error
   (`CredentialSelectionError::DisjointRepositoryPolicy`) that names each restricting repository
   $r \in \text{RemainingRepos}(S)$, its allowed set, and the configuration scope/rule that
   introduced the restriction.

### Enforcement at Session Start and Runtime Credential Switching

Repository provider and account restrictions are enforced as a **hard invariant** at every point
where credentials are chosen:

1. **Session-start selection (`ah_credentials::selection::select_assignments` / `resolve_account`)**:
   - Candidate accounts are filtered by $\text{EffectiveProviders}(S)$ and
     $\text{EffectiveAccounts}(S)$ **before** any strategy dispatch (`SelectionStrategy::Auto`,
     `Default`, `RoundRobin`, `HighestLimit`, or the single-account fast path
     `SelectionReason::OnlyAccount`).
   - An explicit `--account <name>` flag or task-level account request is validated against
     $\text{EffectiveProviders}(S) \cap \text{EffectiveAccounts}(S)$; if the requested account is
     not permitted for the session's remaining repositories, launch is refused rather than
     overriding the policy.
   - `SelectionReason::PolicyFallbackMostRecentlyUsed` (when all candidates are in health back-off
     or at concurrency cap) may only fall back within the **policy-permitted** candidate set; it
     never selects an account excluded by repository policy.
2. **Automated runtime credential switching (`crates/llm-api-proxy`)**:
   - When preparing a proxy session (`SessionManager::prepare_session_extended`), Agent Harbor
     passes the session's resolved `EffectiveRepoLlmPolicy` (`allowed_providers`,
     `allowed_accounts`) into `SessionConfig` and `DynamicCredentialSource`.
   - Static `alternate_credentials` seeded at launch include **only** accounts permitted by the
     session's `EffectiveRepoLlmPolicy`.
   - When `DynamicCredentialSource::load_alternate_credentials` reloads `accounts.toml` and `keys/`
     at switch time, it filters reloaded accounts through the session's `EffectiveRepoLlmPolicy`. An
     account added or re-enabled mid-session is eligible **only** if it satisfies both the
     provider/auth-mode compatibility check and the session's repository policy.

## Session-to-Account Affinity and Persistence

### Why Sessions Must Be Bound to Specific Accounts (Prompt Caching)

LLM providers apply price- and quota-determining **prompt-caching policies** that are isolated by
account or organization boundary (see
[Prompt Caching Across Providers and Agents](3rd-Party-Agents/Prompt-Caching.md)):

- **Price and quota impact**: On Anthropic (Claude API and Claude Pro/Max OAuth subscriptions) and
  OpenAI (Responses API and Codex ChatGPT subscriptions), reading from a warm prompt cache costs
  **0.1×** the base input price, whereas a cold cache write costs **1.25× to 2.0×** the base input
  price — a **12.5× to 20× cost multiplier** on the entire accumulated conversation prefix (system
  prompt, tool definitions, `CLAUDE.md`/`AGENTS.md`, and all prior turns). On subscription plans,
  cold cache writes burn through the 5-hour rolling session cap and weekly usage cap at a
  correspondingly higher rate.
- **Per-account cache isolation**: Provider prompt caches are keyed behind an account/workspace/org
  boundary (and, for subscription OAuth tokens, per subscription seat/account). If a session starts
  on account $A$ and later switches to account $B$ (on fork, crash recovery, executor migration, or
  premature rate-limit rotation), account $B$ has a cold cache for that session's prefix and must
  re-ingest and re-write the entire prefix from scratch.

Consequently, once an account is selected for a session, that session has a durable
**`associated_account`** (paired with its `associated_provider` and `agent_software`).

### Durable Persistence and Lifecycle Preservation

A session's `associated_account` is persisted in:

- The `sessions` table (`SessionRecord.associated_account` and `associated_provider` in
  `crates/ah-local-db/src/models.rs`, backed by SQLite and PostgreSQL migrations);
- The canonical `.ahr` recording stream (recorded in `SessionStarted` metadata and updated via a
  canonical `SessionAccountSwitched` event whenever runtime credential switching changes the active
  account);
- The live daemon session registry, which also feeds accurate per-account `concurrent_sessions`
  counts into `ah_credentials::selection::AccountCandidate`.

The `associated_account` MUST be preserved across all three session-continuity operations:

1. **Session Forking (`SessionForker`, native CLI forks, ACP `session/fork`, `--btw`, `--seed-from`)**:
   - When a parent session $S_{\text{parent}}$ is forked (whether via in-place ephemeral fork for
     `ah session prompt --btw`, process-level `--resume <id> --fork-session` / `codex exec fork`,
     ACP `session/fork`, or `ah task create --seed-from`), the child session inherits
     $S_{\text{parent}}$'s current `associated_account` by default.
   - Before launching the fork, Agent Harbor verifies that the inherited `associated_account` is
     permitted by the fork's own $\text{EffectiveProviders}(S_{\text{fork}}) \cap
     \text{EffectiveAccounts}(S_{\text{fork}})$. If permitted and active, the fork launches with that
     exact account projected into its managed home and proxy session so the fork's first turn hits
     the parent's warm prompt cache. If the fork's repository view narrowed or changed in a way that
     forbids the parent's account, selection falls back to an account permitted by the fork's
     policy (or fails closed if none exists).
2. **Crash Recovery and Dormant Resume (`Dormant` → `Resuming` → `Live`)**:
   - When a session is restored after an agent process crash, daemon restart, or `Dormant` park
     ([`Session-Lifecycle.md`](Session-Lifecycle.md) `Session::deliver`), the resume path MUST read
     `SessionRecord.associated_account` and re-bind the resumed agent process and proxy session to
     that exact account.
   - It MUST NOT re-run `SelectionStrategy::Auto` or round-robin from scratch on resume, as doing so
     would randomly assign a different account and destroy prompt-cache locality. Only if the
     persisted `associated_account` has been revoked/removed or is in a long-term limit window
     exceeding the configured wait-out threshold (below) may the resume path rotate to a
     policy-permitted alternate and record `SessionAccountSwitched`.
3. **Executor Migration (`ah agent command switch-os`)**:
   - When session leadership migrates to another executor
     ([`Session-Leadership-Migration.md`](Session-Leadership-Migration.md)), the flushed AHR stream
     and `SessionRecord` carry `associated_account` and `EffectiveRepoLlmPolicy`.
   - On the target executor, the continuation step resolves credentials for that same
     `associated_account` (using the shared credential vault / per-executor lineage
     `keys/{account}/executors/{target_executor}/{agent}.{ext}` per
     [Credential-Automation.md](Credential-Automation.md)) and launches the resumed agent under the
     same account, preserving prompt-cache affinity across machines and operating systems.

## Runtime Credential Switching

As of 2026-05-22, credential selection has four runtime layers:

1. **Session-start selection** chooses the initial stored account using explicit `--account`, config
   defaults, recency, round-robin, or highest-limit telemetry, filtered by the session's effective
   repository policy ($\text{EffectiveProviders}(S) \cap \text{EffectiveAccounts}(S)$) and honoring
   any inherited `associated_account` on fork, resume, or migration.
2. **Persistent-home refresh import** reconciles the selected account's native credential file from
   AH's managed agent home before launch and before proxy credential rotation.
3. **Host refresh import** reconciles fresher native credentials from the user's real HOME into AH
   storage before launch when the credential can be safely attributed. This is an import step, not
   host-file management: after import, AH owns the copy it may invalidate, promote, or project.
4. **Runtime switching and rate-limit wait-out** handles production provider faults after a session
   is already running. When a 5-hour rolling session limit is encountered, the switcher first
   evaluates the **session-limit wait-out policy** (below) before rotating away from the session's
   `associated_account`. When rotation is required, Agent Harbor chooses one of three mechanisms per
   agent/version:
   - **Proxy-side auth switching**: the proxy rebuilds provider authentication with a
     policy-permitted alternate account, updates the session's durable `associated_account`, and
     retries upstream without forwarding the credential fault to the local agent.
   - **Dynamic local credential switching**: Agent Harbor rewrites a managed credential helper/file
     and returns a retry-inducing response only for agent versions proven to re-read that helper.
   - **Fail closed**: Agent Harbor records the fault and surfaces a typed halt because no compatible
     or policy-permitted recovery path is available.

### Configurable 5-Hour Session Limit Wait-Out Before Switching

Subscription plans (such as Claude Pro/Max and ChatGPT Plus/Pro) and tiered API accounts enforce
rolling **5-hour session limits** (or similar short-horizon window caps) alongside longer weekly or
monthly caps. When a session hits a 5-hour session limit mid-task, immediately switching to a
second account has two costs:

1. It breaks prompt-cache affinity with the session's `associated_account`, forcing the alternate
   account to pay a full cold-cache write on the entire conversation prefix; and
2. It fragments concurrent load across accounts when the current account's 5-hour window was about
   to reset in a few minutes anyway.

Operators can configure the automated credential switcher to **wait out** 5-hour session limits up
to $N$ minutes before switching the session's associated account:

```toml
[credentials.switching]
# Wait out a 5-hour session limit if its reset is at most N minutes away.
# If the reset is more than N minutes away, switch credentials immediately.
# Set to 0 (or "0m") to always switch immediately when an alternate is available.
wait-out-session-limit-up-to = "15m"
```

#### Decision Rule on Session-Limit Faults

When the proxy (or session runner) receives a per-account session rate/usage limit response (HTTP
`429` or provider-specific quota payload indicating a 5-hour / rolling session window limit):

1. **Refresh primary home token first**: As before, check whether the agent refreshed its own
   primary token in the AH-managed home; if a fresher unread token exists for the current
   `associated_account`, retry with it first.
2. **Determine time to limit reset ($\Delta t = t_{\text{reset}} - t_{\text{now}}$)**:
   Extract the reset timestamp $t_{\text{reset}}$ from the upstream response and account telemetry
   in priority order:
   - Provider rate-limit reset headers (e.g. Anthropic `anthropic-ratelimit-unified-reset`,
     `anthropic-ratelimit-requests-reset`, `anthropic-ratelimit-tokens-reset`, OpenAI
     `x-ratelimit-reset-requests` / `x-ratelimit-reset-tokens`, standard `Retry-After` seconds or
     HTTP-date);
   - Provider structured error body fields (e.g. Claude / ChatGPT backend `resets_at`,
     `reset_at`, `resets_in_seconds`, `retry_after`);
   - Persisted account telemetry (`HealthTelemetry::rate_limits.reset_at` in `accounts.toml`).
3. **Compare $\Delta t$ against the configured threshold $N$ (`wait-out-session-limit-up-to`)**:
   - **Case A — Wait out ($\Delta t \le N$ and $N > 0$)**:
     - Do **not** switch credentials. Keep the session's `associated_account` unchanged.
     - Emit a structured session event `SessionWaitingForRateLimitReset` (carrying
       `account`, `provider`, `reset_at`, `wait_duration_secs`, and `threshold_secs`) to the daemon
       and `.ahr` stream.
     - **Watchdog / slow-threshold coordination**: While a session is in an active planned
       rate-limit wait-out, the anti-halting watchdog and `notifications.slow-threshold` timer treat
       the wait window as accounted-for rate-limit suspension rather than an unannounced hang, and
       the TUI/WebUI render a live countdown (`Waiting for <account> limit reset in Mm Ss`).
     - Sleep until $t_{\text{reset}}$ (plus a small 1–2s clock-skew buffer, bounded by session
       cancellation), then retry the request on the **same** `associated_account`.
     - _Prompt-cache TTL note_: When $\Delta t$ is within the provider's prompt-cache TTL (e.g.
       5 minutes default, or 30m/1h when extended cache TTL is active), waiting out the reset both
       retains the account and hits the warm cache upon resume.
   - **Case B — Switch credentials ($\Delta t > N$, or $N = 0$, or $t_{\text{reset}}$ is unknown /
     unbounded, or the fault is a weekly/monthly cap or 401/403 auth failure)**:
     - Reload dynamic alternates via `DynamicCredentialSource`, filter candidates by provider/auth
       compatibility **and** the session's effective repository policy
       ($\text{EffectiveProviders}(S) \cap \text{EffectiveAccounts}(S)$), and rank eligible
       alternates using `SelectionStrategy::Auto` (preferring accounts with ample 5-hour headroom
       and low `concurrent_sessions`).
     - If an eligible alternate account $A_{\text{next}}$ is found: switch the proxy session's
       active credential to $A_{\text{next}}$, **persist $A_{\text{next}}$ as the session's new
       `associated_account`** (updating `SessionRecord.associated_account` and emitting
       `SessionAccountSwitched { from_account, to_account, reason: RateLimitResetExceedsWaitWindow, reset_in_secs }`),
       and retry the request immediately.
     - If **no** eligible alternate account is permitted by the session's repository policy (or all
       permitted accounts are exhausted): fail closed without ever leaking the request to an
       unauthorized account (or, if $\Delta t$ is known and no alternate exists, surface the exact
       reset time and restricting repository policy in the error diagnostic).

### Implemented Runtime Paths

| Agent family                     | Current runtime path                                                                                                                                                                                                                                                                                                                                               | Auth shape AH must mimic                                                                                                                                         | Subscription protocol status                                                                                                                                                                                                                                                                                                                                 | Latest evidence                                                                                                                                                                                                            |
| -------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code                      | Subscription OAuth bearer via `ANTHROPIC_AUTH_TOKEN`, from the account projected through `AH_CLAUDE_CREDENTIALS_JSON_FILE`; proxy-side Anthropic auth remains fallback. **`apiKeyHelper` must not be used for these credentials** — see "Why not `apiKeyHelper`" below.                                                                                            | Claude OAuth bearer (`Authorization: Bearer`). An Anthropic API key (`x-api-key`) applies only to explicitly configured API-key mode, which AH does not project. | Verified Claude Code OAuth bearer.                                                                                                                                                                                                                                                                                                                           | Bearer launch verified on Claude Code `2.1.272`, 2026-09-25; the `apiKeyHelper` path was disproven on the same version and date.                                                                                           |
| Codex CLI                        | Proxy-side auth switching. Do not rely on rewriting `$CODEX_HOME/auth.json` in a running process.                                                                                                                                                                                                                                                                  | OpenAI-compatible or ChatGPT-backend `Authorization: Bearer`, depending on stored mode.                                                                          | Verified ChatGPT subscription backend protocol; accepts native `chatgpt` / `chatgptAuthTokens` auth modes.                                                                                                                                                                                                                                                   | Source-backed plus Codex CLI `0.130.0` transparent probe, 2026-05-20.                                                                                                                                                      |
| Qwen                             | Proxy-side auth switching for the studied OpenAI-compatible provider path.                                                                                                                                                                                                                                                                                         | OpenAI-compatible `Authorization: Bearer`.                                                                                                                       | Not applicable for the studied path; API-key/provider mode only.                                                                                                                                                                                                                                                                                             | Source-backed plus transparent probe, 2026-05-20.                                                                                                                                                                          |
| OpenCode, Goose                  | Proxy-side auth switching for API-key providers. AH derives the upstream provider from stored credential shape and filters alternates to the same provider/auth shape.                                                                                                                                                                                             | OpenAI/OpenRouter bearer, Anthropic `x-api-key`, or Google `x-goog-api-key`.                                                                                     | Not applicable for the current AH path; provider API-key mode only.                                                                                                                                                                                                                                                                                          | Source-backed plus transparent probes, implemented 2026-05-21.                                                                                                                                                             |
| Gemini CLI                       | Web re-auth and registry import for Google OAuth subscription credentials; proxy-side auth switching for API-key mode only.                                                                                                                                                                                                                                        | `x-goog-api-key` for Google Gemini API-key mode. Google OAuth stores `google_accounts.json`, `oauth_creds.json`, and selected auth settings.                     | Sign in with Google / Code Assist OAuth uses a separate `cloudcode-pa.googleapis.com` protocol. AH can acquire/import these credentials, but runtime proxy impersonation remains fail-closed until that wire protocol is implemented and validated.                                                                                                          | Source-backed plus Gemini CLI `0.41.2` transparent probe, 2026-05-20; installed-source OAuth audit, 2026-05-21; web re-auth acquisition implemented 2026-05-22.                                                            |
| Cursor Agent, GitHub Copilot CLI | Proxy-side auth switching only, with fixed-version wire/auth impersonation.                                                                                                                                                                                                                                                                                        | `BearerToken` auth mode: Cursor bearer or GitHub/Copilot bearer on provider-native routes; API-key / bring-your-own-key modes are separate.                      | Subscription-style bearer protocols are fixed-version reverse engineered, not stable public contracts. Stored Cursor access tokens and Copilot `copilot_tokens` are extracted as opaque bearer credentials, not Claude/Codex `OAuthSubscription`.                                                                                                            | Closed-source transparent probes, 2026-05-20; extraction coverage updated 2026-05-21; bearer-mode split implemented 2026-05-21.                                                                                            |
| Grok Build                       | Native `grok login`, API-key acquisition from `XAI_API_KEY` / `GROK_CODE_XAI_API_KEY`, import from `$GROK_HOME/auth.json`, and web re-auth through the existing browser-wrapper flow. Stored OAuth/session accounts project to `$HOME/.grok/auth.json`; stored API-key accounts launch with `XAI_API_KEY` because flat API keys are not native `auth.json` syntax. | OpenAI-compatible xAI API-key bearer for `api_key` / `XAI_API_KEY`; xAI OAuth/session tokens are kept as subscription bearer credentials.                        | xAI OAuth goes through Grok/xAI login origins (`grok.com`, `auth.x.ai`, `x.ai`). AH does not expose Grok's upstream `--device-auth` flag through `credentials add`. Proxy-side auth switching preserves API-key vs OAuth billing mode; installed Grok `0.2.73` cached the OAuth bearer across post-fault retries after `$GROK_HOME/auth.json` was rewritten. | M18 implementation and focused tests plus `just probe-agent-credential-reload grok 90`, 2026-07-02; transparent request capture routes from M17 cover `cli-chat-proxy.grok.com`, `api.x.ai`, and forward-only `auth.x.ai`. |
| Unclassified agents              | Fail closed.                                                                                                                                                                                                                                                                                                                                                       | Unknown.                                                                                                                                                         | Unknown.                                                                                                                                                                                                                                                                                                                                                     | No safe no-cost transparent probe yet.                                                                                                                                                                                     |

Subscription credentials are the preferred production recovery path for subscription-limit faults.
Agent Harbor must not silently recover a subscription exhaustion by switching to a metered API key,
because that can change the user's cost model. Metered API-key switching is still useful for
bring-your-own-key provider-mode agents and explicitly configured metered fallback policies.

#### Why not `apiKeyHelper`

`apiKeyHelper` is Claude Code's documented mechanism for supplying an **Anthropic API key**, which
Claude Code then sends as `x-api-key`. Agent Harbor does not project API keys: a stored Claude
account is a claude.ai subscription OAuth credential (`sk-ant-oat…` plus `expiresAt`), and the
projection path only runs when no API key is configured. Presenting that OAuth token through
`apiKeyHelper` therefore presents a bearer token as an API key, which Anthropic rejects:

```text
401 API key is invalid
```

The launch also warns that "another auth source is set and takes precedence over your claude.ai
login", because the helper suppresses the OAuth login it was supposed to be carrying.

Agent Harbor previously configured this helper (with TTL `0`) to get dynamic credential re-reads
during retries. That was a category error rather than a version regression: because the helper was
only ever fed a projected OAuth token, it could not have authenticated any credential AH projects.
It has been removed. Subscription credentials are passed as `ANTHROPIC_AUTH_TOKEN`, verified working
on Claude Code `2.1.272` (2026-09-25).

Credential switching for Claude therefore relies on proxy-side auth, as it does for the other
closed-source agents, rather than on an in-agent helper. If a future dynamic path is proposed, it
must be validated with a real request that authenticates — a probe showing only that the agent
re-read a file does not show that the resulting request was accepted.

### Capability Model

Each agent/version compatibility record must answer:

- **Preferred strategy**: `proxy-side-auth`, `dynamic-credential-helper`, or `fail-closed`.
- **Subscription strategy**: the strategy to use for subscription-plan credentials and limits. This
  can differ from the preferred runtime strategy when the implemented path is API-key based.
- **Fallback strategy**: optional, used when the preferred strategy is disabled or unsafe.
- **Credential reload behavior**: dynamic after retry, cached for process, static process
  credential, or unknown.
- **Proxy auth scheme**: exact headers/query/auth transforms the proxy must emit.
- **Billing model**: subscription-preferred, metered API key, or unknown. This guards against
  accidental fallback from subscription credentials to more expensive metered provider usage.
- **Subscription protocol**: the specific subscription auth protocol AH can emulate or manage,
  whether it is verified, fixed-version reverse engineered, unverified, or not applicable.
- **Fault policy**: which upstream status/body shapes trigger client retry, client halt,
  credential switch, or proxy-only retry.
- **Evidence**: source-backed, official documentation, transparent MITM experiment,
  installed-binary experiment, or session-file scan.
- **Version pin**: exact third-party agent version, package/source commit when available, date, and
  command used to verify.
- **Impersonation requirement**: closed-source agents with no stable public auth contract must be
  handled by impersonating a fixed tested version. If the installed version is outside the verified
  range, Agent Harbor must downgrade capability or fail closed until revalidated.

Open-source agents must be rechecked by source review and transparent probes. Closed-source agents
must be treated as black-box protocols: if Agent Harbor cannot inspect source and cannot prove the
new version's auth and retry behavior, it should keep proxy-side auth limited to the most recently
reverse-engineered fixed-version wire shape and mark dynamic local credential switching unsupported.

Subscription and API-key credentials are separate compatibility classes. For example, Codex
ChatGPT login uses the ChatGPT backend while OpenAI API keys use the Responses API; Gemini Code
Assist OAuth uses Code Assist endpoints while Gemini API keys use the Gemini API; Cursor login
tokens use Cursor's bearer/Connect protocol while Cursor API keys are a separate credential input;
and Copilot GitHub-hosted model access uses GitHub/Copilot bearer auth while `COPILOT_PROVIDER_*`
variables select bring-your-own-key routing. Runtime switching must only consider alternates with
the same provider and auth mode unless the user has explicitly opted into metered fallback.

The proxy-level auth-mode vocabulary intentionally distinguishes:

- `ApiKey`: provider API-key mode. OpenAI-compatible providers usually send `Authorization: Bearer`;
  Anthropic sends `x-api-key`; Gemini sends `x-goog-api-key`.
- `OAuthSubscription`: special subscription transports with known endpoint/header transforms. As of
  2026-05-21 this means Claude Code OAuth and Codex ChatGPT backend auth.
- `BearerToken`: opaque provider-native bearer credentials. As of 2026-05-21 this is used for
  fixed-version Cursor and GitHub Copilot subscription-like tokens so AH can switch tokens without
  accidentally routing them through Claude/Codex subscription code.
- `BrowserBackend`: browser-session automation for web-only subscription paths.

### Future Version Test Requirements

For every supported third-party agent version bump:

1. Record the exact version, package/source commit, date, platform, and launch command in
   `specs/3rd-Party-Agents/`.
2. Run the transparent capture sentinel for the exact production hostname/model path. Abort if the
   sentinel is not captured before any real provider request.
3. Run `just probe-agent-credential-reload <agent> ...` and record whether retries use the primary
   or switched credential fingerprint.
4. Run `just probe-agent-fault-matrix ...` for temporary 429, subscription/quota 429, 500, 505, and
   provider-specific structured payloads.
5. While the transparent proxy session is already running, add a compatible account, remove an
   account, and re-authenticate an account with the same name; verify that the next credential
   fault observes the updated registry and preserves provider/auth/billing compatibility.
6. While a transparent proxy session is already running, let or simulate the third-party agent
   refreshing the native credential file in AH's managed home; verify that the next launch and the
   next proxy credential fault both prefer the refreshed home credential for the same projected
   account and do not apply it to another account.
7. Simulate a user running the same agent outside Agent Harbor by writing a fresher real-home
   native credential file before launch. Verify that startup imports it into AH storage when it
   matches the selected account or when no ambiguity exists, and verify that an unattributed
   candidate does not overwrite the selected account when multiple active accounts exist.
8. For open-source agents, review the local source for credential loading, client construction,
   retry classification, and provider SDK defaults.
9. For closed-source agents, compare request headers, auth placement, user agent, endpoints, and
   retry timing to the previous fixed-version impersonation profile.
10. Run the provider web re-auth probe for every supported subscription path:
    `ah credentials reauth <account> --method web --browser-profile <fresh-profile>`. Verify that
    the agent opens the browser through AH's wrapper, writes the expected native credential files in
    the acquisition HOME, and that the imported registry credential has the expected auth mode.
11. Repeat web re-auth with an already logged-in browser profile and with a deliberately logged-out
    or 2FA-required profile. The first case should complete without unnecessary prompts; the second
    must surface the provider login window and resume extraction after the user finishes.
12. Verify terminal prompt handling. If a provider changes the native login command so that choosing
    browser login cannot be pre-seeded by config or flags, add or update the Rust expect driver
    before enabling web re-auth for that agent/version.
13. Update `AgentSoftware::credential_switching_capability()` and the 3rd-Party-Agents matrix in
    the same change as any code or config that depends on the new behavior.
14. Add or update automated regression tests for provider detection, alternate filtering, billing
    model preservation, header construction, credential projection, transient retry, credential
    switching, and fail-closed behavior before enabling the capability in production.

## TUI Integration

### Account Selection in Launch Options

The TUI's advanced launch options modal includes account selection:

```
┌─ Advanced Launch Options ──────────────────────────┐
│ ┌─ Sandbox & Environment ─┐ ┌─ Launch Actions ─┐    │
│ │ Sandbox Profile: local   │ │ [t] New Tab      │    │
│ │ Working Copy: auto       │ │ [s] Split View   │    │
│ │ FS Snapshots: auto       │ │ [h] Horiz Split  │    │
│ │ Account: ▾ codex-work    │ │ [v] Vert Split   │    │
│ │ Timeout: 30m             │ └─────────────────┘    │
│ │ Output Format: text      │                         │
│ └─────────────────────────┘                         │
└─────────────────────────────────────────────────────┘
```

**Account Selector Features:**

- **Dropdown interface**: Shows available accounts for each selected agent (one dropdown per agent)
- **Status indicators**: Color-coded account status (active/expired/invalid)
- **Quick selection**: Keyboard shortcuts for frequently used accounts
- **Account details**: Hover/selection shows account metadata (email, creation date)

## Health Monitoring Integration

### Enhanced `ah health` Command

The `ah health` command now includes credential status across all accounts:

```bash
ah health

Agent Harbor Health Report
═══════════════════════════

System Status: ✓ Healthy
Database: ✓ Connected
Credentials: 8 accounts (7 active, 1 expired)

Codex Accounts:
├── work (john.doe@company.com)
│   ├── Status: ✓ Active
│   ├── Plan: team
│   ├── Primary: 0% used (resets 2h 15m)
│   └── Secondary: 100% used (resets 16h 30m)
├── blocksense (dev@blocksense.io)
│   ├── Status: ✓ Active
│   ├── Plan: team
│   └── Primary: 10% used (resets 5h 45m)
└── personal (john.doe@gmail.com)
    ├── Status: ✓ Active
    ├── Plan: free
    ├── Primary: 45% used (resets 4h 30m)
    └── Secondary: 0% used (resets 1d 2h)

Claude Accounts:
├── work (john.doe@company.com)
│   ├── Status: ✓ Active
│   └── Usage: 234 tokens (2.1% of limit)
├── blocksense
│   ├── Status: ✓ Active
│   └── Usage: 1,247 tokens (12.3% of limit)
└── personal (john.doe@gmail.com)
    ├── Status: ✓ Active
    └── Usage: 567 tokens (5.6% of limit)

Cursor Accounts:
├── work (john.doe@company.com)
│   ├── Status: ⚠️ Expired
│   └── Last valid: 2025-01-18 13:10:00
└── personal (john.doe@gmail.com)
    ├── Status: ✓ Active
    └── Plan: pro

Issues: 1 expired account
Recommendations:
- Re-authenticate: ah credentials reauth cursor work
```

**Health Features:**

- **Account status overview**: Summary of total accounts and their states
- **Per-account details**: Current usage, limits, and expiration status
- **Color coding**: Green for healthy, yellow for warnings, red for errors
- **Usage metrics**: Current consumption percentages and reset times
- **Actionable recommendations**: Specific steps to resolve issues

## Security Considerations

### Credential Protection

- **Default storage**: Credentials stored in plaintext for immediate access without unlock
- **Per-account encryption**: Individual accounts can be encrypted while others remain accessible
- **Selective security**: Encrypt only sensitive accounts (e.g., production, company accounts)
- **Master key management**: Argon2id-derived keys with configurable cost parameters (memory/iterations/parallelism) per encrypted account
- **Interactive unlock**: Encrypted accounts require passphrase entry on first use per session
- **Key rotation**: Support for credential re-encryption with new keys for individual accounts
- **Memory safety**: Credentials decrypted only in memory where possible and zeroed after use.
  Runtime credential files for stored accounts persist only inside AH-managed agent homes so
  third-party token refreshes survive across sessions; temporary acquisition homes are cleaned up,
  and redundant native session transcripts should be pruned after supervised sessions.

### Access Control

- **File permissions**: Credential files readable only by owner
- **Audit logging**: Track credential access and usage
- **Expiration handling**: Automatic cleanup of expired sessions

### Credential Acquisition Security

- **Isolated execution**: Agent software runs in temporary directories
- **Network monitoring**: Detect and prevent credential exfiltration
- **Session cleanup**: Ensure no persistent credential storage in temp directories
- **Validation**: Verify acquired credentials before storage

### Enterprise Credential Storage (policy override)

Under an enterprise tenant policy (the offline-vault policy of
[`Enterprise-Control-Plane.md`](../platform/specs/Enterprise-Control-Plane.md) §2.2), the
plaintext and persistent-home defaults above are **overridden** — they are the
convenience posture for individual users, never the enterprise posture. When the
active tenant enforces enterprise credential storage:

- **No plaintext registry entries.** The `encryption-enabled = false` default does
  not apply; every registry credential is stored only as a vault-wrapped blob, and a
  plaintext `accounts.toml` credential payload is refused.
- **No persistent native credential files holding long-lived secrets.** The
  AH-managed agent home may hold only short-lived, lease-bound material; a
  long-lived provider token is never written to a persistent native credential file
  on disk.
- **Vault-backed projection via a helper/proxy.** Credentials are projected into an
  agent session only through a vault-backed credential helper/proxy that requires a
  **fresh server-signed `credential_use_permit`** (max 15-minute TTL, ECP §2.2)
  before each unwrap/use — never a bare file copy that outlives the session.
- **OS/TPM-bound storage for unavoidable local material.** Any local material that
  genuinely must persist is sealed to the OS secure enclave / TPM (non-exportable),
  not left as a world-of-the-user readable file.
- **Mandatory wipe-on-next-contact.** Lease-bound offline entries are wiped on the
  next contact after lease expiry or on deprovision, and the cleanup is mandatory,
  not best-effort.
- **Upstream rotation for every cached/shared credential.** Because a cached
  plaintext secret cannot be cryptographically un-read, every credential that may
  have been cached or team-shared is driven through the provider-side **upstream
  rotation** workflow (the `rotation_required` path, ECP §2.2) on membership change
  or deprovision.

This overrides the [Credential Protection](#credential-protection) and
[AH-Managed Agent Homes](#ah-managed-agent-homes-and-subscription-token-refresh)
defaults for enterprise tenants; personal-workstation behavior is unchanged. The
erasure obligations for these stores are enumerated in ECP §5.2.

## Configuration

### Credential Storage Settings

Credential storage configuration follows Agent Harbor's standard [configuration hierarchy](Configuration.md):

```toml
[credentials]
# Storage location (relative to config directory)
storage-path = "credentials"

# Global encryption defaults (optional)
encryption-enabled = false  # Default encryption for new accounts
encryption-cipher = "xchacha20-poly1305"  # Default committing AEAD (aes-256-gcm supported where AES-NI is guaranteed)
# Argon2id KDF cost parameters
argon2-memory-kib = 65536   # 64 MiB
argon2-iterations = 3
argon2-parallelism = 1

# Auto-verification settings
auto-verify-interval = "24h"  # Check credential validity periodically
auto-verify-on-start = true  # Verify credentials when Agent Harbor starts

# Default account selection
default-accounts = [
  { agent = "codex", account = "work" },
  { agent = "claude", account = "personal" },
]

[credentials.switching]
# Wait out a 5-hour rolling session limit if the reset is at most N minutes away.
# If the reset is more than N minutes away, switch to a policy-permitted alternate
# account and update the session's associated account.
wait-out-session-limit-up-to = "15m"

# Declarative repository-to-account/provider routing rules.
# Evaluated for each repository in a session's remaining workspace view and
# intersected across all remaining repositories.
[[credentials.routing.rules]]
name = "personal-and-oss-projects"
match = { classification = ["personal", "open-source"] }
allowed-providers = ["anthropic", "openai", "google", "xai"]
allowed-accounts = ["personal"]

[[credentials.routing.rules]]
name = "company-a-proprietary"
match = { organization = "company-a", classification = ["proprietary"] }
allowed-providers = ["anthropic", "openai"]
allowed-accounts = ["work", "company-a-backup"]

[[credentials.routing.rules]]
name = "blocksense-repos"
match = { remote-glob = "*github.com[:/]blocksense-network/*" }
allowed-providers = ["anthropic", "openai"]
allowed-accounts = ["blocksense"]
```

**Note**: Individual accounts can override the global `encryption-enabled` setting with their own `encrypted` field in `accounts.toml`.

### TUI Settings

```toml
[tui.credentials]
# Default account selection behavior
default-credentials = "last-used" # other options are `always-ask` and `use-preferred-account`

# Account selector style
account_selector_style = "dropdown"  # dropdown, list, compact
```

When `use-preferred-account` is selected, check whether the user has multiple credentials for the selected agent type. If there are multiple credentials, require that only one of them is marked with the property `preferred = true`.

## Implementation Notes

### Credential Storage Format

Each credential file (`keys/{account}/{agent}.json`) stores the raw credential payload extracted from the agent software. The format varies by agent:

**Codex** (`keys/blocksense/codex.json`):

```json
{
  "id_token": "eyJ...",
  "access_token": "sk-...",
  "refresh_token": "refresh_...",
  "account_id": "user_abc123"
}
```

**Claude** (`keys/blocksense/claude.json`):

```json
{
  "claudeAiOauth": {
    "accessToken": "sk-ant-oat01-...",
    "refreshToken": "sk-ant-ort01-...",
    "expiresAt": 1771032153776,
    "rateLimitTier": "default_claude_max_20x",
    "scopes": ["user:inference", "user:profile"],
    "subscriptionType": "max"
  }
}
```

**Cursor login token** (`keys/blocksense/cursor-cli.json`):

```json
{
  "cursorAuth/accessToken": "eyJ...",
  "cursorAuth/refreshToken": "eyJ...",
  "cursorAuth/apiKey": "optional-api-key"
}
```

For runtime subscription switching, AH uses the access token as a fixed-version Cursor bearer
credential in `BearerToken` auth mode. The API key field is a separate metered/API-key mode and is
not compatible with bearer alternates.

**Grok Build OAuth/session token** (`keys/blocksense/grok.json`):

```json
{
  "https://auth.x.ai::<client-id>": {
    "key": "xai_oauth_access_token",
    "auth_mode": "oidc",
    "refresh_token": "xai_refresh_token",
    "expires_at": "2026-07-30T12:00:00.000Z",
    "oidc_issuer": "https://auth.x.ai"
  }
}
```

Metered Grok API-key accounts use a separate `api_key` payload imported from
`XAI_API_KEY` or `GROK_CODE_XAI_API_KEY`. AH keeps Grok OAuth/session bearer
credentials and metered API-key credentials in distinct auth modes so
proxy-side switching preserves billing compatibility.

**GitHub Copilot CLI** (`keys/blocksense/copilot.json`):

```json
{
  "last_logged_in_user": { "host": "https://github.com", "login": "alice" },
  "copilot_tokens": {
    "https://github.com:alice": "github_pat_or_oauth_token"
  }
}
```

AH treats extracted Copilot tokens as GitHub/Copilot bearer credentials in `BearerToken` auth mode.
Bring-your-own-key provider environment variables are intentionally outside this subscription
credential format.

Account metadata (name, aliases, creation time, status) is stored separately in `accounts.toml`, keeping credential files simple and agent-native.

### Account Resolution Algorithm

1. **Explicit specification**: Use `--agent` and `--account` flags or TUI selection
2. **Task configuration**: Check task metadata for required agent and account
3. **Default mapping**: Use `default-accounts` configuration for the agent type
4. **Most recent**: Fall back to most recently used active account for the agent
5. **Interactive**: Prompt user for account selection if ambiguous
6. **Encryption handling**: For encrypted accounts, prompt for passphrase if not already unlocked in current session

### Legacy Credentials

The system can read credentials from legacy locations (flat `keys/{name}.json` layout) as a fallback when hierarchical credentials are not found. This allows users to continue using existing credentials while transitioning to the new layout.

For users wishing to adopt the new hierarchical layout, the `import` command provides a simple migration path:

```bash
# Import existing credentials from system locations
ah credentials import codex work
ah credentials import claude work
```

## Error Handling

### Common Error Scenarios

- **Invalid credentials**: Clear error messages with re-authentication instructions
- **Expired accounts**: Automatic detection with renewal prompts
- **Network failures**: Retry logic with exponential backoff
- **Storage corruption**: Recovery mechanisms and backup restoration

### User-Friendly Messages

```
Error: Credentials for 'codex-work' have expired
Solution: Run 'ah credentials reauth codex-work' to refresh
```

```
Error: No active accounts found for Claude
Solution: Run 'ah credentials add claude' to add an account
```

## Testing Strategy

### Unit Tests

- **Encryption/decryption**: Verify credential protection
- **Account resolution**: Test selection algorithms
- **Storage operations**: CRUD operations on account metadata

### Integration Tests

- **Credential acquisition**: End-to-end credential capture workflows
- **Agent provisioning**: Verify correct account selection in `ah agent start`
- **TUI integration**: Account selection in launch dialogs

### End-to-End Tests

- **Full workflow**: Create account → Launch task → Verify usage tracking
- **Multi-account scenarios**: Test account switching and selection
- **Health monitoring**: Validate `ah health` output accuracy
