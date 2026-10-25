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
- [Remote-LLM-Proxy.md](Remote-LLM-Proxy.md) — the fleet's remote LLM proxy, which presents the
  proxy host's accounts ([§ Remote proxy accounts](#remote-proxy-accounts)). Its
  [RLP-AREQ1](Remote-LLM-Proxy.md#rlp-areq1-every-agent-ah-launches-is-covered) requires credential
  management, account selection and rollover for every provider and agent `ah` launches; the
  [coverage audit](Remote-LLM-Proxy-Coverage.md) lists the gaps.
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
- **OpenCode**: no acquisition flow (`ah credentials add opencode` is refused); sign in with
  `opencode auth login`, then `ah credentials import opencode` stores one account per login
  OpenCode keeps in `auth.json` (or `OPENCODE_AUTH_CONTENT`): Zen and Go keys, the Copilot login
  and provider API keys as `opencode` accounts; the ChatGPT and SuperGrok logins, which rotate, as
  held `codex` and `grok` logins, on the remote LLM proxy host only (decision Q39); custody
  retires only those two entries of OpenCode's `auth.json`, keeping its other logins. See
  [CLI/credentials.md § add / import](CLI/credentials.md#ah-credentials-add--import) and
  [Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md) G5.
- **Amp**: no login flow runs. `AMP_API_KEY=sgamp_… ah credentials add amp NAME` (or the key
  typed on a terminal) stores an Amp API key: static and shareable, the recommended fleet
  credential. `ah credentials import amp` reads Amp's `secrets.json` for its server
  (`AMP_URL`, else `https://ampcode.com/`): an API key anywhere; the OAuth login (`amp login`,
  WorkOS, rotating) only on the remote LLM proxy host, which takes it into custody and retires
  that server's entries of `secrets.json`. Amp's linked subscriptions (ChatGPT, SuperGrok,
  Claude, Cursor) live on Amp's servers and ride on the Amp account. See
  [Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md) G6.
- **Claude on the remote LLM proxy host** (decision Q40): `ah credentials import claude` (and
  `add claude`) on the proxy's credential store takes Claude Code's claude.ai login
  (`claudeAiOauth`, rotating) into custody and retires only that entry of Claude Code's
  `.credentials.json` (`$CLAUDE_SECURESTORAGE_CONFIG_DIR`, `$CLAUDE_CONFIG_DIR`, `~/.claude`,
  `~/.config/claude`), keeping its MCP logins, after the per-file confirmation. On a macOS proxy
  host it is refused: Claude Code keeps the login in the login Keychain, which Agent Harbor never
  modifies. API keys and setup tokens are imported as before, without custody. See
  [Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md) G2.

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

Specified in [Account-Limits-Dashboard.md § CLI](Account-Limits-Dashboard.md#cli) and
[CLI/credentials.md § `ah credentials refresh-usage`](CLI/credentials.md#ah-credentials-refresh-usage)
since milestone AL11. It is a compatibility alias of `ah credentials status --refresh
[account-name]`: one manual refresh through the daemon's account limits refresh scheduler, whether
or not unattended refresh (`credentials.account-limits.refresh-enabled`, aliased by
`credentials.usage-refresh.enabled`) is on, followed by the refreshed table. `--once` is accepted
and ignored; the foreground loop is gone. Which accounts a refresh can read, and how each one that
cannot is reported, is in the dashboard spec.

```bash
ah credentials refresh-usage                 # every account
ah credentials refresh-usage claude-work     # one account
ah credentials status --refresh --provider anthropic
```

The browser-page reading of Claude and Gemini usage that this command used to run is the browser
collector of milestone AL13.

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

A launch with `--home-isolation host` and no `--account` never reaches step 4,
whatever its stdin is: it chooses among the agent's active accounts with the
selection policy (`auto` unless another strategy is configured) or, with none,
keeps the agent's own login. See
[Stored accounts with the host HOME](#stored-accounts-with-the-host-home).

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

**Transparent request capture changes no credential.** Unlike the proxy route
above, transparent capture does not pin a base URL: it observes the agent's own
traffic. A credential the agent already has, whether exported or in its native
credential file, stays its credential. Capture does not move the agent to
another config directory, export a placeholder over it, or write the credential
file. Codex is the case where this needed a rule, because its capture route
once replaced `CODEX_HOME` and the key: see
[LLM Request Capture § Codex keeps its own authentication](LLM-Request-Capture.md#codex-keeps-its-own-authentication).
This matters for every monitored launch, because capture is on by default. A
launch whose endpoint is set explicitly (`--llm-api`, `--llm-api-proxy-url`, or
the agent's own base-URL variable) keeps that endpoint and is not wrapped
unless capture is required
([LLM Request Capture § When capture runs](LLM-Request-Capture.md#when-capture-runs-the-default-and-the-opt-outs)).

### Stored accounts with the host HOME

`--home-isolation host` runs the agent against the caller's real HOME. That HOME
is never a credential target: Agent Harbor does not write a stored account's
credential, a projection marker or anything else into `~/.claude`, `~/.codex`,
`~/.grok` or the agent's other native paths. Host files remain import sources
only, as in rule 4 of
[AH-Managed Agent Homes](#ah-managed-agent-homes-and-subscription-token-refresh).

**Without `--account`, a stored account is used when there is one.** The
goal is that agents run on vault-managed credentials, so a host-home launch
whose agent has active accounts in the registry uses one of them:

- It is chosen exactly as for any other launch without `--account`
  ([Account Resolution](#account-resolution)): a continuation's re-bound
  account (its session affinity), then a task hint, then the configured default
  account, then the
  [Multi-Account Selection Policy](#multi-account-selection-policy) over the
  active accounts. The prompting `default` strategy is replaced by `auto` for
  this choice; a configured `round-robin` or `highest-limit` applies as
  configured. The governed repositories' LLM policy narrows the candidates,
  and when it leaves none the launch is refused with the policy error.
- It is **never** chosen by prompting. The interactive "Select account" picker
  of [Account Selection](#account-selection-in-ah-agent-start) does not run for
  a host-home launch, whatever its stdin is. A wrapper commonly gives `ah` a
  pseudo-terminal (the dotfiles `ai --ah-lite` launcher does), so a terminal on
  stdin is no evidence that someone is there to answer; a scripted `-p` launch
  used to stop at the picker until its timeout.
- Only an account the launch can read is a candidate. An encrypted account
  needs a passphrase a launch does not have, so it is skipped (logged) for the
  next account, or for the host login when none is left, rather than turning a
  launch that would have run into one that fails. An explicit `--account`
  naming such an account keeps its error. An account known only to the
  daemon's background vault sync is not in the registry and is never a
  candidate.
- The chosen account is projected exactly like an explicit `--account`
  (below): nothing is written under the real HOME, and refreshes are
  re-imported.

When the agent has no active account in the registry, the agent keeps its own
login, as it would run without Agent Harbor: its native files in the caller's
HOME, its keyring, or the caller's exported variables. Agent Harbor adds none
of its own; in particular the managed home's stored `claude setup-token` is not
given to a host-home Claude launch. This fallback exists for agents whose
logins still stay per host, which in practice means Codex and Grok when they
have no registry account. The same fallback applies, whatever the registry
holds, to an agent that has no host-home carrier yet (below) and to a
sandboxed host-home launch, since neither can be given a projected account.
With `--llm-api-proxy-url`, the proxy session uses whichever credential was
chosen. When the agent keeps its host login and the session's governed
repositories restrict LLM providers or accounts, the launch is refused with
the policy error and asks for a permitted `--account`, because a host login
cannot be attributed to a permitted account.

**With `--account`, the account is projected without touching the HOME.**
The credential travels in the agent's environment, or in an AH-owned config
directory that holds only the auth file the agent reads:

| Agent    | Account kind             | Carrier                                                                                                                                  |
| -------- | ------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------- |
| claude   | setup token              | `CLAUDE_CODE_OAUTH_TOKEN`                                                                                                                |
| claude   | claude.ai OAuth          | `ANTHROPIC_AUTH_TOKEN`, from the projected file named by `AH_CLAUDE_CREDENTIALS_JSON_FILE`                                               |
| codex    | ChatGPT login or API key | `CODEX_HOME` naming a directory that holds only the account's `auth.json`; an API key also travels as `OPENAI_API_KEY` / `CODEX_API_KEY` |
| grok     | API key or login         | `GROK_HOME` naming a directory holding the account's `auth.json`; an API key also travels as `XAI_API_KEY`                               |
| opencode | provider API keys        | `OPENCODE_AUTH_CONTENT`: the account as OpenCode's `auth.json` content, which OpenCode reads instead of its `auth.json`                  |
| amp      | access token             | `AMP_API_KEY`                                                                                                                            |
| agy      | Google login             | `HOME` (and `GEMINI_DIR`) naming a mirror of the caller's HOME whose `.gemini` holds the account's two token files and keyring markers   |

Claude Code keeps the caller's HOME and configuration. Codex and Grok run with
the projected config directory, so for that launch they do not see the
caller's `~/.codex` or `~/.grok` configuration and sessions; anything they write
there is discarded with the directory (see below). A Codex launch routed to a
custom endpoint (`--llm-api`, `--llm-api-proxy-url`) keeps the adapter's own
API-key home instead, and the account travels as the key or through the
proxy. OpenCode and Amp keep the caller's HOME and configuration; only the
credential is the account's.

agy reads its login only under `$HOME/.gemini` (its CLI stack's
`antigravity-cli/antigravity-oauth-token` and its login and language-server
stack's `jetski-standalone-oauth-token`; neither follows `GEMINI_DIR`, and
agy 1.3.5 has no other variable or flag for them, checked by running it) and
from the OS keyring (service `gemini`, account `antigravity`), which it
prefers to both files. So a host-home agy launch with a stored account runs
with a `HOME` of its own, `home/` inside the account's projection directory,
that mirrors the caller's: every entry of the caller's HOME is a symbolic
link to it, except `.gemini`, which is a real directory linking every entry
of the caller's `~/.gemini` (and of its `cache`, `antigravity-cli` and
`antigravity-cli/cache`) except the two token files, which hold the account
(0600), and agy's two keyring-unavailable markers, which are fresh, so agy
neither reads nor writes the keyring. The launcher refreshes the markers
every ten minutes while it waits for agy. agy and the commands it runs see
the caller's files through the links. Nothing is written to the caller's agy
login: its token files and its keyring entry. When the last launch using the
directory ends, what agy created in the mirror's real directories (new
entries of HOME, of `~/.gemini` and of `~/.gemini/antigravity-cli`, such as
conversation state; not caches) is moved into the caller's HOME, where an
agy without an account would have written it, and an entry the caller's
HOME has gained meanwhile is kept as the caller's. A token agy rotated is
re-imported like any other.

What each agent reads, verified against the installed CLIs (2026-10-23):
OpenCode 1.19.0's `Auth.all` returns `JSON.parse(OPENCODE_AUTH_CONTENT)` when
that variable is set and reads `$XDG_DATA_HOME/opencode/auth.json` otherwise;
Amp (0.0.1792022479) documents `AMP_API_KEY` as its access token and warns
that it "takes precedence over stored credentials". An OpenCode account is
given as its `auth.json` content: the stored payload when it already has that
shape (provider entries of `type` `api`, `oauth` or `wellknown`), otherwise
`{"<provider>": {"type": "api", "key": …}}` built from the provider keys it
holds (OpenAI, Anthropic, Google, OpenCode's own key).

The credential registry holds OpenCode accounts (`ah credentials import
opencode`, which stores each servable login in OpenCode's own `auth.json`
shape) and Amp accounts. Agent Harbor has no login flow for Amp, but an Amp
account imported or pulled into the registry is launched like any other.

A projection that would write the real HOME is refused instead, with an error
that names the agent and the reason:

- **OpenCode OAuth.** OpenCode refreshes an OAuth login by rewriting
  `auth.json` (`Auth.set`), whose location `OPENCODE_AUTH_CONTENT` does not
  change, so a host-home launch of an account holding an `oauth` entry is
  refused; use `--home-isolation isolated`, where that file is the managed
  home's.
- **Every other agent** without a carrier in the table (Gemini CLI among
  them) is refused the same way.

Without `--account`, an agent or an account that cannot be projected keeps
the host login: an OpenCode OAuth account the launch chose itself is skipped
(logged) for the host login. (Before HL12 agy had no carrier and was never
auto-selected; a one-shot agy launch on a host without its own agy login
then failed with "no login found" although the registry held an account.) A sandboxed launch
with `--account` is refused too, because the projection directory is released
only by a launcher that waits for its agent.

In an isolated launch (`--home-isolation isolated`) the account lands where the
agent reads it in its AH-managed home: OpenCode's
`.local/share/opencode/auth.json` (the managed home is its `XDG_DATA_HOME`), in
the `auth.json` shape above; agy's two token files; and for Amp the payload at
`.local/share/amp/secrets.json` while the token travels as `AMP_API_KEY`.
Nothing is projected to an unread `.credentials/<agent>.json` for these
agents.

The projected credential **takes precedence over ambient credentials.** Every
other spelling of the agent's credential that the caller exported
(`ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_API_KEY_FILE`,
`CLAUDE_CODE_OAUTH_TOKEN`; `OPENAI_API_KEY`, `CODEX_API_KEY`,
`OPENAI_API_KEY_FILE`; `XAI_API_KEY`, `GROK_CODE_XAI_API_KEY`; for OpenCode,
the key variables of the providers the account holds, such as
`ANTHROPIC_API_KEY`; Amp's `AMP_API_KEY` is replaced) is removed or
blanked for the agent, so a resolved account stays tier 1 of
[Credential Precedence](#credential-precedence-for-proxied-agent-sessions).
Transparent request capture, on by default, then carries the projected
credential to the provider unchanged: Codex with a projected `auth.json`
counts as having its own authentication
([LLM Request Capture § Codex keeps its own authentication](LLM-Request-Capture.md#codex-keeps-its-own-authentication)).

**The projection directory.** It is
`$AH_HOME/host-home-credentials/<agent>-<account key>/` (directories 0700,
files 0600), laid out like an AH-managed agent home: the native credential
file at the agent's usual relative path and the projection marker. Concurrent
launches of the same account share it, as concurrent isolated sessions share
a managed home, so a token one of them refreshes is the one the others read
next. Each launch registers its process there. A host-home launch with a
projected account therefore always waits for its agent rather than replacing
itself with it.

**Token refreshes are re-imported, as for managed homes.** When the agent
exits, a credential in the projection directory that is fresher than the
registry copy, has the same shape and belongs to the same account (rule 3 of
[AH-Managed Agent Homes](#ah-managed-agent-homes-and-subscription-token-refresh))
is written back to the registry. The same comparison runs when a launch of
the account starts while the directory exists, and when the LLM proxy reads
the account. Claude's launch preflight refreshes an expired OAuth token into
the projected file before the launch, and that refresh is re-imported the same
way. Then the launch unregisters, and the last launch out deletes the
directory. A launcher that dies without doing so (killed, or a crash) leaves
its registration behind. The next host-home launch drops every registration
whose process is gone, then re-imports and deletes each directory left
without a live registration. A process that cannot be shown to be gone counts
as live.

### Remote proxy accounts

A remote LLM proxy ([Remote-LLM-Proxy.md](Remote-LLM-Proxy.md)) presents
credentials from **the proxy host's own registry**, not from the device. The
precedence above therefore changes in remote mode:

1. **The proxy host's account is the only credential that reaches the
   provider.** The proxy drops every credential the agent sends (the
   authorization and API-key headers, `chatgpt-account-id`,
   `openai-organization`, `x-goog-api-key` and `key=` query parameters) on
   every request and adds the headers of the selected account. A credential
   exported on the device (step 2 above) or a placeholder (step 3) is never
   forwarded; it is replaced.
2. **The proxy host selects the account for the capture session.** The
   capture-session request names the agent and optionally an account
   (`--account`), the session's persisted `associated_account` and its
   repository LLM policy. A named account must exist in the proxy host's
   registry under exactly that name for that agent and is never switched.
   Otherwise the proxy keeps the session's account across capture sessions
   (its own affinity record for the AH session id, then the device's hint)
   and else runs the [Multi-Account Selection Policy](#multi-account-selection-policy)
   (`SelectionStrategy::Auto`) over its own accounts, with the live load of
   every device's sessions, the per-account cap
   `[credentials.selection] max-concurrent-per-account`, health back-off and
   the limits it observes. The proxy host's `[credentials] default-accounts`
   entry (in the file given to `serve-remote --credentials-config`) is a
   preference, not a pin. The session keeps the account for its lifetime;
   the proxy's runtime switching and wait-out (`RAR5`) move it only on a
   limit or credential fault. The design and decisions Q33-Q38 are in
   [Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md).
3. **There is no fallback outside the proxy host's accounts.** A missing
   named account, an agent with no active account, or a named account that
   is inactive or encrypted (the service holds no passphrase) is refused with
   a typed error before any upstream connection. The proxy never presents
   another agent's account, and never falls back to the agent's own
   credential.
4. **Only static keys and long-lived issued tokens are served.** A credential
   that rotates on use (an OAuth login carrying a refresh token, or a browser
   session) is refused with `remote_proxy_rotating_credential_unsupported`.
   Presenting it from the proxy host as well as from the machine that
   refreshes it would trip refresh-token reuse detection and invalidate the
   token family. The check reads the declared credential kind and also
   searches the stored payload for refresh tokens and cookies
   (`CredentialKind::rotates_on_use`). It refuses every OAuth login that
   carries a refresh token, except the kinds below. A Gemini CLI Google
   login is still refused, although its refresh token does not rotate.

   ✓ **agy's Google login.** An agy `consumer` login is served without
   custody, because Google refresh tokens do not rotate and `ah credentials
push` syncs it by default
   ([Credential-Automation.md](Credential-Automation.md#credential-kinds-and-multi-executor-sync-strategy)):
   the proxy refreshes its access token itself, keeps it in memory and never
   rewrites the key file, whatever kind the account records
   ([Remote-LLM-Proxy-Google-Logins.md § Google OAuth logins (agy)](Remote-LLM-Proxy-Google-Logins.md),
   decision Q32).

   ✓ **Cursor accounts.** A `cursor-cli` account is served without custody
   whatever kind it records: a user API key (`CURSOR_API_KEY=… ah credentials
   add cursor`, or `ah credentials login --provider cursor`) is exchanged for
   an access token **on the proxy host**, kept in memory and exchanged again
   when due; a Cursor login (`ah credentials import cursor`) has its stored
   access token presented until it expires, and its refresh token is never
   presented (`cursor-agent` never sends a refresh grant). The device's
   `cursor-agent` runs with the placeholder key in an in-memory credential
   store, and the proxy answers its exchange of the placeholder itself with a
   placeholder token, so no Cursor credential reaches the device
   ([Remote-LLM-Proxy-Cursor.md](Remote-LLM-Proxy-Cursor.md), decisions
   Q45-Q47). The Cursor GUI is not routed: remote mode refuses a `cursor-gui`
   launch.

   ✓ **Held logins.** A Codex ChatGPT, `grok login` OIDC, Amp OAuth
   (WorkOS) or Claude Code claude.ai (`claudeAiOauth`, decision Q40) login
   that the proxy host has taken into custody (`ah credentials add` or `import`
   on the proxy's credential store, or `pull` of a login another device
   handed over with `push`) carries
   a **holder record** in its `accounts.toml` entry
   (`[accounts.holder]`: holder device, `since`,
   `handed_over_refresh_token_sha256`, `last_refresh`,
   `last_refresh_error`). The proxy refreshes such a login itself, serialized
   per account under the credential-file lock with a write-ahead refresh
   journal (`keys/<account>/.<agent>.refresh.json`), and serves it; the
   refusal above stays for every rotating login the host does not hold.
   Every other copy is **retired**: an Agent-Harbor-owned copy is renamed
   and its entry gets `status = "retired"` until `ah credentials remove`; a
   native copy is moved aside only on the operator's confirmation (in a file
   holding several logins, such as OpenCode's `auth.json` or Amp's
   `secrets.json`, only the held login's entries are retired; the original
   file is kept under the retired name). A held
   login is never projected into an AH-managed agent home and a local launch
   that selects it is refused (`credential_held_by_llm_proxy`). The design,
   decisions Q17-Q27 and the tests are in
   [Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md).

5. **A credential is presented only to its own provider's hosts.** An
   Anthropic key is never sent to an OpenAI host, even for an agent that talks
   to both. OpenCode's own key belongs to `opencode.ai` only, and an Amp
   account's key or OAuth access token to `ampcode.com` only. A request to
   an intercepted host that no storable account's credential belongs to is
   refused with `remote_proxy_no_injection_rule`. On its own hosts it is presented
   only for the requests on the host's allowlist (inference and the normal
   operation of a session); a credential-minting or account endpoint, and
   any other request, is refused with `remote_proxy_path_refused` (decision
   Q42).

The mapping from a stored account to provider headers is the one a local
launch uses (`ah_credentials::provider_headers`), so an account is presented
the same way locally and through a remote proxy. The configuration and the
registry are re-read for every new connection, so an account added or a
default changed on the proxy host applies without restarting the proxy.

On the device, a remote-mode launch holds only a placeholder
([LLM-Request-Capture.md § Remote-mode launch](LLM-Request-Capture.md#remote-mode-launch-device-relay)):

- The agent adapter is given the placeholder `ah-proxy-managed` instead of a
  credential and copies none, so the session home is seeded neither from the
  developer's own agent login nor from a stored account of the device's
  registry. ✓ For a held login the placeholder is a login in the agent's own
  format (a ChatGPT-mode Codex `auth.json`, a Grok OIDC entry) with a
  far-future expiry and the placeholder refresh token, written to a
  session-scoped config directory, and the agent is given no API key at all
  ([Remote-LLM-Proxy-Placeholder-Logins.md § What the device's agent sees](Remote-LLM-Proxy-Placeholder-Logins.md#what-the-devices-agent-sees)).
  The placeholder is never imported or re-imported (`ah credentials import`
  refuses it; the managed-home and host-file re-imports skip it).
- `--account NAME` is the capture session's account name (item 2 above). It
  is not resolved against the device's registry, so an account that exists
  only on the proxy host can be selected, and one the proxy host does not
  have fails the launch before the agent starts. Without it the proxy host
  selects; the device records the answered account as the session's
  `associated_account` when its row has none. A session under a repository
  LLM policy is served as described in
  [§ Repository LLM policy in remote mode](#-repository-llm-policy-in-remote-mode).
- Every provider credential variable the operator exported is removed from
  the agent's environment, for every agent, and the agent's own credential
  variables are set to the placeholder (for a held login they stay unset). This deliberately departs from step 2
  of the precedence above: in remote mode the proxy host's account is the
  only credential that can reach the provider, so an exported device
  credential would serve no purpose and would only be exposed to the agent.
- The device proxy token (one per device and vouching server, written by
  `ah servers proxy register` or by the first launch) is stored owner-only
  under `$XDG_STATE_HOME/agent-harbor/llm-proxy/` and handed to the device
  relay on a named pipe, never to the agent.
- A proxy, server or token failure fails the launch. The agent is never
  started against the provider directly.

#### ✓ Repository LLM policy in remote mode

_Serves: [RLP-AREQ6](Remote-LLM-Proxy.md#rlp-areq6-sessions-under-a-repository-llm-policy-are-served-in-remote-mode),
`RAR-AREQ1`, `RAR-AREQ2`, `RAR-AREQ3`, `RAR-AREQ4`, `RAR-AREQ6`, `RAR-AREQ8`._

✓ Implemented (gap G12 of
[Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md#gaps); decisions
Q35-Q36 of
[Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md#the-portable-policy)).
A session under a repository LLM policy is served in remote mode, and the
proxy host applies the policy to its own accounts:

- **The capture-session request carries the effective policy** in portable
  form: per governed repository
  ([§ Intersection Over the Remaining Repository Set and History Taint](#intersection-over-the-remaining-repository-set-and-history-taint-))
  its allowed providers and the account-token sets of its inline policy and
  matched trusted routing rules, the `preferred-accounts` tokens, and the
  session's persisted allow-lists as one more constraint. The tokens come
  from trusted configuration on the device, so repositories still carry no
  personal account labels (`RAR-AREQ2`). The device still fails closed on
  what does not depend on accounts (no common provider, an unmatched
  repository under `deny`, an invalid rule).
- **The proxy host selects within it.** It evaluates the policy against its
  own registry with the local resolver's final phase and filters every
  choice through the result (`filter_candidates_by_repo_policy`, preferred
  tiers first): a named `--account` outside the policy is refused, an
  excluded affinity account or default is skipped. The capture-session
  answer names the selected account, which the device records as the
  session's associated account (`RAR-AREQ6`).
- **Runtime switching and wait-out hold to it.** The proxy host's switcher
  never switches to an account the policy excludes; with no permitted
  alternate the session waits the limit out (`RAR-AREQ8`), holding the
  request in flight when that fits the agent's client timeout.
- **Auxiliary calls hold to it.** An auxiliary LLM call on repository
  content in remote mode (`ah review` reviewers, ask-expert) runs through
  `ah agent start`, opens its own capture session with its own policy and is
  held to it the same way (`RAR-AREQ4`).
- **Refusal only for an empty intersection.** When no account of the proxy
  host for the agent satisfies the policy, the capture session is refused
  (`403`) with `disjoint-repository-llm-policy`, the policy error a local
  launch gives, and the launch fails before the agent starts. This refusal
  is not `remote_proxy_no_account`, so `llm-proxy.unserved-agents = "direct"`
  never turns it into a direct launch.
- **Trust.** The policy only narrows: the device is authenticated by its
  device token, which already lets it name any proxy-host account, so a
  missing or altered policy cannot widen what the token permits.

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

#### Claude Code: an independent setup token, never the interactive OAuth credential

The projection model above assumes a refreshed token can be re-imported without harming the
source. That assumption does not hold for a claude.ai **subscription OAuth** credential
(`claudeAiOauth` in `~/.claude/.credentials.json`). Its refresh token is **single-use**: refreshing
it rotates it server-side and invalidates every other holder of the previous value. The developer's
interactive Claude Code holds that same refresh token, so if an agent is given a projection of it —
whether by symlink _or by copy_ — the agent's first refresh logs the developer out (observed as a
spurious "usage limit"/auth error on their next interactive turn), and concurrent agents log each
other out.

Therefore the AH-managed home for Claude Code must authenticate with its **own** long-lived
credential, independent of the developer's interactive login:

- A `claude setup-token` (a long-lived `sk-ant-oat…` token), stored under the AH config directory
  (`claude/setup-token`) and supplied to the agent as `CLAUDE_CODE_OAUTH_TOKEN`; or
- An explicitly projected credential file (`AH_CLAUDE_CREDENTIALS_JSON_FILE`) that is an
  AH-owned account's own token, not a reference to `~/.claude`; or
- An Anthropic API key (`ANTHROPIC_API_KEY`).

`prepare_session_claude_home` must never symlink or copy the developer's `~/.claude` credential or
`~/.claude.json` into the managed home, and must never run a pre-launch refresh against them. When
none of the independent sources above is available, a non-interactive launch fails closed with
instructions to run `claude setup-token` rather than silently falling back to the interactive
credential. This is the one agent family where the "carry the native credential file forward and
re-import fresher tokens" rule is replaced by strict isolation, because its token cannot be shared
without harming the source.

The remote LLM proxy is the one place where the interactive login is shared, and it is shared by
having a **single holder** (decision Q40,
[Remote-LLM-Proxy-Held-Logins.md § Decisions](Remote-LLM-Proxy-Held-Logins.md#decisions)): the
proxy host takes the login into custody, retires Claude Code's own copy (the `claudeAiOauth` entry
of `.credentials.json`), and refreshes it alone; each device's Claude Code runs on a placeholder
whose refresh the proxy answers. The isolation rule above still holds for local launches.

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
   closed because one signal is missing. A daemon database that is unavailable is not a
   missing signal: a launch that would choose among several accounts then fails with an
   error naming the database and its repair command
   ([Local-State-Isolation.md § Unavailable stores](Local-State-Isolation.md#unavailable-stores),
   DBISO-AREQ7, proposed).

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

**Window inputs.** The window components read the account's usage windows from the account
limits store of the daemon database ([Account-Limits-Dashboard.md](Account-Limits-Dashboard.md),
milestone AL9): `weekly_pressure` and `new_window_bonus` read the account-wide `weekly` window,
and `five_hour_risk` reads the account-wide `rolling_5h` window. A window's
`remaining_quota_fraction` (the headroom of `five_hour_risk`) is its unused share, clamped to
$[0, 1]$:

- $\text{remaining} / \text{limit}$ when the window reports counts (a positive limit and a
  remaining count);
- otherwise $1 - \text{used\_percent} / 100$ when it reports a usage percentage only, as the
  Claude unified and Codex limit headers and the Claude usage page do;
- otherwise unknown, and the component contributes its "no telemetry" value.

Counts take precedence, so a reading that carries counts scores exactly as it did before
percentages were read. The M11 capacity planner's at-limit test (which decides whether a banked
reset is spent) still requires counts.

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
(the account limits collectors, [Account-Limits-Dashboard.md](Account-Limits-Dashboard.md)). Concretely (D6, confirmed 2026-09-09): Codex/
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

- **Usage-limit collection** moved to the account limits dashboard
  ([Account-Limits-Dashboard.md](Account-Limits-Dashboard.md)), which tracks its own gaps there:
  the store and passive proxy recording (AL1-AL2), the daemon's refresh scheduler (AL10), manual
  refresh with `ah credentials status --refresh` and its `refresh-usage` alias (AL11), the Claude
  usage-API collector (AL12) and the remaining provider and browser collectors (AL12b, AL13).
  Selection reads the account-wide `weekly` window for `weekly_pressure` and `new_window_bonus`,
  and `rolling_5h` for `five_hour_risk` (AL9); `HealthTelemetry::rate_limits` is a legacy field
  the daemon imports once and then removes.

- **Daemon-side `concurrent_sessions`**: the per-account concurrent-session count requires
  daemon visibility into which session is using which account. Today `concurrent_sessions` is
  hardcoded to `0` for every candidate in the single-account `select_credential` path. Persisting
  each session's `associated_account` on `SessionRecord` (see
  [Session-to-Account Affinity and Persistence](#session-to-account-affinity-and-persistence-))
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

## Repository-Scoped Provider and Account Routing & Restrictions ✓

> **Implementation Status:** ✓ Implemented (`RAR1`–`RAR6` in
> [2026-10-15-Repository-Account-Routing-and-Session-Affinity.milestones.org](../milestones/2026-10-15-Repository-Account-Routing-and-Session-Affinity.milestones.org)).
> `RAR1` (prompt-cache research), `RAR2` (configuration schema, policy floor and the
> governed-repository intersection resolver) and `RAR3` (governed-repository extraction,
> Manager manifest-only triage, contract admission and policy-constrained launch,
> review and ask-expert account selection), durable session affinity (`RAR4`) and the
> runtime wait-out/switch decision with policy-filtered switching (`RAR5`) and the
> surfacing through `ah credentials resolve`, `ah session show`, the server-side preview,
> publish and admission paths, REST `SessionView.accountAffinity`, the TUI session
> indicators and the WebUI session card (`RAR6`) are implemented.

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
view (together with any repositories whose code has already entered the session's conversation
history).

### Authoritative Requirements (`RAR-AREQ1`..`RAR-AREQ8`)

- **`RAR-AREQ1` — Per-repository LLM provider restrictions**:
  - _Outcome_: Each repository can restrict which LLM providers are allowed to see its code
    (`allowed-providers`). No prompt, context snippet, review diff, compaction summary, or proxy
    model route carrying content from that repository is ever sent to a provider outside its
    permitted set.
  - _Rationale_: Proprietary and customer-governed repositories often mandate specific approved AI
    vendors.
  - _Observation_: Verified by unit, proxy, and launch admission tests (`RAR2`, `RAR3`, `RAR5`).
- **`RAR-AREQ2` — Per-repository LLM account restrictions and declarative routing**:
  - _Outcome_: Each repository and user/organization routing configuration can restrict which
    specific LLM accounts are allowed to see its code (`allowed-accounts`), supporting rules such as
    routing personal/open-source projects to personal accounts and each company's projects to that
    company's accounts without committing personal account labels into public repositories.
  - _Rationale_: Prevents cross-contamination of code and billing quota across personal and
    multiple corporate accounts.
  - _Observation_: Verified by policy intersection, monotonic security narrowing, and routing rule
    tests (`RAR2`, `RAR3`).
- **`RAR-AREQ3` — Intersection over remaining repositories and conversation-history taint**:
  - _Outcome_: When a Manager session reduces the workspace to a remaining list of repositories for
    an implementation session, the implementation session's effective allowed providers and accounts
    are the set intersection across its remaining repositories plus any repositories whose code has
    already entered its inherited conversation history
    ($\text{GovernedRepos}(S) = \text{RemainingRepos}(S) \cup \text{HistoryExposedRepos}(S)$).
  - _Rationale_: Narrowing a workspace for a fresh implementation session must unlock repository-specific
    accounts, while sessions carrying prior transcript history must never leak previously ingested
    code to an account forbidden by an earlier repository.
  - _Observation_: Verified by Manager workspace reduction and fork taint tests (`RAR3`, `RAR4`).
- **`RAR-AREQ4` — Enforcement at session start, runtime credential switching, and auxiliary LLM calls**:
  - _Outcome_: Repository provider and account restrictions are enforced when selecting credentials
    to start a session, when automated runtime credential switching rotates accounts on a fault, and
    when auxiliary LLM operations (`ah review`, ask-expert, compaction/summarization, title
    generation) run against repository content.
  - _Rationale_: A restriction enforced only at launch would be bypassed on the first 429 switch or
    background helper call.
  - _Observation_: Verified by `select_assignments`, `resolve_account`, and `llm-api-proxy`
    runtime switching tests (`RAR3`, `RAR5`).
- **`RAR-AREQ5` — Manager session pre-reduction credential governance**:
  - _Outcome_: When a Manager session starts on a workspace whose full repository set has a
    non-empty policy intersection, it uses an account from that intersection; when a multi-tenant
    workspace has a disjoint full-workspace intersection, the Manager operates in **manifest-only
    triage mode** (governed by `[manager_agent.llm-policy]` or the workspace root repository's
    policy, with sub-repository code worktrees parked/unmounted until reduction) and spawns
    implementation sub-sessions with clean histories restricted to $\text{RemainingRepos}(S_{\text{impl}})$.
  - _Rationale_: Allows a single umbrella workspace to contain personal and multiple corporate
    repositories without deadlocking Manager triage or exposing code to unauthorized accounts.
  - _Observation_: Verified by Manager triage and workspace reduction tests (`RAR3`).
- **`RAR-AREQ6` — Durable session-to-account association across fork, crash restore, and executor migration**:
  - _Outcome_: Every session is durably associated with its active LLM account per provider (and
    upstream account/organization cache-boundary fingerprint), and that association is preserved when
    the session is forked, restored after a crash (`Dormant` → `Resuming` → `Live`), or migrated to
    another executor (`switch-os`).
  - _Rationale_: LLM providers partition price- and quota-determining prompt caches per account or
    organization; changing accounts discards the warm prefix cache.
  - _Observation_: Verified by database persistence, fork, crash-recovery, and `switch-os` tests
    (`RAR4`).
- **`RAR-AREQ7` — Upstream documentation and empirical MITM prompt-caching research**:
  - _Outcome_: Per-provider prompt-caching isolation boundaries (per account, seat, or organization)
    and TTL survival across rate-limit waits are established through cited upstream documentation
    and reproducible empirical MITM experiments (`llm-api-proxy raw-tls-mitm-launch`).
  - _Rationale_: Ensures affinity and wait-out rules reflect real provider wire behavior across
    both API-key and subscription surfaces.
  - _Observation_: Verified by committed MITM probe measurements and hermetic two-account MITM
    tests (`RAR1`).
- **`RAR-AREQ8` — Configurable rate/usage-limit wait-out before credential switching**:
  - _Outcome_: The automated credential switcher can be configured (`wait-out-session-limit-up-to = N`
    minutes) to wait out rate/usage limits when the limit reset timestamp $t_{\text{reset}}$ is
    $\le N$ minutes away — **regardless of whether the limit is a 5-hour session limit or a weekly
    limit** (since both carry a specific reset time) — keeping the associated account, switch to a
    policy-permitted alternate account when the reset is $> N$ minutes away, and wait out / park
    `Dormant` until reset when no alternate account is permitted by repository policy.
  - _Rationale_: Avoids paying a cold prompt-cache write on a new account when the current account's
    limit (session or weekly) resets shortly, and prevents unnecessary task failure when policy
    forbids switching.
  - _Observation_: Verified by rate-limit threshold unit tests and end-to-end proxy wait-out/switch
    tests (`RAR5`).

### Per-Repository Governance Metadata and Declarative Routing Rules ✓

_Serves: `RAR-AREQ1`, `RAR-AREQ2`_

✓ Implemented by `RAR2`: the configuration schema, the monotonic policy floor for
`repo.llm-policy.*` (`crates/ah-config-types/src/policy_floor.rs`) and the resolver
`ah_credentials::config::resolve_effective_repo_llm_policy` (rule matching in
`crates/ah-credentials/src/routing.rs`). The key-level details (glob syntax, layer
trust, pins, the widening diagnostic) are in
[Configuration.md → Repository LLM Provider/Account Policy and Credential Switching](Configuration.md#repository-llm-provideraccount-policy-and-credential-switching).

Each repository $r$ can have associated LLM governance metadata restricting:

1. **Allowed LLM providers (`allowed-providers`)**: Which upstream LLM providers (`anthropic`,
   `openai`, `google`, `xai`, `bedrock`, `vertex`, `cursor`, `github`, `openrouter`) are permitted
   to receive prompts or context from repository $r$.
   - **Account-to-provider mapping**: Each configured `Account` resolves its canonical upstream
     provider from its auth backend and target endpoint (e.g. direct Claude OAuth / Anthropic API →
     `anthropic`, Claude via AWS Bedrock → `bedrock`, Claude via Google Vertex → `vertex`, Codex
     ChatGPT / OpenAI API → `openai`, Gemini API / Code Assist → `google`, Grok → `xai`). In
     multi-provider agents (e.g. `opencode`) or proxy model translation, the proxy enforces
     `allowed-providers` on the **actual target upstream provider** of each request.
2. **Allowed LLM accounts (`allowed-accounts`)**: Which specific named Agent Harbor credential
   accounts are permitted to see code from repository $r$.
   - An unqualified label such as `"company-a"` matches the account named `"company-a"` under any
     agent software whose upstream provider is in `allowed-providers`; an agent-qualified token
     `"<agent>:<account>"` (e.g. `"claude:company-a"`) restricts both the agent software and the
     account label.
   - On hosted executors and organization-scoped DB rules, account labels resolve within the
     owning team/organization credential namespace (`executor_team_authorizations` / org vault),
     never across unrelated tenants.
3. **Classification and matching attributes (`classification`, `organization`, `tags`)**:
   Repository attributes (`classification` ∈ `open-source` | `personal` | `proprietary`,
   `organization` owner slug, free-form `tags`) used by declarative routing rules so repositories do
   not have to hardcode a developer's local account names in committed files.

Metadata and restrictions come from two sources that compose through the standard
[configuration hierarchy](Configuration.md):

- **Direct repository / workspace metadata**:
  - In-tree `<repo>/.agents/config.toml` and `<repo>/.agents/config.user.toml` under
    `[repo.llm-policy]` (`allowed-providers`, `allowed-accounts`).
  - Workspace membership entries in the workspace's configured `membership-path` (e.g.
    `workspace/projects.toml`, see [Configuration.md](Configuration.md)) or `.agents/workspace.toml`
    (`[repositories.<id>.llm-policy]`), and the server-side **DB repo** and **DB workspace**
    configuration fragments.
- **Declarative account-routing rules (`[[credentials.routing.rules]]`)**:
  - Defined in **trusted** scopes (User, enrolled Workspace, DB Team, DB Org, or System
    configuration).
  - **Rule predicate semantics**:
    - Within a single rule's `match` table (`repo-id`, `remote-glob`, `remote-regex`,
      `organization`, `path-glob`, `classification`, `tags`), all specified fields are **ANDed** (a
      list value within a field, such as `classification = ["personal", "open-source"]`, matches if
      the repository's value is in that list).
    - **Trust boundary on match attributes**: To prevent an untrusted repository from spoofing
      `classification = "personal"` in its committed `.agents/config.toml` to match a user's
      personal routing rule and escape a corporate restriction, `[[credentials.routing.rules]]`
      evaluate `classification`, `organization`, and `tags` **only** from trusted sources:
      normalized Git remote URLs (e.g. extracting owner/host from `origin`), trusted workspace
      manifests (`membership-path`), DB Repo/Workspace/Team/Org layers, or User/System config.
      In-tree `.agents/config.toml` may only **narrow** `allowed-providers` and `allowed-accounts`
      via set intersection (`SecurityCriticalKey` in
      `crates/ah-config-types/src/policy_floor.rs`); it can never widen access or select a more
      permissive routing rule.
    - **Multiple matching rules**: Within the same configuration layer, `[[credentials.routing.rules]]`
      are evaluated in **declaration order (first matching rule wins within that layer)**. Across
      different configuration layers (e.g. DB Org rule + User rule + in-tree `[repo.llm-policy]`),
      the resulting sets are combined by **set intersection** (monotonic narrowing).
    - **`preferred-accounts`**: Optional ordered list of account labels (subset of
      `allowed-accounts`). When multiple permitted accounts are eligible at launch or switch time,
      candidates listed in `preferred-accounts` are ranked ahead of non-preferred permitted
      accounts before applying `SelectionStrategy::Auto` health/headroom scoring.
    - **`[credentials.routing] default-unmatched-policy`**: Defaults to `"allow"` (unmatched
      repositories impose no restriction beyond their inline `[repo.llm-policy]`). Setting
      `default-unmatched-policy = "deny"` requires every repository in a session's workspace view to
      match at least one trusted routing rule or explicit trusted policy, failing closed if an
      unclassified repository is present.

### Intersection Over the Remaining Repository Set and History Taint ✓

_Serves: `RAR-AREQ3`, `RAR-AREQ4`, `RAR-AREQ5`_

> **Status:** the per-repository policy, the cross-repository intersection and the
> fail-closed `DisjointRepositoryLlmPolicy` diagnosis (items 1, 2 and 4) are computed by
> `ah_credentials::config::resolve_effective_repo_llm_policy` (`RAR2`).
> `ah_execution_profiles::session_policy::resolve_session_llm_policy` (`RAR3`) derives
> $\text{RemainingRepos}(S)$ (workspace members not parked in `.ah-parked/` and inside the
> `repositories` grant) and $\text{GovernedRepos}(S)$, implements item 3 (a Manager whose
> full workspace is disjoint triages from the manifest under
> `[manager_agent.llm-policy] triage-mode = "manifest-only"`, read from trusted layers only,
> with every member parked; without manager lists it falls back to the workspace root
> repository's policy), and backs `resolve_contract` admission, the CLI launch and the
> `ah manager run` Manager launch (`ah_cli::agent::repo_llm_policy`, which keys workspace
> members by their `.agents/projects.toml` membership ids). A parked repository is never
> restored in place.

When a task starts in a multi-repository workspace, it is typically received first by a
[Manager session](Manager-Agent.md), which may reduce the set of repositories in the workspace
(via sub-session `repositories` grants or execution-profile session views; see
[Workspace-Repositories.md §Full workspace starting points and session views](Workspace-Repositories.md#full-workspace-starting-points-and-session-views))
so implementation agents see only the repositories relevant to their work while excluded
repositories are parked in `<session-root>/.ah-parked/<repo-id>` and hidden by the sandbox.

For any session $S$, let:

- $\text{RemainingRepos}(S)$ be the non-empty set of repositories visible in $S$'s active workspace
  view; and
- $\text{HistoryExposedRepos}(S)$ be the cumulative set of repositories whose code or files have
  already entered $S$'s conversation transcript (empty for a fresh session or a sub-session spawned
  without parent transcript inheritance; inherited from $\text{GovernedRepos}(S_{\text{parent}})$
  when a session is forked, resumed, or seeded with transcript history via `--seed-from` / `--btw`).

Define the session's governed repository set as:
$$\text{GovernedRepos}(S) = \text{RemainingRepos}(S) \cup \text{HistoryExposedRepos}(S)$$

1. **Per-repository effective policy**: For each repository $r \in \text{GovernedRepos}(S)$,
   intersect the trusted routing rule match (if any), trusted workspace/DB metadata, and in-tree
   `[repo.llm-policy]` (`SecurityCriticalKey` monotonic narrowing). An omitted `allowed-providers`
   or `allowed-accounts` field at a layer means unrestricted ($\top$) at that layer.
2. **Cross-repository intersection**: The session's effective policy is the intersection across
   every governed repository:
   $$\text{EffectiveProviders}(S) = \bigcap_{r \in \text{GovernedRepos}(S)} \text{AllowedProviders}(r)$$
   $$\text{EffectiveAccounts}(S) = \bigcap_{r \in \text{GovernedRepos}(S)} \{ a \in \text{AllowedAccounts}(r) \mid \text{provider}(a) \in \text{EffectiveProviders}(S) \}$$
3. **Manager session pre-reduction governance and implementation sub-session hand-off (`RAR-AREQ5`)**:
   - **Case 1 — Compatible workspace intersection**: If the full workspace repository set has a
     non-empty intersection, the Manager session launches using an account from that intersection.
   - **Case 2 — Disjoint multi-tenant umbrella workspace (manifest-only triage mode)**: If a
     workspace contains repositories with disjoint account policies (e.g. a personal repository
     $r_1$ allowing only `personal` and a corporate repository $r_2$ allowing only `company-a`), the
     full-workspace code intersection is empty ($\emptyset$). In this case, the Manager session
     launches in **manifest-only triage mode**: all sub-repository code worktrees remain parked in
     `.ah-parked/` (only the workspace manifest / repository list and task prompt are visible), and
     the Manager's own credential is selected using `[manager_agent.llm-policy]` (or the workspace
     root repository's policy). Because no sub-repository code enters the Manager's transcript
     ($\text{HistoryExposedRepos}(S_{\text{mgr}}) = \emptyset$), the Manager can triage the task and
     spawn an implementation sub-session $S_{\text{impl}}$ with a **fresh conversation history**
     ($\text{HistoryExposedRepos}(S_{\text{impl}}) = \emptyset$) and a reduced workspace view
     $\text{RemainingRepos}(S_{\text{impl}}) = \{r_2\}$, which resolves cleanly to
     $\text{EffectiveAccounts}(S_{\text{impl}}) = \{\text{company-a}\}$.
4. **Fail-closed on empty intersection**: If $\text{EffectiveProviders}(S) = \emptyset$ or no
   configured account satisfies both $\text{EffectiveProviders}(S)$ and
   $\text{EffectiveAccounts}(S)$ (and the session is not a Manager entering manifest-only triage
   mode), session admission **fails closed** with `DisjointRepositoryLlmPolicy`
   (wire code `disjoint-repository-llm-policy`), naming each restricting repository
   $r \in \text{GovernedRepos}(S)$, its allowed set, and the configuration scope/rule that
   introduced the restriction.

### Enforcement at Session Start, Runtime Switching, and Auxiliary Calls ✓

_Serves: `RAR-AREQ4`_

> **Status (`RAR3`):** item 1 is implemented —
> `ah_credentials::selection::select_assignments_with_repo_policy` /
> `filter_candidates_by_repo_policy` and
> `ah_cli::agent::credential_selection::select_credential_with_repo_policy` filter before
> the `OnlyAccount` shortcut and the `PolicyFallbackMostRecentlyUsed` fallback, rank
> `preferred-accounts` first and fail closed with `NoPermittedAccountError`;
> `resolve_account` refuses an excluded `--account`, skips an excluded task hint or
> configured default, and refuses the ambient-credential fallback when the governed
> repositories restrict anything. For item 2 a launch's proxy session is confined to the
> policy (the routed provider must be allowed, static alternates are permitted accounts
> only, and `DynamicCredentialSource::permitted_accounts` confines every reload). Since
> `RAR5` the proxy session also carries the session binding
> (`llm_api_proxy::rate_limit_wait::SessionAccountBinding`: the session row, its
> permitted accounts and `preferred-accounts`), and every runtime switch
> (`SessionManager::switch_to_next_credential`) skips an alternate either layer excludes —
> including one seeded at launch — ranks the rest by `preferred-accounts`, never reloads
> an excluded account's credential (not even the primary account's refreshed home
> credential once the policy excludes it), rewrites every account-bound header and
> re-binds the session's durable `associated_account`. For item 3,
> `ah review` (reviewer fan-out and `--account`) and ask-expert (service provider, and the
> browser profile as the account when accounts are restricted) enforce the policy of the
> repositories visible where they run; compaction/summarization and title generation run
> inside the agent on the session's own (policy-selected) credentials through the proxy —
> Agent Harbor makes no such LLM call of its own.

Repository provider and account restrictions are enforced as a **hard invariant** at every point
where repository content reaches an LLM:

1. **Session-start selection (`ah_credentials::selection::select_assignments` and `ah_cli::agent::account_resolution::resolve_account`)**:
   - Candidate accounts are filtered by $\text{EffectiveProviders}(S)$ and
     $\text{EffectiveAccounts}(S)$ **before** any strategy dispatch (`SelectionStrategy::Auto`,
     `Default`, `RoundRobin`, `HighestLimit`, or the single-account fast path
     `SelectionReason::OnlyAccount` in `crates/ah-cli/src/agent/credential_selection.rs`).
   - An explicit `--account <name>` flag or task-level account request is validated against
     $\text{EffectiveProviders}(S) \cap \text{EffectiveAccounts}(S)$; if the requested account is
     not permitted for the session's governed repositories, launch is refused.
   - `SelectionReason::PolicyFallbackMostRecentlyUsed` may only fall back within the
     **policy-permitted** candidate set; it never selects an account excluded by repository policy.
2. **Automated runtime credential switching (`crates/llm-api-proxy`)**:
   - When preparing a proxy session (`SessionManager::prepare_session_extended`), Agent Harbor
     passes the session's resolved `EffectiveRepoLlmPolicy` (`allowed_providers`,
     `allowed_accounts`, `preferred_accounts`) into `llm_api_proxy::proxy::SessionConfig` and
     `DynamicCredentialSource`.
   - Static `alternate_credentials` seeded at launch and dynamic credentials reloaded from
     `accounts.toml` / `keys/` by `DynamicCredentialSource::load_alternate_credentials` are filtered
     through `EffectiveRepoLlmPolicy` before any retry. Ambient host credentials outside
     $\text{EffectiveAccounts}(S)$ are never loaded.
3. **Auxiliary LLM calls (`ah review`, ask-expert, session compaction/summarization, title generation)**:
   - Any auxiliary or background LLM call that operates on a session's transcript or a repository
     subset inherits $\text{GovernedRepos}(S)$ (or the reviewed repository set) and must select
     providers and accounts strictly within $\text{EffectiveProviders} \cap \text{EffectiveAccounts}$,
     defaulting to the session's current `associated_account` so auxiliary calls also benefit from
     and preserve account affinity.

## Session-to-Account Affinity and Persistence ✓

_Serves: `RAR-AREQ6`, `RAR-AREQ7`_

### Why Sessions Must Be Bound to Specific Accounts (Prompt Caching)

LLM providers apply price- and quota-determining **prompt-caching policies** that are isolated by
upstream account or organization boundary (see
[Prompt Caching Across Providers and Agents](3rd-Party-Agents/Prompt-Caching.md)):

- **Price and quota impact**: Under published Anthropic and OpenAI pricing formulas, reading from a
  warm prompt cache costs **0.1×** the base input token rate whereas a cold cache write costs **1.0×
  to 2.0×** the base input rate (e.g. 1.25× for Anthropic 5m cache write and 2.0× for 1h cache
  write — a derived **10× to 20× per-token ratio** on the cached prefix, to be empirically measured
  across subscription and API surfaces in `RAR1`). On subscription plans, cold cache writes consume
  the 5-hour rolling session cap and weekly cap at a correspondingly higher rate.
- **Per-account / per-organization cache isolation**: Provider prompt caches are partitioned by the
  upstream account, seat, or organization identity (`upstream_account_fingerprint`, such as the
  Anthropic organization/account UUID or OpenAI `chatgpt-account-id` / API organization ID). If a
  session starts on account $A$ and later switches to an account $B$ belonging to a different
  upstream account/organization (on fork, crash recovery, executor migration, or premature
  rate-limit rotation), $B$ has a cold cache for that session's prefix and must re-write the entire
  prefix from scratch.

Consequently, once an account is selected for a session, that session records a durable
**`associated_account`** (and `associated_provider` + `upstream_account_fingerprint`, with an optional
per-provider map `associated_accounts_by_provider` for multi-provider sessions). If two local account
labels share the same `upstream_account_fingerprint`, the affinity scorer recognizes them as
cache-compatible.

### Durable Persistence and Lifecycle Preservation ✓

_Serves: `RAR-AREQ3`, `RAR-AREQ6`_

> **Status (`RAR4`):** implemented.
>
> - **Persistence.** `SessionRecord` (`crates/ah-local-db/src/models.rs`)
>   carries `associated_account`, `associated_provider`, `account_lineage`,
>   `effective_allowed_providers`, `effective_allowed_accounts` and
>   `history_exposed_repositories` (SQLite and PostgreSQL migration
>   `20261016000101_session_account_affinity`). The shared vocabulary is
>   `ah_domain_types::SessionAccountAffinity`; lifecycle writes never touch
>   the binding (`SessionStore::update` leaves the columns alone and an
>   account-less upsert keeps them), which changes only through
>   `record_account_affinity` and the atomic `record_account_switch`.
> - **Live load.** `SessionStore::live_account_session_counts` counts the
>   `provisioning` / `running` / `resuming` sessions per account;
>   `ah agent start` reads it from the daemon registry and
>   `ah_credentials::selection::candidates_with_live_counts` feeds it into
>   `AccountCandidate.concurrent_sessions` for scored selection.
> - **Events.** `SessionStarted` (account, provider, `llmPolicy`) and
>   `SessionResumed` (account) carry the binding; `SessionWaitingForRateLimitReset`,
>   `SessionRateLimitWaitCompleted` and `SessionAccountSwitched` are contract
>   variants mirrored by `ah_domain_types::SessionAccountEvent`, the ACP bridge
>   and the TUI. The durable `session_events` log and the `.ahr` stream store
>   the same contract JSON, and `ah_rest_api_contract::replay_account_lineage`
>   / `SessionEventStore::replay_account_lineage` (decoding through
>   `ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC`) reconstruct the
>   current account and lineage from either. The REST server stamps a
>   `SessionStarted` / `SessionResumed` / `SessionLeadershipMigrated` produced
>   without an account with the session's persisted one.
> - **Fork (item 1).** `SessionForker::fork_session_with_affinity` /
>   `fork_session_in_place_with_affinity` resolve the child's affinity
>   (`resolve_fork_account_affinity`) before any workspace or session file
>   exists: over $\text{RemainingRepos}(S_{\text{child}}) \cup
>   \text{GovernedRepos}(S_{\text{parent}})$, narrowed by the parent's
>   persisted allow-lists, failing closed with `DisjointRepositoryLlmPolicy`.
>   The REST timeline branch (`POST /api/v1/sessions/{id}/branch`, also behind
>   `ah session branch` and `ah agent command fork`) persists the inherited
>   affinity on the child row, and the short-lived fork row builder
>   (`ah_local_db::fork_sessions::short_lived_fork_record`, for the planned
>   persistent-agent forks) inherits the parent's affinity. The CLI surfaces `ah session prompt --btw`,
>   `ah session new --seed-from` and ACP `session/fork` are not implemented
>   yet ([Persistent-Agents.md](Persistent-Agents.md) plans them on these
>   primitives), so they have no call site of their own.
> - **Resume (item 2).** `ah_local_db::resume_session_account_affinity` moves
>   a `Dormant` session (`paused`, or `stopped` after a daemon/host crash) to
>   `Resuming`, re-binds its persisted account whenever the registry still
>   holds it and the persisted policy permits it, and otherwise falls back
>   through `ah_credentials::select_permitted_fallback` strictly inside the
>   persisted policy, recording
>   `SessionAccountSwitched(reason = "resume_account_unavailable")`;
>   `mark_resumed_session_live` completes `Resuming` → `Live`. `ah agent start`
>   runs it for every continuation it launches (the REST resume of
>   `Session::deliver`, a crash-restored session, a `switch-os` target) and
>   seeds the proxy's `DynamicCredentialSource.permitted_accounts` with the
>   persisted policy.
> - **Migration (item 3).** See
>   [Session-Leadership-Migration.md](Session-Leadership-Migration.md) step 6.

A session's account association is persisted in:

- The `sessions` table (`SessionRecord.associated_account`, `associated_provider`,
  `governed_repositories`, and `effective_allowed_accounts` in
  `crates/ah-local-db/src/models.rs`, backed by SQLite and PostgreSQL migrations);
- The canonical `.ahr` recording stream (recorded in `SessionStarted` metadata and updated via
  `SessionAccountSwitched` events with secret-redacted account labels/fingerprints so replaying an
  `.ahr` archive reconstructs the full account lineage);
- The live daemon session registry, which queries active (`Live` / `Resuming`) sessions per account
  to populate `ah_credentials::selection::AccountCandidate.concurrent_sessions` with real live
  counts.

The `associated_account` MUST be preserved across all three session-continuity operations:

1. **Session Forking (`SessionForker`, native CLI forks, ACP `session/fork`, `--btw`, `--seed-from`)**:
   - When a parent session $S_{\text{parent}}$ is forked (via `SessionForker::fork_session`,
     `SessionForker::fork_session_in_place`, `--resume <id> --fork-session`, `codex exec fork`,
     ACP `session/fork`, `ah session prompt --btw`, or `ah task create --seed-from`), the child
     session inherits both $S_{\text{parent}}$'s `associated_account` and its historical taint set
     $\text{HistoryExposedRepos}(S_{\text{fork}}) = \text{GovernedRepos}(S_{\text{parent}})$.
   - Because the fork's conversation history already contains context from
     $\text{GovernedRepos}(S_{\text{parent}})$, the fork's effective policy is the intersection over
     $\text{RemainingRepos}(S_{\text{fork}}) \cup \text{GovernedRepos}(S_{\text{parent}})$.
   - If the inherited `associated_account` is permitted by that combined intersection and is not in
     `AuthFailed`, the fork binds to that exact `associated_account` (without re-running
     unconstrained load balancing) so the fork's first turn hits the parent's warm prompt cache.
   - If the fork attempts to add or target a repository whose policy is disjoint from
     $\text{GovernedRepos}(S_{\text{parent}})$ (forbidding the parent's account and leaving an empty
     intersection), the transcript-carrying fork **must be refused** (`DisjointRepositoryLlmPolicy`)
     rather than switching to an account that is forbidden from seeing the parent's history; to work
     in the incompatible repository, a fresh session without inherited transcript history must be
     started.
2. **Crash Recovery and Dormant Resume (`Dormant` → `Resuming` → `Live`)**:
   - When a session is restored after an agent process crash, daemon restart, or `Dormant` park
     ([`Session-Lifecycle.md`](Session-Lifecycle.md) `Session::deliver`), the resume path MUST read
     `SessionRecord.associated_account` and re-bind the resumed agent process and proxy session to
     that exact account.
   - It MUST NOT re-run `SelectionStrategy::Auto` or round-robin from scratch on resume. Only if the
     persisted `associated_account` has been revoked/removed or is in a rate-limit window where the
     5-hour wait-out rule (below) selects a switch may the resume path rotate to a policy-permitted
     alternate and emit `SessionAccountSwitched`.
3. **Executor Migration (`ah agent command switch-os`)**:
   - When session leadership migrates to another executor
     ([`Session-Leadership-Migration.md`](Session-Leadership-Migration.md)), the handoff metadata
     and flushed `.ahr` stream carry `associated_account`, `associated_provider`,
     `governed_repositories`, and `effective_allowed_accounts`.
   - On the target executor, the continuation step materializes that same `associated_account` (via
     a `Migratable` `SessionBundle`, `LongLivedIssuedToken`, or the target executor's enrolled
     lineage per [Credential-Automation.md](Credential-Automation.md) and
     [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md)) and launches the resumed
     agent under the same account. If the target executor does not have `associated_account`
     available and healthy, migration is refused prior to lease transfer unless the operator or
     caller explicitly authorizes `--allow-account-switch` (which still restricts selection strictly
     to $\text{EffectiveAccounts}(S)$).

## Runtime Credential Switching

As of 2026-05-22, credential selection has four runtime layers:

1. **Session-start selection** chooses the initial stored account using explicit `--account`, config
   defaults, recency, round-robin, or highest-limit telemetry (filtered by the session's effective
   repository policy $\text{EffectiveProviders}(S) \cap \text{EffectiveAccounts}(S)$ and honoring
   any inherited `associated_account` on fork, resume, or migration; `RAR3`–`RAR4`).
2. **Persistent-home refresh import** reconciles the selected account's native credential file from
   AH's managed agent home before launch and before proxy credential rotation.
3. **Host refresh import** reconciles fresher native credentials from the user's real HOME into AH
   storage before launch when the credential can be safely attributed. This is an import step, not
   host-file management: after import, AH owns the copy it may invalidate, promote, or project.
4. **Runtime switching** handles production provider faults after a session is already running.
   When a 5-hour rolling session limit is encountered, the switcher evaluates the
   **session-limit wait-out policy** (below) before rotating away from the session's
   `associated_account`. When rotation is required, Agent Harbor must choose one of three mechanisms
   per agent/version:
   - **Proxy-side auth switching**: the proxy rebuilds provider authentication with a
     policy-permitted alternate account, updates the session's durable `associated_account`, and
     retries upstream without forwarding the credential fault to the local agent.
   - **Dynamic local credential switching**: Agent Harbor rewrites a managed credential helper/file
     and returns a retry-inducing response only for agent versions proven to re-read that helper.
   - **Fail closed**: Agent Harbor records the fault and surfaces a typed halt because no compatible
     or policy-permitted recovery path is known.

As of 2026-05-21, account-backed proxy sessions also carry a dynamic credential source pointing at
the resolved Agent Harbor credentials storage directory. The proxy still seeds the session with the
compatible alternates known at launch, but before each credential switch it reloads the active
accounts for the session's agent from `accounts.toml` and `keys/`. Newly added compatible accounts
can therefore be used by a running agent session, and removed, inactive, incompatible, or unreadable
accounts are excluded before retrying the production request. A credential is considered attempted
by account label plus a hash of the auth headers, so re-authenticating the same account with a
fresh token can make it eligible again without logging or exposing the secret.

As of 2026-05-22, that dynamic credential source also includes the primary account's native
credential path in the AH-managed agent home. On a credential fault, the proxy reloads that path
first. A refreshed primary credential is modeled as a new attempt for the same account label because
the auth-header fingerprint changes; an unchanged stale credential remains marked failed and the
proxy proceeds to compatible alternates.

> Keeping those alternates _fresh_ — so a hot-swap target is not silently stale when summoned — is
> the job of the credential-refresh scheduler in
> [Credential-Automation.md](Credential-Automation.md) §"Hot-swap, the serving/lineage split, and
> warm alternates": every hot-swap-eligible account is proactively verified/refreshed/re-minted with
> its expiry tracked, there is **no un-monitored hot spare**, and the swap stays on the serving layer
> (proxy injection or the serving-token file) so a lineage home is never rewritten with a foreign
> account's credential.

The production code exposes this contract through
`AgentSoftware::credential_switching_capability()`. That capability is intentionally
version-sensitive and must be updated whenever a supported third-party agent version changes.

### Configurable 5-Hour Session Limit Wait-Out Before Switching ✓

_Serves: `RAR-AREQ8`_

> **Implementation (`RAR5`).** Reset extraction is
> `ah_credentials::limit_reset::classify_upstream_fault` (Anthropic unified
> `<window>-status`/`-reset` for the `rejected` windows only, the aggregate unified pair,
> Codex primary/secondary windows at ≥100 %, API counters with an exhausted
> `-remaining`, the `resets_at` / `resets_in_seconds` / `retry_after` body,
> `Retry-After` on a usage-limit 429, then the account's cached
> `HealthTelemetry::rate_limits.reset_at`; the latest reset among the exhausted windows
> wins), which also separates a capacity overload (529, 503, an overload-shaped or bare
> `Retry-After` 429 — held through by the existing overload path) and a 401/403
> credential failure. The decision is `llm_api_proxy::proxy::decide_rate_limit_action`
> over `RateLimitWaitPolicy` ($N$ and the agent's measured hold limit,
> `llm_api_proxy::rate_limit_wait::client_hold_limit`, from the
> [F8 calibration](3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md#f8f9-prompt-cache-account-affinity-findings-2026-10-16)).
> $N$ is resolved by `ah agent start` (`--wait-out-session-limit-up-to`, then
> `AH_CREDENTIALS_WAIT_OUT_SESSION_LIMIT_UP_TO`, then the configuration key, then
> **15m**) and sent with the session binding in `/prepare-session`; the proxy writes the
> session's row and durable log through `SessionAccountLedger` (`ah-local-db`). A hold
> sleeps until the reset and replays on the same account (`SessionWaitingForRateLimitReset`
> `hold_in_flight`, then `SessionRateLimitWaitCompleted` `resumed_same_account`, or
> `switched_after_retry_failure` when the retry fails again and the switcher moves on).
> A park (`ah_local_db::park_session_for_rate_limit`) moves the session `paused`
> (`Dormant`) with a `park_dormant` wait whose `reset_at_ms` is the scheduled wake-up, and
> answers the agent's request with a 429 carrying `Retry-After`; the daemon's
> `RateLimitWakeWorker` (`ah-rest-server`, spawned with every server, 5 s poll) retires
> any agent process the daemon's executor still runs for the parked session
> (`TaskController::park_task`, keeping its workspace) and, at the reset, resumes it
> through `Session::deliver` with a system continuation — the continuation's
> `ah agent start` re-binds the persisted account (`resume_session_account_affinity`,
> which also ends the wait-out). An agent process the executor does not own (a launch in
> the user's terminal, recorded into the daemon) is not retired: the parked turn ended
> on the 429, and the wake-up goes through the same `Dormant` delivery path. A park
> needs the session binding, which `ah agent start` sends whenever the launch runs a
> daemon-registered session (`--session-id` / `AH_SESSION_ID` naming a row in the daemon
> database); a proxy session prepared without one surfaces the limit to the agent
> instead. The managed proxy is used only by launches given `--llm-api-proxy-url`;
> daemon-executed tasks (`ah task`, REST task creation) do not pass it, so their
> sessions are not proxied and have no wait-out. While a session waits — until its
> wait-out is recorded as completed, and at most 120 s past its reset — the
> `session.slow` timer is paused (`ah_notification_routing::RateLimitWaitGate`, read
> from the durable log by the CLI's progress channel, which `ah review` runs use), and
> the anti-halting `stall.concluded` publisher (`AntiHaltingChannel::observe`) takes the
> same gate. The stall detector takes a planned-wait pause
> (`StallDetector::pause_until`, `AntiHaltingMonitor::pause_for_rate_limit_wait`).
> Neither `AntiHaltingChannel` nor `AntiHaltingMonitor` has a production caller yet
> (both are exercised by tests only), so in production the paused watchdog is
> `session.slow`; the anti-halting pauses take effect once the monitor is wired.

Subscription plans (such as Claude Pro/Max and ChatGPT Plus/Pro) and tiered API accounts enforce
rolling **5-hour session limits** alongside **7-day weekly limits** (both of which report a specific
reset timestamp $t_{\text{reset}}$). When a session hits a rate or usage limit mid-task, immediately
switching to a second account has two costs:

1. It breaks prompt-cache affinity with the session's `associated_account`, forcing the alternate
   account to pay a full cold-cache write on the entire conversation prefix; and
2. It fragments concurrent load across accounts when the current account's limit window was about
   to reset in a few minutes anyway.

Operators can configure the automated credential switcher to **wait out** a limit up to $N$ minutes
before switching the session's associated account. The wait-until-reset check evaluates the limit's
reset timestamp ($\Delta t = t_{\text{reset}} - t_{\text{now}} \le N$) **regardless of whether the
exhausted limit is a 5-hour session limit or a weekly limit**, because both come with a specific
reset time:

```toml
[credentials.switching]
# Wait out a session or weekly limit if its reset time is at most N minutes away.
# If the reset is more than N minutes away, switch credentials immediately.
# Accepts a duration string ("15m") or integer minutes (15).
# Set to "0m" (or 0) to always switch immediately when an alternate is available.
wait-out-session-limit-up-to = "15m"
```

#### Extracting the Limit Reset Timestamp Across Session and Weekly Windows

The wait-out threshold evaluates $\Delta t = t_{\text{reset}} - t_{\text{now}} \le N$ on pre-stream
HTTP `429` rate/quota-limit responses that carry (or have cached in telemetry) a specific reset
timestamp $t_{\text{reset}}$, **regardless of whether the limit is a 5-hour session limit or a
7-day weekly limit** (if a weekly limit happens to reset within $N$ minutes, waiting it out
preserves the account's warm prompt cache just like a short 5-hour reset; if a weekly limit resets
hours or days later, $\Delta t > N$ naturally triggers an immediate switch). When multiple windows
are exhausted simultaneously, $t_{\text{reset}}$ is the latest reset timestamp among the exhausted
windows ($\max_{w \in \text{exhausted}} t_{\text{reset}}(w)$) so the account is usable when the
wait completes. Only faults without a reset timestamp — `401`/`403` authentication failures,
billing/credit deactivation with no reset time, or mid-stream truncation errors after response
headers have already been forwarded — bypass the wait-out check:

- **Anthropic (Claude OAuth & API)**: Inspect `anthropic-ratelimit-unified-representative-claim`
  and the window-specific headers `anthropic-ratelimit-unified-5h-status` /
  `anthropic-ratelimit-unified-5h-reset` and `anthropic-ratelimit-unified-7d-status` /
  `anthropic-ratelimit-unified-7d-reset` (plus `anthropic-ratelimit-requests-reset` /
  `anthropic-ratelimit-tokens-reset` and `Retry-After`). Take $t_{\text{reset}}$ from the reset
  header of whichever window(s) are exhausted (`rejected`) — or $\max(t_{\text{5h}}, t_{\text{7d}})$
  when both are `rejected` — and evaluate $\Delta t = t_{\text{reset}} - t_{\text{now}} \le N$
  uniformly regardless of whether the rejected window is `5h` or `7d`.
- **OpenAI / Codex (ChatGPT backend & Responses API)**: Inspect `x-codex-primary-used-percent` /
  `x-codex-primary-reset-after-seconds` (5-hour primary window) and `x-codex-secondary-used-percent`
  / `x-codex-secondary-reset-after-seconds` (7-day secondary window), structured 429 body fields
  (`resets_at`, `resets_in_seconds`, `retry_after`), and `x-ratelimit-reset-*`. Take $t_{\text{reset}}$
  from whichever window(s) are exhausted ($\ge 100\%$, taking the maximum if both are exhausted)
  and evaluate $\Delta t = t_{\text{reset}} - t_{\text{now}} \le N$ uniformly regardless of whether
  the primary (5-hour) or secondary (7-day) window triggered the `429`.
- **Cached telemetry fallback**: When headers omit a timestamp, consult the account limits store
  of the session's daemon database ([Account-Limits-Dashboard.md](Account-Limits-Dashboard.md)):
  the reset of the window whose limit holds longest (the latest reset among the windows reported
  `limited` with a reset still ahead). A window that is not limited never supplies the reset. The
  launcher names the daemon database in the session binding whenever the database exists, also
  for a launch without a daemon session row; the fallback needs no device id and works whether or
  not the session records limit headers.

#### Decision Rule on Rate/Usage-Limit Faults

When the proxy (or session runner) receives a pre-stream rate/usage-limit response with a known
reset timestamp $t_{\text{reset}}$ (whether a 5-hour session limit or a weekly limit):

1. **Refresh primary home token first**: As documented above, check whether the agent refreshed its
   own primary token in the AH-managed home; if a fresher unread token exists for the current
   `associated_account`, retry with it first.
2. **Determine time to limit reset ($\Delta t = t_{\text{reset}} - t_{\text{now}}$)** from the
   exhausted window's reset timestamp in the headers/body/telemetry above.
3. **Evaluate $\Delta t$ against $N$ (`wait-out-session-limit-up-to`) and available policy-permitted alternates**:
   - **Case A — Wait out ($\Delta t \le N$ and $N > 0$)**:
     - Do **not** switch credentials. Keep the session's `associated_account` unchanged.
     - Emit `SessionWaitingForRateLimitReset { session_id, account, provider, reset_at, wait_duration_secs, threshold_secs }`
       to the daemon and `.ahr` stream.
     - **Watchdog / slow-threshold coordination**: While a session is in an active planned
       rate-limit wait-out, the anti-halting watchdog and `notifications.slow-threshold` timer
       suspend unannounced-hang detection for that wait window, and the TUI/WebUI render a live
       countdown (`Waiting for <account> limit reset in Mm Ss`).
     - **Client HTTP timeout handling**: Third-party agent CLIs enforce their own HTTP request
       timeouts and would abort if the proxy silently held a socket open for 15 minutes. Therefore:
       - If $\Delta t$ is within the agent's verified proxy hold / `Retry-After` window (measured
         per agent version in `F8`), the proxy holds the request (or returns a synthetic `429` with
         `Retry-After: <Delta_t>` for agents verified to sleep and retry in-process without
         halting) and replays on `associated_account` at $t_{\text{reset}}$.
       - If $\Delta t$ exceeds the agent's in-flight HTTP timeout (or when operating on the dynamic
         local credential path), the session runner transitions the session into a planned
         rate-limit pause (`Dormant` with a scheduled resume timer at $t_{\text{reset}}$), and
         automatically resumes the session on the **same** `associated_account` once $t_{\text{reset}}$
         arrives.
     - Upon completion of the wait (or cancellation), emit
       `SessionRateLimitWaitCompleted { session_id, account, outcome: Resumed | Cancelled }`.
   - **Case B — Switch credentials ($\Delta t > N$, or $N = 0$, or the fault has no reset timestamp /
     is a `401`/`403` auth failure)**:
     - Reload dynamic alternates via `DynamicCredentialSource`, filter candidates by provider/auth
       compatibility **and** the session's effective repository policy
       ($\text{EffectiveProviders}(S) \cap \text{EffectiveAccounts}(S)$), and rank eligible
       alternates using `preferred-accounts` followed by `SelectionStrategy::Auto` (preferring
       accounts with ample headroom and low `concurrent_sessions`).
     - **If an eligible alternate account $A_{\text{next}}$ is found**: switch the session's active
       credential to $A_{\text{next}}$, **atomically persist $A_{\text{next}}$ as the session's new
       `associated_account`** (updating `SessionRecord.associated_account` and emitting
       `SessionAccountSwitched { session_id, from_account, to_account, reason, reset_in_secs }`),
       and retry the request immediately.
     - **If NO eligible alternate account is permitted by $\text{EffectiveAccounts}(S)$ (or all
       permitted accounts are currently rate-limited)**:
       - Never leak the request to a disallowed account.
       - If the current `associated_account` (or the earliest-resetting permitted account) has a
         known reset timestamp $t_{\text{reset}}$ (and the fault is a temporary rate/usage limit,
         not a permanent `401`/`403` auth revocation), **fall back to waiting out / parking `Dormant`
         until $t_{\text{reset}}$** on that permitted account (emitting
         `SessionWaitingForRateLimitReset` with `reason: NoPermittedAlternateAvailable`) rather than
         failing the session over a temporary limit that will clear on its own.
       - Only if $t_{\text{reset}}$ is unknown or all permitted accounts have failed authentication
         does the session fail closed with a typed diagnostic naming the restricting repositories
         and account statuses.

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

[credentials.selection]
# Hard cap on the live sessions one account serves (SelectionStrategy::Auto).
# Read by the remote LLM proxy host for every device's capture sessions
# (Remote-LLM-Proxy-Account-Selection.md); default 2.
max-concurrent-per-account = 2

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
